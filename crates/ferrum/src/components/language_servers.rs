//! Language servers as components: a server of the catalogue (`ferrum_components::lsp`) whose
//! entry for this platform is in the component list can be installed from the editor, and is then
//! run from the store.
//!
//! What the user chose always comes first: the command of `ferrum.lsp.servers` and the program on
//! `PATH`. Only when that program is not found, and the command is the bare name of a catalogue
//! server, is the installed copy used ([`program`]): a file whose size and SHA-256 equal the
//! list's entry, that its owner may run and that nobody else may write.
//!
//! A missing server with an entry is offered where it is noticed ([`missing`], called when a local
//! server was not found): "<Language> language support (<server>) is not installed (<n.n> MB)."
//! [Install] [Not Now] [Don't Ask Again], once per server per session, never again after "Don't
//! Ask Again" (`dont_show` key `components.lsp.<server>`). Nothing is fetched, checked or started
//! before a document of the language is open and the user clicks. When the file arrives, however
//! it was installed, the documents that waited get their server ([`arrived`]).
//!
//! "Language Servers..." ([`manage`]) lists the catalogue with each server's state on this
//! computer, installs the one that is picked and offers to remove Ferrum's installed copy.

use super::After;
use crate::notify::{Level, ToastAction};
use crate::workbench::Workbench;
use ferrum_components::lsp::{self, Server};
use ferrum_components::manifest::Entry;
use ferrum_components::store::{VerifyError, open_verified};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// The `dont_show` key of "Don't Ask Again" for a server, which is also its prompt's key.
pub fn key(server: &str) -> String {
    format!("components.lsp.{server}")
}

/// False for a language server's id of another platform (or on a platform no server is built
/// for); true for this platform's and for every id that is not a language server's.
pub fn for_this_platform(id: &str) -> bool {
    match lsp::parse_id(id) {
        Some((_, platform)) => lsp::this_platform() == Some(platform),
        None => !id.starts_with("lsp-"),
    }
}

/// The catalogue's server that `command` starts and its entry for this platform in the component
/// list. `None`: the command is not the bare name of a catalogue server, or this build has no
/// download of it for this platform.
pub fn component(command: &str) -> Option<(&'static Server, &'static Entry)> {
    let server = lsp::server(command)?;
    let entry = super::entry(&lsp::id_here(server.name)?)?;
    Some((server, entry))
}

/// "Install rust-analyzer (35.2 MB)": what a menu offers for a missing server that can be
/// installed, with the server's name. `None` when it cannot be (no entry, no store, or its
/// download is running).
pub fn install_label(wb: &Workbench, command: &str) -> Option<(&'static str, String)> {
    let (server, entry) = component(command)?;
    if super::store().is_none() || super::is_downloading(wb, &entry.id) {
        return None;
    }
    Some((server.name, format!("Install {} ({})", server.title, super::megabytes(entry.size))))
}

/// Download the server and start it for the documents that wait for it.
pub fn install(wb: &mut Workbench, server: &str) {
    if let Some((_, entry)) = component(server) {
        super::download(wb, &entry.id, After::StartLanguageServer);
    }
}

// ---------------------------------------------------------------- the installed program

/// What a verified file looked like: while it still looks so, it is not hashed again.
#[derive(Clone, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    /// Unix: device, inode and mode (a replaced file, or one whose permissions changed, is another).
    identity: (u64, u64, u32),
}

fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::symlink_metadata(path).ok()?;
    if !m.is_file() {
        return None;
    }
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        (m.dev(), m.ino(), m.mode())
    };
    #[cfg(not(unix))]
    let identity = (0, 0, 0);
    Some(Stamp { len: m.len(), modified: m.modified().ok(), identity })
}

/// The files that passed the size and SHA-256 check in this run, as they looked then.
static VERIFIED: Mutex<Vec<(PathBuf, [u8; 32], Stamp)>> = Mutex::new(Vec::new());

/// Does the file at `path` equal `e` (size and SHA-256)? Hashed the first time, and again whenever
/// the file's size, time, identity or permissions differ from what was hashed.
fn verified(path: &Path, e: &Entry) -> Result<(), VerifyError> {
    let Some(now) = stamp(path) else {
        return match std::fs::symlink_metadata(path) {
            Ok(_) => Err(VerifyError::NotAFile),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(VerifyError::Missing),
            Err(err) => Err(VerifyError::Io(err.to_string())),
        };
    };
    let mut seen = VERIFIED.lock().unwrap_or_else(|p| p.into_inner());
    if seen.iter().any(|(p, h, s)| p == path && *h == e.sha256 && *s == now) {
        return Ok(());
    }
    seen.retain(|(p, _, _)| p != path);
    open_verified(path, e)?;
    // Unchanged while it was read: what was hashed is what the stamp describes.
    if stamp(path).as_ref() == Some(&now) {
        seen.push((path.to_path_buf(), e.sha256, now));
    }
    Ok(())
}

/// May the file be started: on Unix its owner may run it and neither its group nor others may
/// write it (the store commits a server so; a copy that anyone else could replace between the
/// check and the start is not run).
fn runnable(path: &Path) -> Result<(), &'static str> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Ok(m) = std::fs::metadata(path) else { return Err("it cannot be read") };
        let mode = m.permissions().mode();
        if mode & 0o022 != 0 {
            return Err("it is writable by other users");
        }
        if mode & 0o100 == 0 {
            return Err("it is not executable");
        }
    }
    let _ = path;
    Ok(())
}

/// The installed program of the catalogue server `command` names: the first copy (install
/// directory, then store) that verifies and may be started. Every refusal other than a missing
/// file is logged.
pub fn program(command: &str) -> Option<PathBuf> {
    let (_, e) = component(command)?;
    for (place, path) in super::located(&e.id) {
        let refusal = match verified(&path, e) {
            Ok(()) => match runnable(&path) {
                Ok(()) => return Some(path),
                Err(why) => why.to_string(),
            },
            Err(VerifyError::Missing) => continue,
            Err(err) => err.message(),
        };
        log::warn!("language server {} in the {place} ({}) is not used: {refusal}", e.id, path.display());
    }
    None
}

// ---------------------------------------------------------------- the prompt

/// What this window asked (session only).
#[derive(Default)]
pub struct Prompts {
    /// Servers already asked about this session.
    asked: Vec<&'static str>,
    /// How many install prompts were shown per server (`/components/serverPrompts`).
    shown: Vec<(&'static str, u32)>,
}

fn dont_show(wb: &Workbench, server: &str) -> bool {
    wb.store.state.dont_show.contains(&key(server))
}

/// A local server's program (`command`) was not found, in a folder that may start it. When the
/// server can be installed from here, offer it (once per server per session, unless the user said
/// "Don't Ask Again") and return true: the offer stands in for the plain notification. False: there
/// is nothing to install (no entry for this platform, or no store), and the caller says what it
/// always said.
pub fn missing(wb: &mut Workbench, language: &str, command: &str) -> bool {
    let Some((server, entry)) = component(command) else { return false };
    if super::store().is_none() {
        return false;
    }
    if wb.components.server_prompts.asked.contains(&server.name) {
        return true;
    }
    wb.components.server_prompts.asked.push(server.name);
    if dont_show(wb, server.name) || super::is_downloading(wb, &entry.id) {
        return true;
    }
    let text = format!("{language} language support ({}) is not installed ({}).", server.title, super::megabytes(entry.size));
    let args = json!({ "server": server.name });
    let actions = vec![
        ToastAction::new("Install", "ferrum.components.install", json!({ "id": entry.id, "then": "startLanguageServer" })),
        ToastAction::new("Not Now", "ferrum.components.serverNotNow", args.clone()),
        ToastAction::new("Don't Ask Again", "ferrum.components.serverDontAsk", args),
    ];
    wb.toasts.push_keyed(&key(server.name), Level::Info, &text, actions, true);
    let shown = &mut wb.components.server_prompts.shown;
    match shown.iter_mut().find(|(s, _)| *s == server.name) {
        Some((_, n)) => *n += 1,
        None => shown.push((server.name, 1)),
    }
    true
}

fn server_arg(a: &Value) -> Option<&'static Server> {
    a.get("server").and_then(Value::as_str).and_then(lsp::server)
}

/// The prompt's "Not Now": nothing more this session (the server is already marked asked).
pub fn not_now(wb: &mut Workbench, a: &Value) {
    if let Some(s) = server_arg(a) {
        wb.toasts.dismiss_key(&key(s.name));
    }
}

/// The prompt's "Don't Ask Again", remembered in the state store.
pub fn dont_ask(wb: &mut Workbench, a: &Value) {
    let Some(s) = server_arg(a) else { return };
    wb.toasts.dismiss_key(&key(s.name));
    if !dont_show(wb, s.name) {
        wb.store.state.dont_show.push(key(s.name));
        wb.store.save_in_background();
    }
}

/// The server's file is in the store now (the prompt's Install, the status menu, the Extensions
/// row, Install from File): its prompt goes and the servers that were not found are started, so
/// the open documents get theirs without a restart of the window.
pub fn arrived(wb: &mut Workbench, id: &str) {
    let Some((server, platform)) = lsp::parse_id(id) else { return };
    if lsp::this_platform() != Some(platform) {
        return;
    }
    wb.toasts.dismiss_key(&key(server.name));
    crate::lsp::supervision::start_installed(wb, server.name);
}

// ---------------------------------------------------------------- the list

/// What "Language Servers..." says of one server of the catalogue, from the files' names and
/// sizes only (nothing is read or hashed for the list; a copy is checked when it is started).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Listed {
    /// The user's own program of that name on `PATH`: the one that runs.
    on_path: Option<PathBuf>,
    /// The component of this platform (`None`: this build has no download of the server here).
    entry: Option<&'static Entry>,
    /// A file of the entry's size is in the install directory or the store.
    installed: bool,
    downloading: Option<u8>,
}

fn listed(wb: &Workbench, server: &Server) -> Listed {
    let cwd = std::env::current_dir().unwrap_or_default();
    let on_path = ferrum_lsp::resolve_program(server.name, std::env::var_os("PATH").as_deref(), &cwd).ok();
    let entry = component(server.name).map(|(_, e)| e);
    let installed = entry.is_some_and(|e| super::located(&e.id).iter().any(|(_, p)| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() == e.size)));
    let downloading = entry.and_then(|e| super::download_percent(wb, &e.id));
    Listed { on_path, entry, installed, downloading }
}

pub const INSTALLED: &str = "Installed (Ferrum's copy)";
pub const NOT_AVAILABLE: &str = "Not available as a download";

impl Listed {
    /// The row's state: "On PATH (/usr/bin/ty)", "Installed (Ferrum's copy)", "Not installed
    /// (12.3 MB)", "Downloading 40%", "Not available as a download". A program on `PATH` is named
    /// first, together with what there is of Ferrum's copy.
    fn text(&self) -> String {
        let copy = match (self.downloading, self.entry) {
            (Some(p), _) => Some(format!("Downloading {p}%")),
            (None, Some(_)) if self.installed => Some(INSTALLED.to_string()),
            (None, Some(e)) if self.on_path.is_none() => Some(format!("Not installed ({})", super::megabytes(e.size))),
            (None, None) if self.on_path.is_none() => Some(NOT_AVAILABLE.to_string()),
            _ => None,
        };
        let path = self.on_path.as_ref().map(|p| format!("On PATH ({})", crate::pathfmt::escape(&p.display().to_string())));
        path.into_iter().chain(copy).collect::<Vec<_>>().join(", ")
    }
}

/// "Language Servers...": every server of the catalogue with its state on this computer.
/// Choosing one that is not installed installs it (and starts it for the documents that wait,
/// where the folder may run it); choosing Ferrum's installed copy offers to remove it. A server
/// on `PATH` is the user's: it is shown and left alone.
pub fn manage(wb: &mut Workbench) {
    use crate::quick_input::QuickItem;
    let items: Vec<QuickItem> = lsp::SERVERS
        .iter()
        .map(|s| QuickItem { label: s.long_title.to_string(), description: listed(wb, s).text(), id: s.name.to_string(), ..Default::default() })
        .collect();
    crate::quick_input::open_pick(wb, "Language servers on this computer", items, |wb, cx, it| {
        let Some(server) = lsp::server(&it.id) else { return };
        let l = listed(wb, server);
        let Some(entry) = l.entry else { return };
        if l.downloading.is_some() {
            return;
        }
        if l.installed {
            let items = vec![
                QuickItem { label: format!("Remove {}", server.title), description: "Ferrum's copy".into(), id: entry.id.clone(), ..Default::default() },
                QuickItem { label: "Keep".into(), ..Default::default() },
            ];
            crate::quick_input::open_pick(wb, &format!("{} is installed", server.long_title), items, |wb, cx, it| {
                if !it.id.is_empty() {
                    super::uninstall(wb, &it.id);
                    cx.request_redraw();
                }
            });
        } else if l.on_path.is_none() {
            install(wb, server.name);
            cx.request_redraw();
        }
    });
}

/// `/components/serverPrompts`: install prompts shown per server this session.
pub fn dump(wb: &Workbench) -> Value {
    let p = &wb.components.server_prompts;
    Value::Object(lsp::SERVERS.iter().map(|s| (s.name.to_string(), json!(p.shown.iter().find(|(x, _)| *x == s.name).map_or(0, |(_, n)| *n)))).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_platforms_server_is_for_this_platform() {
        assert!(for_this_platform("symbols-font") && for_this_platform("grammars-web") && for_this_platform("server-x86_64"));
        // An id that looks like a server's and is none is never offered.
        assert!(!for_this_platform("lsp-nope-linux-x86_64"));
        let here = lsp::this_platform();
        for p in ["linux-x86_64", "linux-aarch64", "windows-x86_64", "macos-aarch64"] {
            assert_eq!(for_this_platform(&format!("lsp-taplo-{p}")), here == Some(p), "{p}");
        }
    }

    #[test]
    fn the_list_names_each_state() {
        static ENTRY: std::sync::OnceLock<Entry> = std::sync::OnceLock::new();
        let e = ENTRY.get_or_init(|| Entry { id: "lsp-ty-linux-x86_64".into(), file: "ty".into(), size: 12_340_000, sha256: [0; 32] });
        let row = |on_path: Option<&str>, entry: bool, installed: bool, downloading: Option<u8>| Listed { on_path: on_path.map(PathBuf::from), entry: entry.then_some(e), installed, downloading }.text();
        assert_eq!(row(None, true, false, None), "Not installed (12.3 MB)");
        assert_eq!(row(None, true, true, None), "Installed (Ferrum's copy)");
        assert_eq!(row(None, true, false, Some(40)), "Downloading 40%");
        assert_eq!(row(None, false, false, None), "Not available as a download");
        assert_eq!(row(Some("/usr/bin/ty"), false, false, None), "On PATH (/usr/bin/ty)");
        assert_eq!(row(Some("/usr/bin/ty"), true, false, None), "On PATH (/usr/bin/ty)");
        assert_eq!(row(Some("/usr/bin/ty"), true, true, None), "On PATH (/usr/bin/ty), Installed (Ferrum's copy)");
        assert_eq!(row(Some("/usr/bin/ty"), true, false, Some(7)), "On PATH (/usr/bin/ty), Downloading 7%");
    }

    #[test]
    fn the_prompt_key_names_the_server() {
        assert_eq!(key("rust-analyzer"), "components.lsp.rust-analyzer");
    }

    /// A copy is run only when it equals the entry, its owner may run it and nobody else may
    /// write it; a change after the check is seen at the next one.
    #[cfg(unix)]
    #[test]
    fn a_copy_is_verified_and_must_be_a_private_program() {
        use ferrum_components::hash::Sha256;
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("srv");
        let data = b"#!/bin/sh\nexit 0\n";
        let mut h = Sha256::new();
        h.update(data);
        let e = Entry { id: "lsp-taplo-linux-x86_64".into(), file: "srv".into(), size: data.len() as u64, sha256: h.finish() };
        let chmod = |m: u32| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(m)).unwrap();
        assert_eq!(verified(&path, &e), Err(VerifyError::Missing));
        std::fs::write(&path, data).unwrap();
        chmod(0o500);
        assert_eq!(verified(&path, &e), Ok(()));
        assert_eq!(verified(&path, &e), Ok(()), "the second look reads no byte and agrees");
        assert_eq!(runnable(&path), Ok(()));
        chmod(0o400);
        assert!(runnable(&path).is_err(), "not executable");
        chmod(0o570);
        assert!(runnable(&path).is_err(), "writable by the group");
        chmod(0o502);
        assert!(runnable(&path).is_err(), "writable by others");
        // Same size, other bytes: refused although an earlier look passed.
        chmod(0o700);
        std::fs::write(&path, b"#!/bin/sh\nexit 1\n").unwrap();
        chmod(0o500);
        assert_eq!(verified(&path, &e), Err(VerifyError::Mismatch));
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(verified(&path, &e), Err(VerifyError::NotAFile));
    }
}
