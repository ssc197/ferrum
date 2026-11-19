//! Ferrum remote protocol (WSL first): the language the Windows client and the
//! `ferrum-server` inside a distro speak over the stdin / stdout of `wsl.exe`.
//!
//! This crate is pure: message types ([`msg`]), the hand-written wire format ([`wire`]),
//! framing ([`frame`]), the terminal row encoding ([`term`]), remote paths and the
//! Windows <-> WSL path translations ([`path`]), versioning ([`version`]) and a
//! thread-based multiplexer over any `Read` + `Write` ([`link`]). It touches no file, no
//! process and no platform API; both sides hand it their pipe.
//!
//! # Protocol in one page
//!
//! * **Stream**: each direction starts with the 10-byte preamble `FERRUMRP` + `u16` wire
//!   version, then frames `len:u32 chan:u32 kind:u8 flags:u8 payload` (little-endian,
//!   `len <= 64 KiB`). `kind 0` DATA carries a fragment of a message (`flags & 1` = last
//!   fragment); `kind 1` CREDIT grants the peer `u32` more payload bytes on `chan`.
//!   Unknown kinds are skipped. The client tolerates (and logs) garbage before the
//!   server's preamble, such as a `wsl.exe` warning.
//! * **Messages**: `type:u16` + a length-prefixed record. Types with bit `0x8000` are
//!   requests whose first field is `id:u64`; answers carry the same id. Unknown types and
//!   unknown trailing fields are skipped, so peers one version apart interoperate.
//! * **Channels**: channel 0 is control (handshake, ping, environment and path queries,
//!   temp dirs, shutdown). The client opens a service channel by sending an `Open*`
//!   message as the first message on a fresh id; the server answers `Opened` or
//!   `ChannelError` + `Closed`. `Close` / `Closed` end it. One channel per file tree,
//!   watcher, finder, search, replace, git repository, LSP manager, terminal, plus one for
//!   document load / save. Order is guaranteed within a channel only.
//! * **Flow control and fairness**: per-channel credit windows (1 MiB default, raised by
//!   the receiver where throughput matters) and round-robin frame interleaving, see
//!   [`link`]. Producers that must not queue without bound coalesce instead: terminal
//!   frames are taken from the live grid only when the previous frame has been consumed,
//!   watcher events are merged per path, git states and finder results replace older ones.
//! * **Handshake**: client `Hello { proto, min_compat, build_id, version, caps }`, server
//!   `Welcome { ..., pid, arch, os }`. Each side requires `peer.proto >= own.min_compat`
//!   and `own.proto >= peer.min_compat` ([`version::check`]); the client then refuses to
//!   use the server (and the bootstrap installs a matching one).
//! * **Cancellation and deadlines**: `Cancel { id }` on the request's channel; closing a
//!   search / replace channel cancels it. Deadlines are enforced client-side.
//! * **Liveness**: no heartbeat. The server exits when its stdin reaches EOF (client gone);
//!   the client sees the server's death as EOF on its stdout.
//!
//! # Security model
//!
//! * The server runs as the WSL user and is trusted like any local process of that user:
//!   there is no authentication beyond "it is the user's own distro", no socket and no
//!   port; the pipe exists only between the client and the `wsl.exe` it spawned.
//! * Both sides still treat every received byte as untrusted *input*: decoding is bounded
//!   (frame <= 64 KiB, message <= 32 MiB, counts checked against the bytes present before
//!   allocating, nesting depth capped, UTF-8 validated, NUL refused in paths) and never
//!   panics (fuzzed in `tests/fuzz.rs`). A buggy or compromised server cannot crash or
//!   exhaust the client beyond the per-channel windows, and vice versa.
//! * Paths cross the wire as raw bytes ([`path::RemotePath`]) with a lossy display form;
//!   Windows code cannot turn one into a Windows path by accident.
//! * The server applies the same rules the local app applies to the same operation:
//!   regular files only with size caps (`safe_read`), atomic saves, git hardening with the
//!   client's trust flag, language-server commands resolved server-side against the
//!   distro's `PATH` with the program-resolution policy and refused inside an untrusted
//!   root. Trust decisions themselves stay in the client, keyed by
//!   `wsl+<distro>:<path>` ([`path::remote_key`]).
//! * Nothing the client sends is ever passed to a shell. `wsl.exe` argv is built with the
//!   Windows quoting helpers; the bootstrap uses fixed scripts with data on stdin and
//!   values as positional parameters.

pub mod arb;
pub mod frame;
pub mod link;
pub mod msg;
pub mod path;
pub mod term;
pub mod version;
pub mod wire;

pub use link::{Handler, Link, LinkOptions};
pub use msg::Msg;
pub use path::RemotePath;
