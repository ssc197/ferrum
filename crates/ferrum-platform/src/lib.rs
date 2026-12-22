//! Ferrum's platform layer.
//!
//! Two kinds of modules:
//!
//! * **Pure policy** (every platform, unit-tested on Linux): [`winpath`] (Windows path
//!   parsing, comparison, device names, streams), [`program`] (Windows program resolution
//!   policy), [`shell`] (Windows terminal shell selection), [`quote`] (Windows command-line
//!   quoting, batch-file argument safety), [`open::validate_url`].
//! * **Thin OS shims** with one implementation per platform: [`paths`] (canonical paths and
//!   path comparison), [`fsid`] (file identity, link count, "is this a regular disk file"),
//!   [`fsx`] (guarded open, atomic replace), [`process`] (console-less spawning, process-tree
//!   containment with Job Objects), [`open`] (open a URL / folder in the OS), `console`
//!   (Windows: attach to the parent console), [`dialog`] (system file / folder dialogs on
//!   their own thread: Windows common item dialog, XDG portal / zenity / kdialog, the
//!   Windows picker under WSL; pure path / output logic tested everywhere), [`net`] (interface
//!   addresses: `getifaddrs` / `GetAdaptersAddresses`; their classification is pure), `keystore`
//!   (feature `keystore`: the one OS credential-store item of Vault), [`loopback_peer`] (the
//!   owner of a loopback connection's peer: `/proc/net/tcp` on Linux), [`sockets`] (an accepted
//!   socket's inherit flag cleared on Windows). On Unix they keep the exact behaviour the
//!   crates had before this layer existed.

pub mod cli;
pub mod display;
pub mod dialog;
pub mod fsid;
pub mod fsx;
#[cfg(feature = "keystore")]
pub mod keystore;
#[cfg(all(windows, feature = "hello"))]
pub mod hello;
#[cfg(any(test, all(windows, feature = "hello")))]
mod hello_front;
pub mod logfilter;
#[cfg(unix)]
pub mod login_path;
pub mod loopback_peer;
pub mod net;
pub mod open;
pub mod paths;
pub mod peer_process;
pub mod private;
pub mod process;
pub mod program;
pub mod quote;
pub mod shell;
pub mod signals;
pub mod sockets;
pub mod timezone;
pub mod treewatch;
pub mod walltimer;
pub mod vfs;
pub mod winpath;

#[cfg(windows)]
pub mod console;

#[cfg(windows)]
pub(crate) fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(std::iter::once(0)).collect()
}
