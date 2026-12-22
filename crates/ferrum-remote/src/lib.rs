//! Ferrum remote client: talks to a `ferrum-server` running inside a WSL distro, on an SSH
//! host or in a container (each reached through a [`launcher::Launcher`]) or, for
//! tests, any Linux child process, and exposes proxies shaped like the local services, so
//! the app can switch a workspace between "local" and "remote" hosts mechanically.
//!
//! | Local service                 | Proxy                                   |
//! |-------------------------------|-----------------------------------------|
//! | `DocStore` loader / saver     | [`RemoteDocs`]                          |
//! | `FileTree`                    | [`RemoteFileTree`]                      |
//! | `Watcher`                     | [`RemoteWatcher`]                       |
//! | `FileFinder`                  | [`RemoteFinder`]                        |
//! | `Search` / `replace_in_files` | [`RemoteSearch`] / [`RemoteReplace`]    |
//! | `GitService`                  | [`RemoteGit`]                           |
//! | `LspManager`                  | [`RemoteLsp`]                           |
//! | `Terminal`                    | [`RemoteTerminal`]                      |
//!
//! Every proxy takes a [`Waker`] and is drained with `poll()` (or, for the finder, its
//! accessors) like its local counterpart. Paths are [`RemotePath`]s, never `PathBuf`s.
//! Nothing blocks the caller: requests are queued, answered by events, and every request
//! has a deadline ([`Connection::set_request_timeout`], default 30 s) after which it fails
//! with `code::TIMEOUT` and the server is told to cancel.
//!
//! If the server dies, [`Connection::poll`] reports one [`ConnEvent::Disconnected`]; each
//! proxy fails its pending work and reports `dead()`. Nothing reconnects silently:
//! [`Connection::reconnect`] starts a new server, and the app recreates its proxies.

pub mod agent;
pub mod bootstrap;
pub mod collab;
pub mod conn;
pub mod docs;
pub mod finder;
pub mod git;
pub mod launcher;
pub mod lsp;
pub mod lspstore;
pub mod sha256;
pub mod sshconfig;
pub mod term;
pub mod tree;
pub mod vault_relay;
pub mod watch;

pub use collab::{CollabChannel, RelayChannel};
pub use agent::{ChildControl, ChildReader, ChildWriter, RemoteAgentHost, RemoteChild, RemoteProgram, SpawnRefused};
pub use conn::{ConnEvent, ConnState, Connection, ServerInfo, SpawnSpec, wsl_args};
pub use docs::{DiskStamp, DocEvent, RemoteDocs, RemoteResourceOp, ResourceApplied, SaveFailure, SaveGate};
pub use ferrum_remote_proto::{RemotePath, msg::code, path, version, wire};
/// The wire message types (control requests such as `EnvQuery`, `PathQuery`, `MkTemp`).
pub use ferrum_remote_proto::msg as msg_types;
pub use ferrum_remote_proto::msg::Msg;
pub use finder::{RemoteFileMatches, RemoteFinder, RemoteLineMatch, RemoteMatch, RemoteReplace, RemoteReplaceOutcome, RemoteSearch, RemoteSearchEvent, RemoteSearchHandle};
pub use git::{RemoteGit, RemoteGitEvent, RemoteGitStatus, RemoteRepoInfo, RemoteRepoState};
pub use lsp::{RemoteLsp, RemoteManagerEvent, RemoteServerKey, RemoteSupervisionEvent};
pub use lspstore::{HostFile, HostRow, RemoteLspStore, StoreEvent, StoreFailure};
pub use term::{RemoteTermAgent, RemoteTermEvent, RemoteTerminal, RemoteTerminalConfig};
pub use tree::{RemoteEntry, RemoteFileTree, RemoteOpOutcome};
pub use vault_relay::{RemoteTermVault, TermStream, VaultRelayCloser, VaultRelayState, VaultRelayStream, VaultRelayWatch, VaultTermCloser};
pub use watch::{RemoteFsEvent, RemoteWatcher};

/// Called from background threads after they enqueue something.
pub type Waker = std::sync::Arc<dyn Fn() + Send + Sync>;

/// Server-side identity of a path from a `PathInfo` reply (`ConnEvent::Reply { msg:
/// Msg::PathInfo(..) }` to a `PathQuery`): `(dev, ino, birth time in ns since the Unix
/// epoch)`. `None` when the server did not report one (path missing, or a server without
/// the `path-identity` capability). The birth time is `None` where the file system has
/// none; it is negative-free: times before 1970 are clamped to 0. Mount facts are in the
/// record itself (`mount_point`, `contains_mount`).
pub fn path_identity(info: &msg_types::PathInfo) -> Option<(u64, u64, Option<u128>)> {
    if !info.ident {
        return None;
    }
    let btime = info.btime.map(|(s, ns)| {
        if s < 0 { 0 } else { s as u128 * 1_000_000_000 + ns.min(999_999_999) as u128 }
    });
    Some((info.dev, info.ino, btime))
}
