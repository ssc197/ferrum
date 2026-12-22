//! Every message of the protocol (see `version.rs` for what each version added).
//!
//! A message is `type:u16` followed by one [`record!`](crate::record) (`u32` length + fields).
//! Types with bit `0x8000` set are *requests*: their record's first field is `id: u64`, so a
//! peer that does not know the type can still answer [`Error`] with [`code::UNSUPPORTED`].
//! Unknown types decode to [`Msg::Unknown`]; a known type whose body does not decode becomes
//! [`Msg::Invalid`] (never a panic, never a dropped connection).
//!
//! Channels: the client opens a channel by sending one of the `Open*` messages as the first
//! message on a fresh channel id; the server answers [`Opened`] or [`ChannelError`] +
//! [`Closed`]. Messages listed under a service are only valid on a channel of that kind.

use crate::path::RemotePath;
use crate::wire::{Bytes, DecodeError, Opaque, Reader, Wire};
use crate::{code_enum, record};

/// Error codes carried by [`Error`] (a `u16`, so new codes do not break old peers).
pub mod code {
    pub const UNSUPPORTED: u16 = 1;
    pub const INVALID: u16 = 2;
    pub const NOT_FOUND: u16 = 3;
    pub const TOO_LARGE: u16 = 4;
    pub const NOT_REGULAR: u16 = 5;
    pub const BINARY: u16 = 6;
    pub const IO: u16 = 7;
    pub const REFUSED: u16 = 8;
    /// Client-side: the request's deadline passed (the server was told to cancel).
    pub const TIMEOUT: u16 = 9;
    pub const CANCELLED: u16 = 10;
    pub const BUSY: u16 = 11;
    /// Client-side: the connection is gone.
    pub const DISCONNECTED: u16 = 12;
    /// A service thread panicked.
    pub const PANIC: u16 = 13;
}

// ---- shared records ------------------------------------------------------------------

record! {
    /// Modification time (seconds + nanoseconds since the Unix epoch; `None` when the file
    /// system does not report one) and length: the identity used for external-change
    /// detection (`DiskStamp` / `FileStamp` on the client).
    pub struct Stamp { mtime: Option<(i64, u32)>, len: u64 }
    ext {
        /// (device, inode) of the file (protocol 4): a file REPLACED by another with the same
        /// length and time is still another file.
        id: Option<(u64, u64)> = None,
    }
}

code_enum! { pub enum EntryKindW { File = 0, Dir = 1, Symlink = 2 } }
code_enum! { pub enum FsKind { Created = 0, Modified = 1, Removed = 2, Renamed = 3 } }
code_enum! { pub enum GitKindW { Modified = 0, Added = 1, Deleted = 2, Renamed = 3, Untracked = 4, Ignored = 5, Conflicted = 6 } }
code_enum! {
    /// Document encodings (as `ferrum_text::Encoding`).
    pub enum EncodingW { Utf8 = 0, Utf8Bom = 1, Utf16Le = 2, Utf16Be = 3 }
}
code_enum! { pub enum EolW { Lf = 0, Crlf = 1 } }
code_enum! {
    /// `Changed` (protocol 4, capability `save-guard`): the file is not the one the save was
    /// prepared for; it was not touched.
    pub enum SaveFailKind { ReadOnly = 0, Lossy = 1, Other = 2, Changed = 3 }
}
code_enum! { pub enum FileOpKind { CreateFile = 0, CreateDir = 1, Rename = 2, Delete = 3, Copy = 4, Move = 5 } }
code_enum! {
    /// A network operation (protocol 7, capability `git-sync`; `ferrum_workspace::git::net`).
    pub enum GitNetOpW { Fetch = 0, Pull = 1, Push = 2, Sync = 3, Publish = 4 }
}
code_enum! {
    /// Why a network operation failed (`ferrum_workspace::git::net::NetErrorKind`).
    pub enum GitNetErrW { Auth = 0, Conflict = 1, DirtyWorkTree = 2, PushRejected = 3, NoUpstream = 4, Cancelled = 5, Restricted = 6, Other = 7 }
}
code_enum! {
    /// `Init` (protocol 3, capability `git-init`): `git init` in the channel's directory.
    pub enum GitOpKind { Stage = 0, Unstage = 1, Discard = 2, Commit = 3, Checkout = 4, CreateBranch = 5, Init = 6 }
}
code_enum! {
    /// LSP `WorkspaceEdit` resource operations (protocol 3, `ResourceOpReq`).
    pub enum ResourceOpKind { Create = 0, Rename = 1, Delete = 2 }
}
code_enum! { pub enum UntrackedW { Skip = 0, Trash = 1, Delete = 2 } }
code_enum! {
    /// Why the repository could not be read (protocol 18, capability `git-problem`;
    /// `ferrum_workspace::git::RepoProblem`).
    pub enum GitProblemKindW { Unsafe = 0, GitMissing = 1, Cancelled = 2, Failed = 3 }
}

record! { pub struct ListEntry { name: Bytes, kind: EntryKindW, is_dir: bool, ignored: bool } }
record! { pub struct FsEventW { path: RemotePath, kind: FsKind } }
record! { pub struct MatchW { path: RemotePath, rel_path: String, score: u32, indices: Vec<u32> } }
record! {
    pub struct SearchQueryW {
        pattern: String,
        regex: bool,
        case_sensitive: bool,
        whole_word: bool,
        include_globs: Vec<String>,
        exclude_globs: Vec<String>,
        max_results: u64,
    }
}
record! { pub struct LineMatchW { line_number: u64, text: String, ranges: Vec<(u32, u32)>, offset: u32 } }
record! { pub struct FileMatchesW { path: RemotePath, matches: Vec<LineMatchW>, stamp: Option<Stamp> } }
record! { pub struct ReplaceOutcomeW { path: RemotePath, count: u64, error: Option<String> } }
record! {
    /// `text`: for `Unsafe` the path git suggested for `safe.directory`, for `Failed` the first
    /// line of git's error; both already free of URL credentials. Empty otherwise.
    pub struct RepoProblemW { kind: GitProblemKindW, text: String }
}
record! { pub struct RepoInfoW { root: RemotePath, git_dir: RemotePath, opened_root: Option<RemotePath> } }
record! {
    pub struct BranchW {
        name: Option<String>,
        detached: bool,
        oid: Option<String>,
        upstream: Option<String>,
        ahead: u32,
        behind: u32,
    }
    ext {
        /// The repository's remotes (protocol 7), filled only for a named branch without an
        /// upstream (`BranchInfo::remotes`).
        remotes: Vec<String> = Vec::new(),
    }
}
record! {
    pub struct StatusW {
        path: RemotePath,
        kind: GitKindW,
        staged: bool,
        index: Option<GitKindW>,
        worktree: Option<GitKindW>,
        renamed_from: Option<RemotePath>,
    }
}
record! { pub struct BranchEntryW { name: String, is_current: bool, is_remote: bool } }
record! { pub struct ServerKeyW { language_id: String, root: RemotePath } }
record! {
    /// One language server file of the editor's component list (protocol 22): the component
    /// id (`lsp-<server>-<platform>`), the plain file name, the size and the SHA-256 (32
    /// bytes). The host checks every field itself and never takes a path from it.
    pub struct LspFileW { id: String, file: String, size: u64, sha256: Bytes }
    ext {
        /// A language server of several files (protocol 23, capability `lsp-trees`): `file` is
        /// the archive its files are unpacked from on the host, `size` and `sha256` are the
        /// archive's, and this is the digest of the unpacked files (32 bytes), which the host
        /// checks after unpacking and again before it starts the program. `None`: the file is
        /// the program.
        tree: Option<Bytes> = None,
    }
}
record! {
    pub struct ServerConfigW {
        command: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
        init_options_json: Option<String>,
        language_ids: Vec<String>,
        allow_utf8: bool,
    }
    ext {
        /// Other command lines for the same languages (`command`, `args`), in order (protocol
        /// 21): the first whose program is found on the host is started, `command` first. A
        /// server that does not read them starts `command` only.
        alternatives: Vec<(String, Vec<String>)> = Vec::new(),
        /// The file the host may start for `command` when the program is on its `PATH` under
        /// none of the command lines (protocol 22, capability `lsp-install`): the copy in the
        /// host's store, only while its size and SHA-256 equal these. `None`: nothing is
        /// started from the store.
        installable: Option<LspFileW> = None,
    }
}
record! { pub struct LspServerStatusW { server: ServerKeyW, status: u8, reason: u8 } }
/// The most bytes of program text one terminal event carries to the UI: a title, or a
/// notification's title and body together. The bound of the local path (`ferrum-term` keeps
/// titles of at most 4096 bytes and drops a longer notification whole); a client holds a
/// server to it.
pub const TERM_TEXT_MAX: usize = 4096;
record! {
    /// `kind`: 0 title, 1 bell, 2 exit (`code`), 3 clipboard store (`text`),
    /// 4 clipboard blocked (`bytes`), 5 cwd changed (`path`); with the capability
    /// `terminal-agents`, only for an `OpenTerminal` with `notify`: 6 notification (`text`
    /// the body, `title`), 7 progress (`bytes`: 0 clear, 1 working, 2 error, 4 paused).
    /// An older client skips the kinds it does not know.
    pub struct TermEventW { kind: u8, text: String, code: Option<i32>, bytes: u64, path: Option<RemotePath> }
    ext {
        /// Kind 6: the notification's title (may be empty).
        title: String = String::new(),
    }
}
record! {
    /// One changed viewport row: `cells` is the run encoding of `ferrum-remote-proto::term`.
    pub struct TermRowW { index: u16, selection: Option<(u16, u16)>, cells: Bytes }
}

// ---- control channel -------------------------------------------------------------------

record! {
    pub struct Hello { proto: u16, min_compat: u16, build_id: String, version: String, caps: Vec<String> }
}
record! {
    pub struct Welcome {
        proto: u16,
        min_compat: u16,
        build_id: String,
        version: String,
        caps: Vec<String>,
        pid: u32,
        arch: String,
        os: String,
    }
}
record! { pub struct Ping { id: u64, payload: Bytes } }
record! { pub struct Pong { id: u64, payload: Bytes } }
record! { pub struct Shutdown {} }
record! { pub struct Error { id: u64, code: u16, message: String } }
record! { pub struct Cancel { id: u64 } }
record! { pub struct Close {} }
record! { pub struct Closed { reason: String } }
record! { pub struct ChannelError { code: u16, message: String } }
record! { pub struct EnvQuery { id: u64 } }
record! {
    pub struct EnvInfo {
        id: u64,
        home: RemotePath,
        shell: String,
        user: String,
        uid: u32,
        distro: String,
        os_pretty: String,
        os_id: String,
        os_version: String,
        kernel: String,
        arch: String,
        libc: String,
        automount_root: String,
        wsl2: bool,
        server_version: String,
        build_id: String,
        pid: u32,
        temp_dir: RemotePath,
    }
    ext {
        /// WSL interop (running Windows programs) is enabled in the distro.
        interop: bool = false,
        /// The login-shell environment was captured and is the base environment of every
        /// process the server starts (language servers, git, terminals).
        login_env: bool = false,
        /// What capturing it took (ms), or why it failed.
        login_env_ms: u32 = 0,
        login_env_error: Option<String> = None,
        /// `PATH` as the server's children see it.
        path: String = String::new(),
    }
}
record! { pub struct PathQuery { id: u64, path: RemotePath, canonicalize: bool } }
record! {
    /// `kind`: 0 missing, 1 file, 2 dir, 3 symlink (dangling), 4 other.
    pub struct PathInfo {
        id: u64,
        kind: u8,
        canonical: Option<RemotePath>,
        stamp: Option<Stamp>,
        readonly: bool,
    }
    ext {
        /// The identity fields below are valid (the path exists and could be stat'ed; they
        /// describe the canonical path when `canonicalize` was asked, else the path itself,
        /// following symlinks).
        ident: bool = false,
        /// `st_dev` / `st_ino`: the file's identity on the server (trust decisions key a
        /// folder by it, so a folder replaced by another one under the same name is new).
        dev: u64 = 0,
        ino: u64 = 0,
        /// Birth time (seconds, nanoseconds since the Unix epoch) from `statx`; `None` where
        /// the file system reports none.
        btime: Option<(i64, u32)> = None,
        /// The path is a mount point (its device differs from its parent's, or it is listed
        /// in `/proc/self/mountinfo`).
        mount_point: bool = false,
        /// Some mount point of `/proc/self/mountinfo` lies strictly below the path.
        contains_mount: bool = false,
        /// Protocol 15 (`agent-scratch`): the canonical path is a scratch folder of Agent
        /// Mode on the server's host (`ferrum_agent::scratch::is_scratch_in` with the
        /// server's scratch root, computed now from the path, owner and mode; only answered
        /// when `canonicalize` was asked). An older server: never.
        scratch: bool = false,
    }
}
record! { pub struct SettingsQuery { id: u64, root: RemotePath } }
record! {
    /// The remote workspace layer (`<root>/.vscode/settings.json`, JSONC already parsed and
    /// re-serialized as JSON; `{}` when absent).
    pub struct SettingsLayer { id: u64, json: String, path: Option<RemotePath>, error: Option<String> }
}
record! {
    /// Create a fresh directory under the server's temp dir (owned by this session: it is
    /// removed on shutdown and [`RemoveTemp`] may remove it).
    pub struct MkTemp { id: u64, prefix: String }
}
record! { pub struct RemoveTemp { id: u64, path: RemotePath } }
record! { pub struct Done { id: u64, path: Option<RemotePath> } }
record! {
    /// Many small file-system questions in one round trip (protocol 14, capability
    /// `path-probe`; Ctrl+click's resolver and definition search in a remote window): the
    /// kind of each of `paths` (0 missing, 1 file, 2 dir, as [`PathInfo`]), the text of each
    /// of `read` (UTF-8 files up to 1 MiB; with `contains` non-empty only files containing
    /// it), the entries of each of `list` (names, a directory's with a trailing `/`). The
    /// server bounds every list (see `ferrum-server`), and answers [`PathProbed`].
    pub struct PathProbe { id: u64, paths: Vec<RemotePath>, read: Vec<RemotePath>, contains: String, list: Vec<RemotePath> }
}
record! {
    /// The answer to [`PathProbe`], index for index: `texts[i]` is `None` when `read[i]`
    /// was missing, too large, not UTF-8, without `contains`, or past the answer's budget.
    pub struct PathProbed { id: u64, kinds: Vec<u8>, texts: Vec<Option<String>>, lists: Vec<Vec<String>> }
}
record! {
    /// Protocol 15 (`agent-scratch`): make a new scratch folder of Agent Mode on the server's
    /// host (`<scratch root>/<yyyymmdd>-<6 hex>`, root and folder 0700, owned by the user:
    /// `ferrum_agent::scratch::create_in` with the server's root). Answered by
    /// [`ScratchMade`].
    pub struct ScratchNew { id: u64 }
}
record! {
    /// The new folder (canonical), or `error` (no scratch root on that host, it is refused,
    /// the folder could not be made).
    pub struct ScratchMade { id: u64, path: Option<RemotePath>, error: String }
}
record! {
    /// Protocol 15 (`agent-scratch`): which of `programs` the server would start (its own
    /// program policy and login `PATH`, outside every folder): one answer per program in
    /// [`AgentFound`]. Nothing is run. Used to choose where a chat without a project goes.
    pub struct AgentFind { id: u64, programs: Vec<AgentProgramW> }
}
record! { pub struct AgentFound { id: u64, found: Vec<bool> } }
record! {
    /// Protocol 17 (`vault-relay`): the editor asks the server to listen
    /// (`on`) on a loopback port of the remote host for the agents of this connection, or to
    /// stop (`!on`: the listener and every relayed connection close). Answered
    /// [`VaultRelayListening`] or [`Error`]; an older server answers `UNSUPPORTED`.
    pub struct VaultRelayListen { id: u64, on: bool }
}
record! {
    /// The relay's state after [`VaultRelayListen`]: `port` of `127.0.0.1` (0: not listening),
    /// and how many accepted connections were closed with nothing relayed so far: `other`
    /// (another user's), `unknown` (a user that could not be told, on Linux) and `busy` (over
    /// the server's limit of connections at once).
    pub struct VaultRelayListening { id: u64, port: u16, other: u64, unknown: u64, busy: u64 }
}

// ---- channel opening ---------------------------------------------------------------------

record! { pub struct OpenFs {} }
record! { pub struct OpenTree { root: RemotePath, excludes: Vec<String>, use_trash: bool } }
record! { pub struct OpenWatcher { debounce_ms: u32 } }
record! {
    pub struct OpenFinder { root: RemotePath, limit: u32 }
    ext {
        /// The server feeds the fs events of every watcher channel of this connection to
        /// this finder itself; the client must not forward them (`FinderApply`).
        server_events: bool = false,
    }
}
record! { pub struct OpenSearch { root: RemotePath, query: SearchQueryW } }
record! { pub struct OpenReplace { query: SearchQueryW, replacement: String, files: Vec<RemotePath> } }
record! {
    pub struct OpenGit { dir: RemotePath, trusted: bool, watch: bool }
    ext {
        /// The server feeds the fs events of every watcher channel of this connection to
        /// this repository's status refresh itself; the client must not forward them
        /// (`GitFsEvents`).
        server_events: bool = false,
    }
}
record! { pub struct OpenLsp {} }
record! {
    /// The host's store of language servers (protocol 22, capability `lsp-install`): one
    /// channel carries the questions, one transfer at a time and the removals.
    pub struct OpenLspStore {}
}
record! {
    pub struct OpenTerminal {
        shell: Option<String>,
        args: Vec<String>,
        cwd: Option<RemotePath>,
        env: Vec<(String, String)>,
        cols: u16,
        rows: u16,
        scrollback: u32,
        osc52: u8,
        visibility: u8,
    }
    ext {
        /// Capability `terminal-agents`: the agent host channel of this connection whose
        /// folder and trust a terminal agent gets; non-zero makes this terminal a terminal
        /// agent, started only under the server's agent rules.
        /// A client sends it only to a server with the capability: an older one
        /// ignores the field and would start a plain terminal.
        agent_host: u32 = 0,
        /// The real program the user was shown; a different resolution is refused.
        expect: Option<RemotePath> = None,
        /// The project-configuration decision for this start (required with `agent_host`).
        gate: Option<AgentGateW> = None,
        /// Report notifications and progress (event kinds 6 and 7).
        notify: bool = false,
        /// The whole launch prefix the user was shown and approved, `exec` first: the program,
        /// or the interpreter, its arguments and the script of an `env` script or an npm shim
        /// (`AgentResolved.launch` of the server's own resolution, which the local
        /// fingerprint covers as `exec` + `pre`). The server refuses the start on ANY
        /// difference between its resolution and this vector, item by item, and refuses a
        /// terminal agent with an empty one. Bounded as [`LaunchW`] says. Paths are
        /// bound, not the programs' contents, as locally.
        expect_launch: LaunchW = LaunchW::default(),
        /// Capability `terminal-chat` (protocol 20): a terminal in a chat, the host user's
        /// shell started by the server's own rules (`ferrum-server`'s `TermSvc::open_chat`):
        /// `shell` only as an absolute path (`None`: the user's login shell), no `FERRUM_`
        /// name in its environment (nor `FERRUM_REMOTE`), OSC 52 denied, stopped with the
        /// server on Linux together with its background jobs (except jobs left by a shell that
        /// exited on its own, protocol 20), no frame while hidden; refused
        /// together with any terminal-agent field and with a non-empty `env`. A
        /// client sends it only to a server with the capability: an older one ignores the
        /// field and would start a plain terminal.
        chat: bool = false,
        /// Capability `vault-terminals` (protocol 24): this terminal gets an address of the
        /// editor's Vault, a loopback port of the host that only programs of its shell may use
        /// ([`VaultTermW`]). Refused together with `chat` and with any terminal-agent field. A
        /// client sends it only to a server with the capability: an older one ignores the
        /// field and would start a plain terminal.
        vault: Option<VaultTermW> = None,
    }
}

record! {
    /// The Vault address of one terminal (`OpenTerminal.vault`). The server sets each variable
    /// of `names` to `http://127.0.0.1:<port>/k/<token><path>`, `path` being empty or starting
    /// with `/`. No key is here or in any other message: `token` only names the terminal to the
    /// editor, which answers its requests.
    pub struct VaultTermW { token: Opaque, names: Vec<(String, String)> }
}

/// [`VaultTermW`]: at most this many variables.
pub const VAULT_TERM_MAX_NAMES: usize = 256;

/// [`LaunchW`]: at most this many items (the count of `ferrum_agent::terminal_agent::MAX_ARGS`).
pub const LAUNCH_MAX_ITEMS: usize = 64;
/// [`LaunchW`]: at most this many bytes of all items together (one frame payload,
/// `frame::MAX_FRAME_PAYLOAD`); each item is a path or an argument of at most
/// `path::MAX_PATH_BYTES`.
pub const LAUNCH_MAX_BYTES: usize = crate::frame::MAX_FRAME_PAYLOAD;

/// An argument vector on the wire: the encoding of `Vec<Bytes>`, decoded with bounds. More
/// than [`LAUNCH_MAX_ITEMS`] items, an item longer than `path::MAX_PATH_BYTES`, more than
/// [`LAUNCH_MAX_BYTES`] together or a NUL byte in an item is a decode error, so the message
/// that holds it is `Invalid` as a whole.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchW(pub Vec<Bytes>);

impl Wire for LaunchW {
    fn put(&self, w: &mut Vec<u8>) {
        self.0.put(w)
    }
    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let n = r.count(Bytes::MIN_SIZE)?;
        if n > LAUNCH_MAX_ITEMS {
            return Err(DecodeError::TooLong);
        }
        let mut v = Vec::with_capacity(n);
        let mut total = 0usize;
        for _ in 0..n {
            let len = u32::get(r)? as usize;
            total += len;
            if len > crate::path::MAX_PATH_BYTES || total > LAUNCH_MAX_BYTES {
                return Err(DecodeError::TooLong);
            }
            let b = r.take(len)?;
            if b.contains(&0) {
                return Err(DecodeError::Invalid("NUL in an argument"));
            }
            v.push(Bytes(b.to_vec()));
        }
        Ok(LaunchW(v))
    }
    const MIN_SIZE: usize = 4;
}

impl crate::arb::Arb for LaunchW {
    fn arb(g: &mut crate::arb::Gen) -> Self {
        let items: Vec<Bytes> = crate::arb::Arb::arb(g);
        LaunchW(items.into_iter().take(LAUNCH_MAX_ITEMS).map(|b| Bytes(b.0.into_iter().map(|c| c.max(1)).collect())).collect())
    }
}
record! { pub struct Opened { pid: u32, info: String } }

// ---- fs (documents) ----------------------------------------------------------------------

record! { pub struct DocLoad { id: u64, path: RemotePath, max_bytes: u64 } }
record! {
    /// First reply to [`DocLoad`]: what will follow ([`DocData`] chunks totalling `size`
    /// bytes, then [`DocEnd`]). `encoding` is BOM detection; the client decodes.
    pub struct DocHead { id: u64, stamp: Stamp, size: u64, encoding: EncodingW, readonly: bool }
    ext {
        /// The file's canonical path on the server (`realpath`): one path <=> one document
        /// (protocol 3, capability `doc-identity`).
        canonical: Option<RemotePath> = None,
    }
}
record! { pub struct DocData { id: u64, bytes: Bytes } }
record! {
    pub struct DocEnd { id: u64 }
    ext {
        /// Raw byte length and `ferrum_text::hash::hash128` of every byte sent (`h1`, `h2`):
        /// the identity a crash-recovery journal's base is matched against (protocol 3).
        len: u64 = 0,
        hash: Option<(u64, u64)> = None,
    }
}
record! {
    pub struct DocSaveBegin {
        id: u64,
        path: RemotePath,
        encoding: EncodingW,
        eol: EolW,
        overwrite_readonly: bool,
        allow_lossy: bool,
        create_parents: bool,
        total_len: u64,
    }
    ext {
        /// Two-step save (protocol 3, capability `save-two-phase`): the server writes and
        /// fsyncs the temp file, answers [`DocSavePrepared`] with the identity of the bytes
        /// and renames only after [`DocSaveFinish`] `commit` (the client makes its journal's
        /// saved record durable in between). Abort, cancel or a lost connection remove the
        /// temp file; the target is never touched.
        two_phase: bool = false,
        /// The identity guard (protocol 4, capability `save-guard`): the server compares the
        /// file with `believed` (what the client's document believes is on disk; `None`: no
        /// file) before it writes and again right before the rename into place — a target
        /// that was absent is created without ever replacing one; one that existed is
        /// replaced only while it is still that file, unchanged. `overwrite`: the user chose
        /// to replace the file — `only`: just the one they were shown (`only_stamp`; `None`:
        /// none was there). A mismatch: nothing is touched, `SaveFailKind::Changed`.
        guard: bool = false,
        believed: Option<Stamp> = None,
        overwrite: bool = false,
        only: bool = false,
        only_stamp: Option<Stamp> = None,
    }
}
record! { pub struct DocSaveData { id: u64, text: Bytes } }
record! { pub struct DocSaveCommit { id: u64 } }
record! { pub struct DocSaved { id: u64, stamp: Stamp } }
record! {
    pub struct DocSaveFailed { id: u64, kind: SaveFailKind, message: String }
    ext {
        /// `Changed`: found after the bytes had been written to the temp file (the file
        /// changed WHILE the save ran); what was found at the path instead (`None`: no file).
        written: bool = false,
        found: Option<Stamp> = None,
    }
}
record! {
    /// The temp file of a two-phase save is written and synced: `len` / `hash` (`h1`, `h2` of
    /// `hash128`) identify exactly the bytes a commit makes the file.
    pub struct DocSavePrepared { id: u64, len: u64, hash: (u64, u64) }
    ext {
        /// The file will be rewritten in place (hard links, ...), not renamed over: the new
        /// bytes become visible while they are written (the journal keeps a full snapshot).
        in_place: bool = false,
    }
}
record! { pub struct DocSaveFinish { id: u64, commit: bool } }
record! {
    /// One LSP resource operation, executed by the server with `ferrum_workspace::fsops`
    /// (every path strictly inside one of `roots`, checked again at the moment of the
    /// operation; deletes go to the trash). Protocol 3, capability `resource-ops`.
    pub struct ResourceOpReq {
        id: u64,
        kind: ResourceOpKind,
        path: RemotePath,
        dest: Option<RemotePath>,
        overwrite: bool,
        ignore_if_exists: bool,
        recursive: bool,
        ignore_if_not_exists: bool,
        roots: Vec<RemotePath>,
    }
}
record! {
    /// `applied`: 0 created, 1 renamed, 2 deleted (trashed), 3 skipped; `error` set on failure.
    pub struct ResourceOpDone { id: u64, applied: u8, path: Option<RemotePath>, dest: Option<RemotePath>, error: Option<String> }
}
record! { pub struct Stat { id: u64, path: RemotePath } }
record! { pub struct StatReply { id: u64, stamp: Option<Stamp> } }

// ---- tree ----------------------------------------------------------------------------------

record! { pub struct ListDir { id: u64, dir: RemotePath, parent_ignored: bool, limit: u32 } }
record! { pub struct Listing { id: u64, dir: RemotePath, entries: Vec<ListEntry>, more: u64, error: Option<String> } }
record! { pub struct SetExcludes { globs: Vec<String> } }
record! { pub struct SetUseTrash { on: bool } }
record! {
    pub struct FileOp {
        id: u64,
        op: FileOpKind,
        path: RemotePath,
        dest: Option<RemotePath>,
        new_name: Option<String>,
        permanent: bool,
    }
}
record! {
    pub struct FileOpDone {
        id: u64,
        op: FileOpKind,
        path: RemotePath,
        dest: Option<RemotePath>,
        error: Option<String>,
        trashed: bool,
        skipped: Vec<RemotePath>,
    }
}

// ---- watcher / finder / search -------------------------------------------------------------

record! {
    /// `target`: 0 directory (its direct children), 1 single file.
    pub struct Watch { target: u8, on: bool, path: RemotePath }
}
record! {
    /// `overflowed`: the server dropped individual events under a flood and reports the
    /// affected directories as `Modified` instead (consumers re-list them).
    pub struct FsEvents { events: Vec<FsEventW>, overflowed: bool }
}
record! { pub struct FinderQuery { query: String } }
record! { pub struct FinderRefresh {} }
record! { pub struct FinderApply { events: Vec<FsEventW> } }
record! { pub struct FinderLimit { limit: u32 } }
record! {
    pub struct FinderResults {
        version: u64,
        query: String,
        matches: Vec<MatchW>,
        indexing: bool,
        file_count: u64,
        index_bytes: u64,
    }
}
record! { pub struct SearchFiles { files: Vec<FileMatchesW> } }
record! { pub struct SearchDone { total_matches: u64, files_with_matches: u64, truncated: bool, cancelled: bool } }
record! { pub struct SearchFailed { message: String } }
record! { pub struct SearchCancel {} }
record! { pub struct ReplaceDone { outcomes: Vec<ReplaceOutcomeW> } }

// ---- git -------------------------------------------------------------------------------------

record! { pub struct GitSetTrusted { trusted: bool } }
record! { pub struct GitRefresh {} }
record! {
    /// End the first read of the repository now (protocol 18, capability `git-problem`): the
    /// Source Control view's Cancel. Answered by `GitProblem(Cancelled)`.
    pub struct GitCancelLoad {}
}
record! { pub struct GitOpReq { op: GitOpKind, paths: Vec<RemotePath>, arg: String, untracked: Option<UntrackedW> } }
record! { pub struct GitListBranches {} }
record! { pub struct GitHead { path: RemotePath } }
record! { pub struct GitFsEvents { events: Vec<FsEventW> } }
record! { pub struct GitRepo { repo: Option<RepoInfoW> } }
record! {
    pub struct GitState { root: RemotePath, opened_root: Option<RemotePath>, branch: BranchW, statuses: Vec<StatusW> }
}
record! {
    /// Protocol 18 (capability `git-problem`): why the repository could not be read, `None`
    /// when it can again. The text is free of URL credentials.
    pub struct GitProblem { problem: Option<RepoProblemW> }
}
record! {
    /// Protocol 18: the first read of the repository is taking long (`true`), or ended (`false`).
    pub struct GitSlow { slow: bool }
}
record! { pub struct GitBranches { list: Vec<BranchEntryW>, error: Option<String> } }
record! { pub struct GitHeadContent { path: RemotePath, content: Option<String> } }
record! { pub struct GitOpDone { op: GitOpKind, error: Option<String> } }
record! {
    /// Run a network operation (protocol 7, capability `git-sync`) under the channel's trust
    /// flag (the server refuses it untrusted). `rebase` for Pull / Sync, `remote` for
    /// Publish. Answered by `GitNetDone` with the same `id`.
    pub struct GitNetReq { id: u64, op: GitNetOpW, rebase: bool, remote: String }
}
record! {
    /// Cancel the operation `id`: the server kills its git process tree.
    pub struct GitNetCancel { id: u64 }
}
record! {
    /// A network operation ended: `error` `None` = success. `message` / `url` are free of
    /// credentials; `log` holds the lines for the client's "Git" output channel.
    pub struct GitNetDone { id: u64, error: Option<GitNetErrW>, message: String, url: Option<String>, log: Vec<String> }
}

// ---- lsp ---------------------------------------------------------------------------------------

record! {
    pub struct LspSetConfigs { base: Vec<ServerConfigW>, scoped: Vec<(RemotePath, Vec<ServerConfigW>)> }
}
record! { pub struct LspSetSettings { base_json: String, scoped: Vec<(RemotePath, String)> } }
record! {
    /// Trust decisions the client made (keyed client-side by `wsl+<distro>:<path>`): a
    /// server program inside its server root runs only when that root is under a trusted
    /// folder; a program under an untrusted folder never runs.
    pub struct LspSetTrust { trusted: Vec<RemotePath>, untrusted: Vec<RemotePath> }
}
record! { pub struct LspDidOpen { root: RemotePath, uri: String, language_id: String, version: i32, text: String } }
record! { pub struct LspDidChange { uri: String, version: i32, changes_json: String, full_text: Option<String> } }
record! { pub struct LspDidSave { uri: String, text: Option<String> } }
record! { pub struct LspDidClose { uri: String } }
record! {
    /// `req` is the client's own id (the server maps it onto the language client's id).
    pub struct LspRequest { server: ServerKeyW, req: u64, method: String, params_json: String, supersede: Option<String> }
}
record! { pub struct LspCancel { req: u64 } }
record! { pub struct LspNotify { server: ServerKeyW, method: String, params_json: String } }
record! {
    /// Answer to a server -> client request. `request_json` is the JSON-RPC id as sent.
    pub struct LspRespond {
        server: ServerKeyW,
        request_json: String,
        result_json: Option<String>,
        error: Option<(i64, String)>,
    }
}
record! { pub struct LspRestart { server: ServerKeyW } }
record! { pub struct LspShutdown {} }
record! {
    /// Resource limits of the hosted manager (protocol 3, capability `lsp-limits`): `json` =
    /// `{"default": {..}, "perLanguage": {"rust": {..}}}` (see `ferrum_remote::lsp::limits_json`).
    pub struct LspSetLimits { json: String }
}
record! {
    /// One `LspEvent` of one server, as a JSON object (see the client's `lspcodec`).
    pub struct LspEventMsg { server: ServerKeyW, event_json: String }
}
record! {
    /// `kind`: 0 started (`flag` = restart, `docs` = URIs to re-open), 1 not installed
    /// (`text` = command), 2 restarting (`num` = attempt, `num2` = delay ms), 3 failed
    /// (`text` = reason), 4 refused (`text` = command, `text2` = reason), 5 (protocol 22)
    /// cannot run: the program the host started from its store could not be executed there
    /// (`text` = command, `text2` = the first line of the reason); it is not started again.
    pub struct LspManagerMsg {
        kind: u8,
        server: ServerKeyW,
        text: String,
        text2: String,
        num: u64,
        num2: u64,
        flag: bool,
        docs: Vec<String>,
    }
}
record! { pub struct LspStatus { servers: Vec<LspServerStatusW> } }
record! { pub struct LspSupervision { server: ServerKeyW, event_json: String } }

// ---- language server store (protocol 22, capability `lsp-install`) -----------------------------

record! {
    /// What the host has of the catalogue's language servers: answered by [`LspStoreState`]
    /// with one row per server of the host's catalogue. `files`: the editor's files for the
    /// host's platform (a server's row says whether a file of that size is in the store).
    pub struct LspStoreQuery { id: u64, files: Vec<LspFileW> }
}
record! {
    /// `on_path`: the program of that name on the host's login `PATH`. `installed`: the
    /// host's store holds a file of the size [`LspStoreQuery`] named for the server.
    pub struct LspStoreRowW { server: String, on_path: Option<String>, installed: bool }
    ext {
        /// The bytes the installed copy takes on the host's disk (protocol 23); 0: not said.
        bytes: u64 = 0,
    }
}
record! {
    pub struct LspStoreState { id: u64, rows: Vec<LspStoreRowW> }
    ext {
        /// The `go` program on the host's login `PATH` (protocol 23): with it the user may
        /// build gopls there.
        go: Option<String> = None,
        /// gopls on the host: on its login `PATH`, or in the directory Go installs programs
        /// to (protocol 23).
        gopls: Option<String> = None,
    }
}
record! {
    /// Begin sending `file` to the host's store. The host works the destination out itself
    /// (from the id and the SHA-256), accepts one transfer at a time per connection and at
    /// most `file.size` bytes of [`LspStoreData`] with this `id`, then [`LspStoreCommit`].
    /// Answered once: [`LspStoreDone`] when the file is in place (size and SHA-256 equal),
    /// else [`Error`] with nothing left on the host.
    pub struct LspStorePut { id: u64, file: LspFileW }
}
record! { pub struct LspStoreData { id: u64, data: Bytes } }
record! { pub struct LspStoreCommit { id: u64 } }
record! {
    /// Give the transfer up: what was received is deleted. Answered [`Error`] (`CANCELLED`).
    pub struct LspStoreCancel { id: u64 }
}
record! {
    /// Remove the host's stored copies of the server `file_id` names (a component id).
    /// Answered [`LspStoreDone`] or [`Error`].
    pub struct LspStoreRemove { id: u64, file_id: String }
}
record! { pub struct LspStoreDone { id: u64 } }

// ---- terminal ----------------------------------------------------------------------------------

record! { pub struct TermInput { bytes: Bytes, scroll_to_bottom: bool } }
record! { pub struct TermPaste { text: String } }
record! { pub struct TermResize { cols: u16, rows: u16, cell_w: u16, cell_h: u16 } }
record! { pub struct TermVisibility { v: u8 } }
record! {
    /// `mode`: 0 by `delta` lines, 1 to bottom, 2 to top.
    pub struct TermScroll { mode: u8, delta: i32 }
}
record! {
    /// `op`: 0 start (`kind`), 1 update, 2 end, 3 clear, 4 select all.
    pub struct TermSelect { op: u8, kind: u8, row: u32, col: u32, right_half: bool }
}
record! { pub struct TermFocus { focused: bool } }
record! { pub struct TermPalette { colors: Vec<u32> } }
record! { pub struct TermOsc52 { policy: u8 } }
record! { pub struct TermMouse { kind: u8, button: u8, row: u32, col: u32, mods: u8 } }
record! {
    /// `kind`: 0 selection text, 1 link at (row, col), 2 link info at, 3 search
    /// (`text`, `backward`), 4 clear search.
    pub struct TermQuery { id: u64, kind: u8, row: u32, col: u32, text: String, backward: bool }
}
record! {
    pub struct TermQueryReply { id: u64, text: Option<String>, text2: Option<String>, flag: bool, span: Option<(i32, u32, i32, u32)> }
}
record! {
    /// Viewport damage: the rows that changed since the previous frame of this channel
    /// (all rows when `all`), plus cursor, modes and scroll state.
    pub struct TermFrame {
        seq: u64,
        cols: u16,
        rows: u16,
        all: bool,
        cursor: (u16, u16, u8),
        cursor_visible: bool,
        cursor_blinking: bool,
        flags: u8,
        scroll_offset: u32,
        total_lines: u32,
        changed: Vec<TermRowW>,
    }
}
record! { pub struct TermEvents { events: Vec<TermEventW> } }
record! {
    /// The client applied frame `seq`. The server keeps at most two frames unacknowledged
    /// and otherwise lets the grid absorb further output (a flood coalesces into the next
    /// frame instead of queueing).
    pub struct TermAck { seq: u64 }
}
record! {
    /// Client: the terminal's Vault address is over (protocol 24). The server relays no new
    /// connection of it; the port stays taken until the shell ends, so nobody else on the host
    /// gets the requests its programs still send there.
    pub struct TermVaultEnd {}
}

// ---- agents (protocol 5, capability `agents`) ------------------------------------------------
//
// Two kinds of channels. The agent HOST channel (`OpenAgentHost`) answers requests about
// the agent's file system and programs (resolve, probe, configuration scan, folder snapshot,
// path facts, bounded file reads). An agent CHILD channel (`OpenAgentChild`) IS one agent
// process: the open message is the spawn request (the server resolves the program itself,
// re-runs the project-configuration scan and compares it with the accepted key in the same
// step), then the channel carries the child's stdin / stdout / stderr as raw byte chunks and
// its exit; closing the channel kills the child's process tree. The server never looks into
// the bytes. Flow control is the channel's credit window: a client that stops reading stops
// the child (its pipe fills); a child that stops reading stops the client's writer.

record! {
    /// Which agent program: a built-in agent's fixed name (`user_defined` false: the server
    /// accepts only the names it knows) or the `command` of a user-defined agent, which
    /// the client took from the USER settings layer (never a workspace's).
    pub struct AgentProgramW { name: String, user_defined: bool }
    ext {
        /// Capability `terminal-agents`: a terminal agent's `command`; `AgentResolve`
        /// resolves a bare name with the terminal-agent policy. Nothing is run.
        terminal: bool = false,
    }
}
record! {
    /// The project-configuration decision the client holds for a spawn: the launch
    /// profile's tag (part of the key), the accepted key (32 bytes) and whether a decision
    /// that could not be remembered may be used once.
    pub struct AgentGateW { tag: String, accepted: Option<Bytes>, once: bool }
    ext {
        /// Protocol 6 (`agent-guard`): the id of the once-only decision (unique per user
        /// decision, never 0). The server lets each id pass ONE spawn on its host channel;
        /// a replay (or `once` without an id) is refused.
        decision: u64 = 0,
    }
}
record! {
    /// One `lstat` identity (`ferrum_agent::manifest::Stamp`): `kind` is `f`, `l`, `d`, `o`.
    pub struct AgentStampW { len: u64, mtime_ns: i64, ctime_ns: i64, ino: u64, mode: u32, kind: u8 }
    ext {
        /// The device of the path and its creation (birth) time in ns where the file system
        /// keeps one (0: unknown; an older server sends neither) — with `ino`, the identity
        /// of a folder that a reused inode number alone does not give.
        dev: u64 = 0,
        born_ns: i64 = 0,
    }
}
record! {
    /// Ground truth about one path: `real` = the longest existing prefix canonicalized plus
    /// the rest (`error` when that failed); the other fields describe the path itself
    /// (not following a final link).
    pub struct AgentPathW {
        real: Option<RemotePath>,
        error: String,
        exists: bool,
        is_symlink: bool,
        is_dir: bool,
        hard_links: u64,
        len: u64,
        stamp: Option<AgentStampW>,
    }
}
record! {
    /// `change`: 0 created, 1 modified, 2 deleted. `dangerous`: why (empty: it is not).
    pub struct AgentDiffW { path: RemotePath, change: u8, dangerous: String, after: Option<AgentStampW> }
}

record! { pub struct OpenAgentHost { root: RemotePath, trusted: bool } }
record! {
    pub struct OpenAgentChild {
        program: AgentProgramW,
        /// The path the client was shown at detection: a different resolution now is refused.
        expect: Option<RemotePath>,
        args: Vec<Bytes>,
        env: Vec<(String, String)>,
        /// Environment variables set to the resolved path of another program.
        env_programs: Vec<(String, AgentProgramW)>,
        cwd: RemotePath,
        /// The folder as the client knows it: must be the host channel's (protocol 6).
        root: RemotePath,
        trusted: bool,
        /// Protocol 6 (`agent-guard`): required.
        gate: Option<AgentGateW>,
    }
    ext {
        /// Protocol 6 (`agent-guard`): the agent host channel of this connection whose
        /// folder (canonical) and trust the child gets; the server refuses a spawn without
        /// an open one, or whose `root` / `cwd` is not inside that folder.
        host: u32 = 0,
        /// Protocol 10: the permission modes the USER chose for this process
        /// (`launchguard::USER_CHOOSABLE_MODES`, i.e. Claude Code's `auto`). Only a mode
        /// named here may be the value of `--permission-mode`; `bypassPermissions`,
        /// `dontAsk`, `danger-full-access` and the skip flags are refused whatever it says.
        user_modes: Vec<String> = Vec::new(),
    }
}
record! { pub struct AgentResolve { id: u64, program: AgentProgramW } }
record! {
    /// `launch`: the argv prefix the server starts it with (the interpreter of an `env`
    /// script, its arguments, the script; or just the program). `len` / `mtime`: identity
    /// of the binary (probe cache key).
    pub struct AgentResolved { id: u64, path: Option<RemotePath>, refused: bool, error: String, launch: Vec<Bytes>, len: u64, mtime: Option<(i64, u32)> }
}
record! { pub struct AgentProbe { id: u64, program: AgentProgramW, args: Vec<String>, timeout_ms: u32 } }
record! { pub struct AgentProbeDone { id: u64, ran: bool, code: i32, output: String } }
record! { pub struct AgentScan { id: u64, tag: String } }
record! { pub struct AgentScanDone { id: u64, json: String } }
record! {
    /// Snapshot the channel's root into `slot`; with `compare`, also answer the differences
    /// from that earlier slot; `forget`: slots to drop afterwards.
    pub struct AgentSnapshot { id: u64, slot: u32, compare: Option<u32>, forget: Vec<u32> }
}
record! {
    pub struct AgentSnapshotDone { id: u64, entries: u64, truncated: bool, compared: bool, diff: Vec<AgentDiffW>, diff_cut: bool }
}
record! { pub struct AgentStat { id: u64, paths: Vec<RemotePath> } }
record! { pub struct AgentStatDone { id: u64, facts: Vec<AgentPathW> } }
record! { pub struct AgentRead { id: u64, roots: Vec<RemotePath>, path: RemotePath, max: u64 } }
record! {
    /// `kind`: 0 read (`text`), 1 refused (outside the roots, not a regular file, too
    /// large: `why`), 2 missing / unreadable (`why`).
    pub struct AgentReadDone { id: u64, kind: u8, text: String, why: String }
}
record! {
    /// Protocol 8 (`agent-customize`): one request of the Agent Customizations view, as the
    /// JSON of `ferrum_agent::customize::ops::Request` (scan, a CLI command from the fixed
    /// list, an MCP test, a private launch file, customization files). The server runs it
    /// with ITS rules (Restricted Mode: scan only; programs by its own policy).
    pub struct AgentCustomize { id: u64, json: String }
}
record! { pub struct AgentCustomizeDone { id: u64, json: String } }
record! {
    /// Protocol 11 (`agent-routines`): one unattended routine run in the channel's folder
    /// (JSON: the routine, the gate's launch profile tag, the key the user accepted, the
    /// launch limits). The server resolves the program, checks trust, the mode and the gate
    /// with ITS rules and runs it (`ferrum_agent::routines::run`); the answer is the run's
    /// outcome (`run::outcome_to_json`).
    pub struct AgentRoutine { id: u64, json: String }
}
record! { pub struct AgentRoutineDone { id: u64, json: String } }
record! {
    /// Protocol 12 (`agent-history`): one chat-history request of the channel's folder (JSON:
    /// `ferrum_agent::history::ops`: list / read / trash of Claude Code's own session store).
    /// The server serves ITS folder (the channel's), never one the request names; trash needs
    /// a trusted channel.
    pub struct AgentHistory { id: u64, json: String }
}
record! { pub struct AgentHistoryDone { id: u64, json: String } }
record! {
    /// Protocol 16 (`git-worktrees`): one request of the Source Control Worktrees section, as the JSON of
    /// `ferrum_workspace::git::worktrees::ops::Request`. The server runs it on a thread of its own in the
    /// channel's repository, with its own folder protected.
    pub struct GitWorktrees { id: u64, json: String }
}
record! { pub struct GitWorktreesDone { id: u64, json: String } }
record! {
    /// Protocol 15 (`agent-paths`): the regular files of the channel's folder whose path
    /// (relative to it) matches `query` with Quick Open's fuzzy matcher, best first, at most
    /// `limit` (the server caps it at 400). Answered from the server's snapshot tracker of
    /// the folder (one walk, kept up to date); never a path outside the folder.
    pub struct AgentPaths { id: u64, query: String, limit: u32 }
}
record! {
    /// The matches, relative to the folder with `/`; `more`: further files matched.
    pub struct AgentPathsDone { id: u64, paths: Vec<String>, more: bool }
}
record! { pub struct AgentStarted { pid: u32, cgroup: bool, program: RemotePath } }
record! {
    /// The spawn did not happen. `gate`: the project configuration is not the accepted one
    /// (or could not be checked).
    pub struct AgentRefused { gate: bool, message: String }
}
record! { pub struct AgentStdin { data: Bytes } }
record! { pub struct AgentStdinClose {} }
record! {
    /// The child took `bytes` more of its input: the client may send that much again (it
    /// never has more than `STDIN_WINDOW` bytes unacknowledged, so a child that stops reading
    /// stops the client's writer and nothing queues without bound on the server).
    pub struct AgentStdinAck { bytes: u32 }
}
record! { pub struct AgentStdout { data: Bytes } }
record! { pub struct AgentStderr { data: Bytes } }
record! {
    /// The child exited and all of its output was sent before this.
    pub struct AgentExit { code: Option<i32>, signal: Option<i32> }
}
record! { pub struct AgentKill {} }
record! {
    /// Sent right BEFORE `AgentStarted` when the spawn used up the once-only decision.
    pub struct AgentGateUsed {}
}

// ---- the Vault relay (protocol 17, capability `vault-relay`) --------
//
// The one channel kind the SERVER opens: one per connection its relay listener accepted, on a
// channel id with [`crate::frame::SERVER_CHAN_BIT`] set (the client's own ids never have it).
// The server relays bytes and parses none of them; the editor's Vault endpoint reads them.

record! {
    /// Server: a connection was accepted on the relay's port (its user checked first); its
    /// bytes follow as [`VaultRelayData`]. The editor closes the channel (`Close`) to refuse it.
    pub struct OpenVaultRelay {}
}
record! {
    /// Bytes of the relayed connection, either way, in order (at most 32 KiB each).
    pub struct VaultRelayData { data: Opaque }
}
record! {
    /// The sender's side of the connection ended (the socket's EOF on the server; the
    /// editor's write side shut down): the receiver shuts down its write side. The channel ends
    /// when both sides sent it, or at a `Close` / `Closed` of either side.
    pub struct VaultRelayEof {}
}
record! {
    /// Server (protocol 24, capability `vault-terminals`): a program of the terminal on channel
    /// `terminal` connected to that terminal's `port`; the server checked that it belongs to
    /// the terminal's shell. Its bytes follow as [`VaultRelayData`], on a channel of its own as
    /// [`OpenVaultRelay`]'s. A type of its own: an agent's connection and a terminal's are never
    /// taken for each other.
    pub struct OpenVaultTermRelay { terminal: u32, port: u16 }
}

// ---- collaboration (protocol 13, capability `collab`) -----------------
//
// Served by a hosting Ferrum process to its guests, never by `ferrum-server`. Two channels
// per guest connection: the session channel (`OpenCollabSession`) and the documents channel
// (`OpenCollabDocs`). Presence travels on the documents channel: it must arrive after the
// ops it refers to, and order is guaranteed within a channel only. `generation` is the
// per-guest, per-document sync generation ("gen" in the design text; `gen` is a reserved
// word in Rust 2024): a message of an older generation is ignored by both sides.

code_enum! {
    /// A participant's role.
    pub enum RoleW { Host = 0, ReadWrite = 1, ReadOnly = 2 }
}
record! {
    /// One participant of the roster. `owner`: for an agent, the participant it acts for.
    pub struct ParticipantW { id: u8, name: String, color: u8, role: RoleW, agent: bool, owner: Option<u8> }
}
record! {
    /// Where a participant is: the active document (host `DocId` and its
    /// virtual path), up to 64 selections as (anchor, head) char offsets in the sender's
    /// version, and the viewport.
    pub struct PresenceW { doc: Option<u32>, path: Option<RemotePath>, sels: Vec<(u64, u64)>, top_line: u32, lines: u32 }
}
record! { pub struct OpenCollabSession {} }
record! { pub struct OpenCollabDocs {} }
record! {
    /// The whole roster, sent on every change. `you`: the receiver's participant id.
    pub struct Roster { you: u8, host_name: String, folder_name: String, read_only_session: bool, participants: Vec<ParticipantW> }
}
record! { pub struct FocusRequested { from: u8 } }
record! {
    /// `reason`: 1 the host ended it, 2 the guest was removed, 3 the host closed its window.
    pub struct SessionEnded { reason: u8 }
}
record! { pub struct Notice { code: u16, text: String } }
record! { pub struct FocusRequest {} }
record! { pub struct Leave {} }
record! {
    /// Guest: open the document at a virtual path (answered `DocOpened` + the snapshot, or
    /// `DocOpenFailed`).
    pub struct DocOpen { id: u64, path: RemotePath }
}
record! {
    /// Guest: the snapshot of `generation` is loaded; `replica` is the guest buffer's.
    pub struct DocReady { doc: u32, generation: u32, replica: u64 }
}
record! {
    /// Guest: its new local wire ops (`ferrum_text::oplog::encode`, format 1) and the host
    /// storage index it has integrated up to.
    pub struct DocOps { doc: u32, generation: u32, ops: Vec<Bytes>, ack: u64 }
}
record! { pub struct DocAck { doc: u32, generation: u32, upto: u64 } }
record! { pub struct DocSave { id: u64, doc: u32 } }
record! {
    /// Guest: please resynchronise (a merge error, a convergence mismatch, a gap).
    pub struct DocResync { doc: u32, generation: u32 }
}
record! {
    /// Guest: it closed the document it opened with request `request` (so a close that
    /// crosses a reopen cannot close the new subscription).
    pub struct DocClose { doc: u32, request: u64 }
}
record! {
    /// Guest, after a reconnect: its state (`replica`, the host index it integrated up to)
    /// and every local op the host has not confirmed. The host continues from there or
    /// answers `DocReset`. `replica` 0: the guest has no loaded state.
    pub struct DocResume { doc: u32, generation: u32, replica: u64, upto: u64, ops: Vec<Bytes> }
}
record! { pub struct PresenceMine { presence: PresenceW } }
record! {
    /// Host: the document is open; the snapshot of `size` bytes follows.
    pub struct DocOpened { id: u64, doc: u32, generation: u32, canonical: RemotePath, size: u64 }
}
record! {
    /// `kind`: a [`code`] value (`NOT_FOUND` for anything the jail refuses).
    pub struct DocOpenFailed { id: u64, kind: u16, message: String }
}
record! {
    /// One chunk of the snapshot text (LF-only UTF-8, at most 256 KiB, split at char
    /// boundaries).
    pub struct DocSnap { doc: u32, generation: u32, data: String }
}
record! {
    /// The end of a snapshot: the text's char count and `hash128` (high, low), the floor
    /// (`(replica, seq)`), the document length at the floor, the graph ops since the floor
    /// (encoded wire ops, storage order) and the host storage index the snapshot is at.
    pub struct DocSnapEnd {
        doc: u32,
        generation: u32,
        chars: u64,
        hash: (u64, u64),
        floor: Option<(u64, u64)>,
        floor_chars: u64,
        tail: Vec<Bytes>,
        upto: u64,
        eol: EolW,
        encoding: EncodingW,
        readonly: bool,
        dirty: bool,
    }
}
record! { pub struct DocReplicaRefused { doc: u32, generation: u32 } }
record! {
    /// Host: graph ops with storage index `from..upto` except the receiver's own (the
    /// host-to-guest `DocOps` of the design text; a distinct type because its fields
    /// differ). `your_seq`: one past the highest seq of the receiver's ops the host has
    /// integrated (0: none). `floor`: the host's current floor.
    pub struct DocRelay { doc: u32, generation: u32, from: u64, ops: Vec<Bytes>, upto: u64, your_seq: u64, floor: Option<(u64, u64)> }
}
record! { pub struct DocFloor { doc: u32, generation: u32, floor: (u64, u64) } }
record! {
    /// Host: the document's saved state. The guest is clean iff `!dirty`, it has
    /// integrated exactly up to `at_index` and it has no local op at or beyond `your_seq`.
    /// `serial` grows with every `DocState` sent to this guest.
    pub struct DocState {
        doc: u32,
        generation: u32,
        serial: u64,
        dirty: bool,
        at_index: u64,
        your_seq: u64,
        readonly: bool,
        eol: EolW,
        encoding: EncodingW,
    }
}
record! {
    /// Host: its text at `upto` (with the receiver's ops below `your_seq`) has `chars`
    /// chars and, for a document of at most 1 MiB, this `hash128`.
    pub struct DocCheck { doc: u32, generation: u32, upto: u64, your_seq: u64, chars: u64, hash: Option<(u64, u64)> }
}
record! { pub struct DocSaveDone { id: u64, ok: bool, message: String } }
record! {
    /// Host: the guest's state of this document is replaced; a snapshot of `size` bytes in
    /// `generation` follows. `reason`: see `ferrum_collab::sync::ResyncReason`.
    pub struct DocReset { doc: u32, generation: u32, reason: u8, size: u64 }
}
record! { pub struct DocMoved { doc: u32, path: RemotePath } }
record! {
    /// `reason`: 0 closed, 1 deleted, 2 no longer shared.
    pub struct DocClosed { doc: u32, reason: u8 }
}
record! { pub struct PresenceOf { participant: u8, presence: PresenceW } }

impl<A: Wire, B: Wire, C: Wire, D: Wire> Wire for (A, B, C, D) {
    fn put(&self, w: &mut Vec<u8>) {
        self.0.put(w);
        self.1.put(w);
        self.2.put(w);
        self.3.put(w);
    }
    fn get(r: &mut Reader<'_>) -> crate::wire::Result<Self> {
        Ok((A::get(r)?, B::get(r)?, C::get(r)?, D::get(r)?))
    }
}

/// Bit marking a request type.
pub const REQUEST_BIT: u16 = 0x8000;

macro_rules! messages {
    ($( $id:literal => $v:ident ),* $(,)?) => {
        /// A decoded message.
        #[derive(Debug, Clone, PartialEq)]
        #[allow(clippy::large_enum_variant)] // one value per message in flight; boxing would allocate twice
        pub enum Msg {
            $( $v($v), )*
            /// A type this version does not know (from a newer peer). `id` is set for requests.
            Unknown { ty: u16, id: Option<u64> },
            /// A known type whose body failed to decode.
            Invalid { ty: u16, id: Option<u64>, error: DecodeError },
        }

        $( impl From<$v> for Msg { fn from(x: $v) -> Msg { Msg::$v(x) } } )*

        impl Msg {
            pub fn type_id(&self) -> u16 {
                match self {
                    $( Msg::$v(_) => $id, )*
                    Msg::Unknown { ty, .. } | Msg::Invalid { ty, .. } => *ty,
                }
            }

            pub fn name(&self) -> &'static str {
                match self {
                    $( Msg::$v(_) => stringify!($v), )*
                    Msg::Unknown { .. } => "Unknown",
                    Msg::Invalid { .. } => "Invalid",
                }
            }

            /// Encode (`Unknown` / `Invalid` encode to their type id only).
            pub fn encode(&self) -> Vec<u8> {
                let mut w = Vec::with_capacity(64);
                self.type_id().put(&mut w);
                match self {
                    $( Msg::$v(x) => x.put(&mut w), )*
                    Msg::Unknown { .. } | Msg::Invalid { .. } => {}
                }
                w
            }

            /// Decode one message. Never fails: see [`Msg::Unknown`] / [`Msg::Invalid`].
            pub fn decode(b: &[u8]) -> Msg {
                let mut r = Reader::new(b);
                let ty = match u16::get(&mut r) {
                    Ok(t) => t,
                    Err(e) => return Msg::Invalid { ty: 0, id: None, error: e },
                };
                let id = peek_request_id(ty, &b[2..]);
                match ty {
                    $( $id => match <$v as Wire>::get(&mut r) {
                        Ok(x) => Msg::$v(x),
                        Err(error) => Msg::Invalid { ty, id, error },
                    }, )*
                    _ => Msg::Unknown { ty, id },
                }
            }
        }

        /// Every type id this version knows (tests).
        pub const ALL_TYPES: &[u16] = &[$( $id ),*];

        /// A random message of type `ty` (tests and fuzzing).
        pub fn arb_of_type(ty: u16, g: &mut crate::arb::Gen) -> Option<Msg> {
            match ty {
                $( $id => Some(Msg::$v(<$v as crate::arb::Arb>::arb(g))), )*
                _ => None,
            }
        }
    };
}

/// For a request type, the `id` field (first field of the record: after its `u32` length).
fn peek_request_id(ty: u16, body: &[u8]) -> Option<u64> {
    if ty & REQUEST_BIT == 0 || body.len() < 12 {
        return None;
    }
    let mut a = [0u8; 8];
    a.copy_from_slice(&body[4..12]);
    Some(u64::from_le_bytes(a))
}

messages! {
    0x0001 => Hello,
    0x0002 => Welcome,
    0x8003 => Ping,
    0x0004 => Pong,
    0x0005 => Shutdown,
    0x0006 => Error,
    0x0007 => Cancel,
    0x0008 => Close,
    0x0009 => Closed,
    0x000A => ChannelError,
    0x800B => EnvQuery,
    0x000C => EnvInfo,
    0x800D => PathQuery,
    0x000E => PathInfo,
    0x800F => SettingsQuery,
    0x0010 => SettingsLayer,
    0x8011 => MkTemp,
    0x8012 => RemoveTemp,
    0x0013 => Done,
    0x8014 => PathProbe,
    0x0015 => PathProbed,
    0x8016 => ScratchNew,
    0x0017 => ScratchMade,
    0x8018 => AgentFind,
    0x0019 => AgentFound,
    0x801A => VaultRelayListen,
    0x001B => VaultRelayListening,

    0x0101 => OpenFs,
    0x0102 => OpenTree,
    0x0103 => OpenWatcher,
    0x0104 => OpenFinder,
    0x0105 => OpenSearch,
    0x0106 => OpenReplace,
    0x0107 => OpenGit,
    0x0108 => OpenLsp,
    0x0109 => OpenTerminal,
    0x010A => OpenAgentHost,
    0x010B => OpenAgentChild,
    0x0110 => Opened,
    0x0111 => OpenCollabSession,
    0x0112 => OpenCollabDocs,
    0x0113 => OpenVaultRelay,
    0x0114 => OpenLspStore,
    0x0115 => OpenVaultTermRelay,

    0x8201 => DocLoad,
    0x0202 => DocHead,
    0x0203 => DocData,
    0x0204 => DocEnd,
    0x8205 => DocSaveBegin,
    0x0206 => DocSaveData,
    0x0207 => DocSaveCommit,
    0x0208 => DocSaved,
    0x0209 => DocSaveFailed,
    0x820A => Stat,
    0x020B => StatReply,
    0x020C => DocSavePrepared,
    0x020D => DocSaveFinish,
    0x820E => ResourceOpReq,
    0x020F => ResourceOpDone,

    0x8301 => ListDir,
    0x0302 => Listing,
    0x0303 => SetExcludes,
    0x0304 => SetUseTrash,
    0x8305 => FileOp,
    0x0306 => FileOpDone,

    0x0401 => Watch,
    0x0402 => FsEvents,

    0x0501 => FinderQuery,
    0x0502 => FinderRefresh,
    0x0503 => FinderApply,
    0x0504 => FinderResults,
    0x0505 => FinderLimit,

    0x0601 => SearchFiles,
    0x0602 => SearchDone,
    0x0603 => SearchFailed,
    0x0604 => SearchCancel,
    0x0605 => ReplaceDone,

    0x0701 => GitSetTrusted,
    0x0702 => GitRefresh,
    0x0703 => GitOpReq,
    0x0704 => GitListBranches,
    0x0705 => GitHead,
    0x0706 => GitFsEvents,
    0x0707 => GitNetReq,
    0x0708 => GitNetCancel,
    0x070A => GitCancelLoad,
    0x8709 => GitWorktrees,
    0x0710 => GitRepo,
    0x0711 => GitState,
    0x0712 => GitBranches,
    0x0713 => GitHeadContent,
    0x0714 => GitOpDone,
    0x0715 => GitNetDone,
    0x0716 => GitWorktreesDone,
    0x0717 => GitProblem,
    0x0718 => GitSlow,

    0x0801 => LspSetConfigs,
    0x0802 => LspSetSettings,
    0x0803 => LspSetTrust,
    0x0804 => LspDidOpen,
    0x0805 => LspDidChange,
    0x0806 => LspDidSave,
    0x0807 => LspDidClose,
    0x0808 => LspRequest,
    0x0809 => LspCancel,
    0x080A => LspNotify,
    0x080B => LspRespond,
    0x080C => LspRestart,
    0x080D => LspShutdown,
    0x080E => LspSetLimits,
    0x0820 => LspEventMsg,
    0x0821 => LspManagerMsg,
    0x0822 => LspStatus,
    0x0823 => LspSupervision,

    0x0901 => TermInput,
    0x0902 => TermPaste,
    0x0903 => TermResize,
    0x0904 => TermVisibility,
    0x0905 => TermScroll,
    0x0906 => TermSelect,
    0x0907 => TermFocus,
    0x0908 => TermPalette,
    0x0909 => TermOsc52,
    0x090A => TermMouse,
    0x890B => TermQuery,
    0x090C => TermQueryReply,
    0x0920 => TermFrame,
    0x0921 => TermEvents,
    0x0922 => TermAck,
    0x0923 => TermVaultEnd,

    0x8A01 => AgentResolve,
    0x0A02 => AgentResolved,
    0x8A03 => AgentProbe,
    0x0A04 => AgentProbeDone,
    0x8A05 => AgentScan,
    0x0A06 => AgentScanDone,
    0x8A07 => AgentSnapshot,
    0x0A08 => AgentSnapshotDone,
    0x8A09 => AgentStat,
    0x0A0A => AgentStatDone,
    0x8A0B => AgentRead,
    0x0A0C => AgentReadDone,
    0x8A0D => AgentCustomize,
    0x0A0E => AgentCustomizeDone,
    0x0A10 => AgentStarted,
    0x0A11 => AgentRefused,
    0x0A12 => AgentStdin,
    0x0A13 => AgentStdinClose,
    0x0A14 => AgentStdout,
    0x0A15 => AgentStderr,
    0x0A16 => AgentExit,
    0x0A17 => AgentKill,
    0x0A18 => AgentGateUsed,
    0x0A19 => AgentStdinAck,
    0x8A1A => AgentRoutine,
    0x0A1B => AgentRoutineDone,
    0x8A1C => AgentHistory,
    0x0A1D => AgentHistoryDone,
    0x8A1E => AgentPaths,
    0x0A1F => AgentPathsDone,

    0x8F01 => LspStoreQuery,
    0x0F02 => LspStoreState,
    0x8F03 => LspStorePut,
    0x0F04 => LspStoreData,
    0x0F05 => LspStoreCommit,
    0x0F06 => LspStoreCancel,
    0x8F07 => LspStoreRemove,
    0x0F08 => LspStoreDone,

    0x0E01 => VaultRelayData,
    0x0E02 => VaultRelayEof,

    0x0C01 => Roster,
    0x0C02 => FocusRequested,
    0x0C03 => SessionEnded,
    0x0C04 => Notice,
    0x0C05 => FocusRequest,
    0x0C06 => Leave,

    0x8D01 => DocOpen,
    0x0D02 => DocReady,
    0x0D03 => DocOps,
    0x0D04 => DocAck,
    0x8D05 => DocSave,
    0x0D06 => DocResync,
    0x0D07 => DocClose,
    0x0D08 => DocResume,
    0x0D09 => PresenceMine,
    0x0D20 => DocOpened,
    0x0D21 => DocOpenFailed,
    0x0D22 => DocSnap,
    0x0D23 => DocSnapEnd,
    0x0D24 => DocReplicaRefused,
    0x0D25 => DocRelay,
    0x0D26 => DocFloor,
    0x0D27 => DocState,
    0x0D28 => DocCheck,
    0x0D29 => DocSaveDone,
    0x0D2A => DocReset,
    0x0D2B => DocMoved,
    0x0D2C => DocClosed,
    0x0D2D => PresenceOf,
}

impl Msg {
    /// Request id of a request message (also of `Unknown` / `Invalid` requests).
    pub fn request_id(&self) -> Option<u64> {
        match self {
            Msg::Unknown { id, .. } | Msg::Invalid { id, .. } => *id,
            m if m.type_id() & REQUEST_BIT != 0 => peek_request_id(m.type_id(), &m.encode()[2..]),
            _ => None,
        }
    }
}
