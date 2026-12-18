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
//! computer (an installed copy with its size on disk), installs the one that is picked and
//! offers to remove Ferrum's installed copy.
//!
//! An installed server is kept under its own version, not Ferrum's: an update of Ferrum whose
//! list names the same file runs it as before, with no download. A list that names another
//! file for the server (a newer version of it) finds none installed and offers the install as
//! above; when that file has arrived and passed its check, the older copies are deleted.
//!
//! Removing Ferrum's copy ([`stop_for_removal`], [`removal_ended`]) first stops the servers that
//! run from it and waits for them to end, since a running program's file cannot be deleted on
//! every system. A server the user has on `PATH` or names in `ferrum.lsp.servers` is never
//! stopped or touched by it. A removed server is not offered again by the prompt in this
//! session; the status menu and the list still offer the install.
//!
//! **A server of several files** (clangd with its headers, the native TypeScript server with its
//! library files) is one archive in the component list. The download is checked like every
//! file, then unpacked into the store (`ferrum_unpack`, with its bounds) and the archive is
//! not kept. What runs is the program inside the unpacked tree, and only while the whole tree
//! is the one the list names: the digest of its files (every path, size and SHA-256, and
//! nothing else in it) is part of the list. The tree is read and hashed whole the first time
//! it is asked for in a run, and again whenever the metadata of any entry differs from what it
//! was then ([`verified_tree`]); between two checks, a change that leaves every entry's size,
//! times, identity and mode as they were is not seen, as for a server of one file.
//!
//! **A WSL, SSH or container window.** Its language servers run on the host, so everything
//! above is about the host there: the entry is the one for the host's platform (told by the
//! host's Ferrum server when it connects), the prompt names the place, and Install downloads
//! the file to this computer's store (unless it is there already), checks it, sends it over
//! the open connection ([`ferrum_remote::RemoteLspStore`]) and starts the servers that waited
//! once the host has checked it too. The host needs no internet access. The list shows the
//! host's `PATH` and store, installs to the host and removes from it. A host whose Ferrum
//! server cannot keep language servers, or whose platform has no entry, is offered nothing:
//! the plain notification stays. A stored server the host cannot execute is said once
//! ([`cannot_run`]) and not offered again in this session.

use super::After;
use ferrum_remote::{HostFile, HostRow, RemoteLspStore, StoreEvent, StoreFailure};
use crate::notify::{Level, ToastAction};
use crate::workbench::Workbench;
use ferrum_components::lsp::{self, Server};
use ferrum_components::manifest::Entry;
use ferrum_components::store::{VerifyError, open_verified, verify_tree};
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

/// The platform of the connected host as the component ids name it, when its Ferrum server
/// keeps language servers sent to it. `None`: a local window, no connection, a server without
/// that ability, or a platform no language server is built for.
pub fn host_platform(wb: &Workbench) -> Option<&'static str> {
    let conn = wb.host.conn()?;
    if !conn.server_has(ferrum_remote::version::CAP_LSP_INSTALL) {
        return None;
    }
    let info = wb.host.remote()?.info.as_ref()?;
    lsp::platform_of(&info.os, &info.arch)
}

/// Is `id` a language server for the host this window is connected to?
pub fn for_host(wb: &Workbench, id: &str) -> bool {
    lsp::parse_id(id).is_some_and(|(_, platform)| host_platform(wb) == Some(platform))
}

/// [`component`] for where this window's servers run: this computer, or the connected host.
pub fn component_in(wb: &Workbench, command: &str) -> Option<(&'static Server, &'static Entry)> {
    if !wb.host.is_remote() {
        return component(command);
    }
    let server = lsp::server(command)?;
    let entry = super::entry(&lsp::id_for(server.name, host_platform(wb)?)?)?;
    // A server of several files is unpacked by the host: only one that says it does that.
    if entry.tree.is_some() && !wb.host.conn().is_some_and(|c| c.server_has(ferrum_remote::version::CAP_LSP_TREES)) {
        return None;
    }
    Some((server, entry))
}

/// The files the host may start from its store, by command: the entry of every catalogue server
/// for the host's platform. They travel with the server configurations; the host starts a stored
/// copy only while it equals the file named here.
pub fn host_files(wb: &Workbench) -> Vec<(String, HostFile)> {
    lsp::SERVERS.iter().filter_map(|s| component_in(wb, s.name)).map(|(s, e)| (s.name.to_string(), host_file(e))).collect()
}

fn host_file(e: &Entry) -> HostFile {
    HostFile { id: e.id.clone(), file: e.file.clone(), size: e.size, sha256: e.sha256, tree: e.tree }
}

/// "Install rust-analyzer (35.2 MB)": what a menu offers for a missing server that can be
/// installed, with the server's name. `None` when it cannot be (no entry, no store, its
/// download or its transfer to the host is running, or the host cannot run it).
pub fn install_label(wb: &Workbench, command: &str) -> Option<(&'static str, String)> {
    let (server, entry) = component_in(wb, command)?;
    if super::store().is_none() || on_its_way(wb, &entry.id) || wb.components.host.unrunnable.contains(&server.name) {
        return None;
    }
    Some((server.name, format!("Install {} ({})", server.title, super::megabytes(entry.size))))
}

/// Download the server and start it for the documents that wait for it. In a window on a host:
/// download it here unless this computer has it, send it to the host and start it there.
pub fn install(wb: &mut Workbench, server: &str) {
    let Some((_, entry)) = component_in(wb, server) else { return };
    if !wb.host.is_remote() {
        return super::download(wb, &entry.id, After::StartLanguageServer);
    }
    if on_its_way(wb, &entry.id) {
        return;
    }
    if wb.components.host.sending.is_some() {
        return wb.notify(Level::Info, "Another language server is being sent. Try again when that is done.");
    }
    // A copy of the right size on this computer (installed for another distribution or host
    // earlier, or from a file) is not fetched again: it is checked when it is sent.
    let here = sendable(entry).iter().any(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() == entry.size));
    if here { send(wb, entry) } else { download_for_host(wb, entry) }
}

/// Fetch `entry` to send it to the host the window is connected to NOW: the host is noted with
/// the download, and a file that arrives when the window is on another host (or on a later
/// connection) stays on this computer.
fn download_for_host(wb: &mut Workbench, entry: &'static Entry) {
    let Some(host) = host_id(wb) else { return };
    wb.components.host.wanted.retain(|(id, _)| *id != entry.id);
    wb.components.host.wanted.push((entry.id.clone(), host));
    super::download(wb, &entry.id, After::SendToHost);
}

/// Where the file that is sent to a host may lie on this computer: the component's file, or
/// for a server of several files its archive (kept in the store only to be sent).
fn sendable(entry: &Entry) -> Vec<PathBuf> {
    match entry.tree {
        Some(_) => super::store().map(|s| s.path_of(entry, super::VERSION)).into_iter().collect(),
        None => super::located(&entry.id).into_iter().map(|(_, p)| p).collect(),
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

/// The trees that passed their check in this run, as they looked then.
static VERIFIED_TREES: Mutex<Vec<(PathBuf, [u8; 32], ferrum_unpack::TreeStamp)>> = Mutex::new(Vec::new());

/// Is the tree at `dir` the unpacked tree of `e`? Read and hashed whole the first time, and again
/// whenever any entry of it (a file, a directory, the listing) differs in size, times, identity
/// or mode from what was hashed; a tree that holds a link, or anything that is no file, is
/// never one.
fn verified_tree(dir: &Path, e: &Entry) -> Result<(), VerifyError> {
    let Some(digest) = e.tree else { return Err(VerifyError::NotAFile) };
    let limits = &ferrum_unpack::LIMITS;
    let mut seen = VERIFIED_TREES.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(now) = ferrum_unpack::stamp(dir, limits)
        && seen.iter().any(|(p, d, s)| p == dir && *d == digest && *s == now)
    {
        return Ok(());
    }
    seen.retain(|(p, _, _)| p != dir);
    let read = verify_tree(dir, e)?;
    // Unchanged while it was read: what was hashed is what the stamp describes.
    if ferrum_unpack::stamp(dir, limits).as_ref() == Some(&read) {
        seen.push((dir.to_path_buf(), digest, read));
    }
    Ok(())
}

/// The program of the several-file server `e` in the store: the one inside its unpacked tree,
/// when the whole tree verifies.
fn tree_program(e: &Entry) -> Option<PathBuf> {
    let dir = super::store()?.tree_of(e, super::VERSION);
    let program = e.tree_program()?.split('/').fold(dir.clone(), |p, name| p.join(name));
    let refusal = match verified_tree(&dir, e) {
        Ok(()) => match runnable(&program) {
            Ok(()) => return Some(program),
            Err(why) => why.to_string(),
        },
        Err(VerifyError::Missing) => return None,
        Err(err) => err.message(),
    };
    log::warn!("language server {} in the store ({}) is not used: {refusal}", e.id, dir.display());
    None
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
    if e.tree.is_some() {
        return tree_program(e);
    }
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
    /// Servers already asked about this session, and the ones the user removed in it: neither
    /// is offered by the prompt again.
    asked: Vec<&'static str>,
    /// The servers stopped for the removal of a component (its id), until it has ended.
    stopped: Vec<(String, Vec<crate::lsp::backend::ServerKey>)>,
    /// How many install prompts were shown per server (`/components/serverPrompts`).
    shown: Vec<(&'static str, u32)>,
}

fn dont_show(wb: &Workbench, server: &str) -> bool {
    wb.store.state.dont_show.contains(&key(server))
}

/// A server's program (`command`) was not found, in a folder that may start it. When the
/// server can be installed from here, offer it (once per server per session, unless the user said
/// "Don't Ask Again") and return true: the offer stands in for the plain notification. False: there
/// is nothing to install (no entry for this platform or for the host's, no store, or a host that
/// cannot run the server), and the caller says what it always said.
pub fn missing(wb: &mut Workbench, language: &str, command: &str) -> bool {
    let Some((server, entry)) = component_in(wb, command) else { return false };
    if super::store().is_none() || wb.components.host.unrunnable.contains(&server.name) {
        return false;
    }
    if wb.components.server_prompts.asked.contains(&server.name) {
        return true;
    }
    wb.components.server_prompts.asked.push(server.name);
    if dont_show(wb, server.name) || on_its_way(wb, &entry.id) {
        return true;
    }
    let args = json!({ "server": server.name });
    // On a host the place is named, and Install sends the file there.
    let (text, install) = if wb.host.is_remote() {
        let text = format!("{language} language support ({}) is not installed in {} ({}).", server.title, wb.host.label(), super::megabytes(entry.size));
        (text, ToastAction::new("Install", "ferrum.components.serverInstall", args.clone()))
    } else {
        let text = format!("{language} language support ({}) is not installed ({}).", server.title, super::megabytes(entry.size));
        (text, ToastAction::new("Install", "ferrum.components.install", json!({ "id": entry.id, "then": "startLanguageServer" })))
    };
    let actions = vec![
        install,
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

/// The user removes Ferrum's copy of `server`: the prompt does not offer it again in this
/// session (the servers that lose their program report it missing right after).
fn not_offered_again(wb: &mut Workbench, server: &'static Server) {
    wb.toasts.dismiss_key(&key(server.name));
    if !wb.components.server_prompts.asked.contains(&server.name) {
        wb.components.server_prompts.asked.push(server.name);
    }
}

/// The component `id` is about to be removed from this computer's store. If it is a language
/// server of this platform, stop every server that runs from Ferrum's stored copy and keep it
/// stopped until [`removal_ended`]; the answer has one flag per stopped server, set when its
/// process tree is gone. A server started from the user's own program (on `PATH`, or the
/// command of `ferrum.lsp.servers`) runs from another file and is left alone.
pub fn stop_for_removal(wb: &mut Workbench, id: &str) -> Vec<std::sync::Arc<std::sync::atomic::AtomicBool>> {
    let Some((server, platform)) = lsp::parse_id(id) else { return Vec::new() };
    // A window on a host runs no server of this computer, and what it asks is about the host.
    if lsp::this_platform() != Some(platform) || wb.host.is_remote() {
        return Vec::new();
    }
    not_offered_again(wb, server);
    let Some(dir) = super::store().map(|s| s.root().join(id)) else { return Vec::new() };
    let stopped = crate::lsp::supervision::stop_programs(wb, &|program| program.starts_with(&dir));
    let (keys, gone): (Vec<_>, Vec<_>) = stopped.into_iter().unzip();
    if !keys.is_empty() {
        log::info!("language server {id}: stopped {} running server(s) to remove it", keys.len());
        wb.components.server_prompts.stopped.push((id.to_string(), keys));
    }
    gone
}

/// The removal of the component `id` has ended (the file is gone, or could not be removed): the
/// servers stopped for it look for their program again.
pub fn removal_ended(wb: &mut Workbench, id: &str) {
    let stopped = &mut wb.components.server_prompts.stopped;
    let Some(i) = stopped.iter().position(|(s, _)| s == id) else { return };
    let (_, keys) = stopped.remove(i);
    crate::lsp::supervision::resume(wb, &keys);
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
    // A window on a host runs no server of this computer: a file that arrived here changes
    // nothing there until the user installs it to the host.
    if lsp::this_platform() != Some(platform) || wb.host.is_remote() {
        return;
    }
    wb.toasts.dismiss_key(&key(server.name));
    crate::lsp::supervision::start_installed(wb, server.name);
}

/// The prompt's Install (`{"server": <name>}`): here, or to the connected host.
pub fn install_command(wb: &mut Workbench, a: &Value) {
    if let Some(s) = server_arg(a) {
        install(wb, s.name);
    }
}

// ---------------------------------------------------------------- the connected host

/// Which host a click was for: the window's authority (`wsl+Ubuntu`) and the connection it was
/// made on.
type HostId = (String, u64);

fn host_id(wb: &Workbench) -> Option<HostId> {
    wb.host.conn()?;
    wb.host.remote().map(|r| (r.key_prefix(), r.generation))
}

/// What this window does with its host's store of language servers. Nothing here exists in a
/// local window, and the channel is open only while a transfer, a question or a removal waits
/// for its answer. All of it is about ONE host: it is dropped when the window leaves the host
/// ([`host_switched`]).
#[derive(Default)]
pub struct HostState {
    /// The store channel and the connection generation it was opened on.
    store: Option<(u64, RemoteLspStore)>,
    /// The host the channel was opened on, as the messages about it name it ("WSL: Ubuntu").
    place: String,
    /// The transfer under way: its request and the component.
    sending: Option<(u64, &'static Entry)>,
    /// The question whose answer opens the list.
    listing: Option<u64>,
    removing: Vec<(u64, &'static Server)>,
    /// Downloads started to send a component to a host, with the host the click was for.
    wanted: Vec<(String, HostId)>,
    /// Components fetched again because the copy on this computer did not pass its check.
    refetched: Vec<String>,
    /// Servers this host could not execute: not offered again while the window is on it.
    unrunnable: Vec<&'static str>,
}

impl HostState {
    /// The channel is gone with answers outstanding (`why`): nothing waits any more, and each
    /// transfer and removal that was under way is said once, with the host it was for.
    fn lost(&mut self, why: &str) -> Vec<String> {
        let mut said = Vec::new();
        if let Some((_, entry)) = self.sending.take() {
            said.push(format!("{} was not installed in {}: {why}.", super::title(&entry.id), self.place));
        }
        for (_, server) in self.removing.drain(..) {
            said.push(format!("{} could not be removed from {}: {why}.", server.title, self.place));
        }
        self.listing = None;
        said
    }
}

/// The window leaves its host (another host, a local folder): everything about the old host's
/// language servers ends here. A transfer under way stops and is reported with the host it was
/// for, a download that was to be sent there is no longer (its file stays on this computer),
/// the servers that host could not run and the prompts already shown are forgotten, and the
/// install prompts on screen go: nothing asked on one host is ever acted on at another.
pub fn host_switched(wb: &mut Workbench) {
    // Taken out whole: the channel closes with it, and the host deletes what it received.
    let mut old = std::mem::take(&mut wb.components.host);
    for text in old.lost("the window left that host") {
        wb.notify(Level::Warning, &text);
    }
    wb.components.server_prompts.asked.clear();
    crate::lsp::gopls::host_gone(wb);
    for s in lsp::SERVERS {
        wb.toasts.dismiss_key(&key(s.name));
    }
    super::refresh_status(wb);
}

/// Is the component already on its way to where this window's servers run: being downloaded
/// for this computer, or being downloaded for or sent to the host the window is on now? (A
/// download that was started for another host is not: here it is offered like any other.)
fn on_its_way(wb: &Workbench, id: &str) -> bool {
    if !wb.host.is_remote() {
        return super::is_downloading(wb, id);
    }
    let here = host_id(wb);
    is_sending(wb, id) || (super::is_downloading(wb, id) && here.is_some() && wb.components.host.wanted.iter().any(|(w, host)| w == id && Some(host) == here.as_ref()))
}

fn is_sending(wb: &Workbench, id: &str) -> bool {
    wb.components.host.sending.is_some_and(|(_, e)| e.id == id)
}

/// How far the transfer of `id` is, in percent.
fn send_percent(wb: &Workbench, id: &str) -> Option<u8> {
    let (request, _) = wb.components.host.sending.filter(|(_, e)| e.id == id)?;
    let (done, total) = wb.components.host.store.as_ref().and_then(|(_, s)| s.progress(request)).unwrap_or((0, 1));
    Some((done.min(total) * 100).checked_div(total).unwrap_or(0) as u8)
}

/// "Sending rust-analyzer to WSL: Ubuntu 40%" and the component, for the status item.
pub fn sending_status(wb: &Workbench) -> Option<(String, String)> {
    let (_, e) = wb.components.host.sending?;
    let (server, _) = lsp::parse_id(&e.id)?;
    Some((format!("Sending {} to {} {}%", server.title, wb.components.host.place, send_percent(wb, &e.id).unwrap_or(0)), e.id.clone()))
}

/// Cancel the transfer of `id` to the host, if one runs: what the host received is deleted there.
pub fn cancel_send(wb: &mut Workbench, id: &str) {
    if let Some((request, _)) = wb.components.host.sending.filter(|(_, e)| e.id == id)
        && let Some((_, store)) = &wb.components.host.store
    {
        store.cancel(request);
    }
}

/// The store channel of the current connection, opened when first needed. A channel of an
/// earlier connection, or one that died, is first heard out: whatever still waited on it is
/// ended and said once, so nothing can stay "Sending..." on a channel nobody reads.
fn host_store(wb: &mut Workbench) -> Option<&mut RemoteLspStore> {
    let generation = wb.host.generation();
    if wb.components.host.store.as_ref().is_some_and(|(g, s)| *g != generation || s.dead().is_some())
        && let Some((_, mut old)) = wb.components.host.store.take()
    {
        let events = old.poll();
        drop(old);
        apply(wb, events);
        for text in wb.components.host.lost("the connection was lost") {
            wb.notify(Level::Error, &text);
        }
        crate::lsp::gopls::host_gone(wb);
        super::refresh_status(wb);
    }
    if wb.components.host.store.is_none() {
        let opened = RemoteLspStore::open(wb.host.conn()?, wb.waker.clone())?;
        wb.components.host.place = wb.host.label();
        wb.components.host.store = Some((generation, opened));
    }
    wb.components.host.store.as_mut().map(|(_, s)| s)
}

/// Ask the host what it has (its language servers, its `go` and its gopls); the answer comes
/// as a [`StoreEvent::State`] with the request this returns. `None`: the host cannot be asked.
pub fn ask_host(wb: &mut Workbench) -> Option<u64> {
    let files: Vec<HostFile> = host_files(wb).into_iter().map(|(_, f)| f).collect();
    Some(host_store(wb)?.query(&files))
}

/// Send the copy of `entry` on this computer to the host. It is opened and checked (size and
/// SHA-256) on the transfer's thread, and a copy that does not pass is not sent.
fn send(wb: &mut Workbench, entry: &'static Entry) {
    let candidates = sendable(entry);
    let open = Box::new(move || {
        let mut refusal = "the file is not on this computer".to_string();
        for path in &candidates {
            match open_verified(path, entry) {
                Ok(file) => return Ok(file),
                Err(VerifyError::Missing) => {}
                Err(err) => refusal = err.message(),
            }
        }
        Err(refusal)
    });
    let Some(store) = host_store(wb) else {
        let text = format!("{} cannot be sent to {}: it is not connected, or its Ferrum server does not take language servers.", super::title(&entry.id), wb.host.label());
        return wb.notify(Level::Error, &text);
    };
    let request = store.put(host_file(entry), open);
    wb.components.host.sending = Some((request, entry));
    super::refresh_status(wb);
}

/// A download that was started to send `id` to a host is in the store. It is sent only to the
/// host the click was for, on the connection it was made on: when the window has moved on, the
/// file stays on this computer and nothing is sent or started anywhere.
pub fn downloaded_for_host(wb: &mut Workbench, id: &str) {
    let wanted = wb.components.host.wanted.iter().position(|(w, _)| w == id).map(|i| wb.components.host.wanted.remove(i).1);
    if wanted.is_none() || wanted != host_id(wb) || !for_host(wb, id) {
        log::info!("language server {id}: downloaded for a host this window is no longer connected to; it stays on this computer");
        return;
    }
    let Some(entry) = super::entry(id) else { return };
    // One transfer at a time: the file stays here, and the next Install sends it at once.
    if wb.components.host.sending.is_some() {
        let text = format!("{} was downloaded. Another language server is being sent; choose Install again when that is done.", super::title(id));
        return wb.notify(Level::Info, &text);
    }
    send(wb, entry);
}

/// Drain the host store's answers. Returns whether something visible changed.
pub fn drain_host(wb: &mut Workbench) -> bool {
    let Some((_, store)) = wb.components.host.store.as_mut() else { return false };
    let events = store.poll();
    // A transfer's percentage moves with every wake.
    let changed = wb.components.host.sending.is_some() || !events.is_empty();
    apply(wb, events);
    // Nothing waits for the host any more: the channel closes.
    let h = &wb.components.host;
    if h.sending.is_none() && h.listing.is_none() && h.removing.is_empty() && !crate::lsp::gopls::asking(wb) {
        wb.components.host.store = None;
    }
    if changed {
        super::refresh_status(wb);
    }
    changed
}

/// What the host answered, each to what waited for it.
fn apply(wb: &mut Workbench, events: Vec<StoreEvent>) {
    let label = wb.components.host.place.clone();
    for ev in events {
        let (id, answer) = match ev {
            StoreEvent::State { id, rows, go, gopls } => {
                crate::lsp::gopls::host_answered(wb, id, go, gopls);
                if wb.components.host.listing == Some(id) {
                    wb.components.host.listing = None;
                    show_host_list(wb, rows);
                }
                continue;
            }
            StoreEvent::Done { id } => (id, Ok(())),
            StoreEvent::Failed { id, why, message } => (id, Err((why, message))),
        };
        if wb.components.host.listing == Some(id) {
            wb.components.host.listing = None;
            if let Err((_, message)) = answer {
                wb.notify(Level::Error, &format!("Ferrum could not ask {label} for its language servers: {message}."));
            }
        } else if let Some(i) = wb.components.host.removing.iter().position(|(r, _)| *r == id) {
            let (_, server) = wb.components.host.removing.remove(i);
            match answer {
                Ok(()) => wb.notify(Level::Info, &format!("Removed {} from {label}.", server.title)),
                Err((_, message)) => wb.notify(Level::Error, &format!("{} could not be removed from {label}: {message}.", server.title)),
            }
        } else if let Some((_, entry)) = wb.components.host.sending.filter(|(r, _)| *r == id) {
            wb.components.host.sending = None;
            sent(wb, entry, answer);
        }
    }
}

/// The transfer of `entry` ended: the servers that waited are started on the host, or the user
/// is told why the file is not there.
fn sent(wb: &mut Workbench, entry: &'static Entry, answer: Result<(), (StoreFailure, String)>) {
    let Some((server, _)) = lsp::parse_id(&entry.id) else { return };
    let label = wb.components.host.place.clone();
    match answer {
        Ok(()) => {
            log::info!("language server {} installed in {label}", entry.id);
            // The archive of a server of several files was kept only to be sent.
            if entry.tree.is_some() {
                for archive in sendable(entry) {
                    remove_sent_archive(&archive);
                }
            }
            wb.toasts.dismiss_key(&key(server.name));
            crate::lsp::supervision::start_installed(wb, server.name);
        }
        Err((StoreFailure::Cancelled, _)) => wb.notify(Level::Info, &format!("Sending {} to {label} was cancelled.", server.title)),
        // The copy on this computer is missing or damaged: fetched again, once.
        Err((StoreFailure::Local, why)) if !wb.components.host.refetched.contains(&entry.id) => {
            log::warn!("language server {}: the copy on this computer was not sent ({why}); downloading it again", entry.id);
            wb.components.host.refetched.push(entry.id.clone());
            download_for_host(wb, entry);
        }
        Err((StoreFailure::Local, why)) => super::fail(wb, &entry.id, Level::Error, &format!("{} was not sent to {label}: {why}.", server.title)),
        Err((StoreFailure::Host, why)) => super::fail(wb, &entry.id, Level::Error, &format!("{} could not be installed in {label}: {why}. Nothing was left there.", server.title)),
    }
}

/// Delete the archive that was sent, and its directory when nothing else is in it (an unpacked
/// tree of the same server for this computer stays).
fn remove_sent_archive(archive: &Path) {
    #[cfg(windows)]
    if let Ok(m) = std::fs::metadata(archive) {
        let mut perm = m.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        let _ = std::fs::set_permissions(archive, perm);
    }
    if std::fs::symlink_metadata(archive).is_ok_and(|m| m.is_file()) {
        let _ = std::fs::remove_file(archive);
    }
    for dir in archive.ancestors().skip(1).take(2) {
        let _ = std::fs::remove_dir(dir);
    }
}

/// The host could not execute the program it started from its store (`reason`: one line of what
/// the system said). Said once per server while the window is on that host; the server is not
/// offered again there.
pub fn cannot_run(wb: &mut Workbench, command: &str, reason: &str) {
    let name = std::path::Path::new(command).file_name().and_then(|n| n.to_str()).unwrap_or(command);
    let Some(server) = lsp::server(name) else { return };
    wb.toasts.dismiss_key(&key(server.name));
    if wb.components.host.unrunnable.contains(&server.name) {
        return;
    }
    wb.components.host.unrunnable.push(server.name);
    let place = if wb.host.is_remote() { wb.host.label() } else { "this computer".to_string() };
    let reason: String = reason.lines().next().unwrap_or("").chars().filter(|c| !c.is_control()).take(240).collect();
    let text = format!("{} cannot run in {place}: this system lacks what it needs ({}). Install {} there yourself.", server.title, reason.trim(), server.name);
    wb.notify(Level::Warning, &text);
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
    /// A file of the entry's size is in the install directory or the store (on a host: a copy
    /// that passed its check): its size on disk.
    installed: Option<u64>,
    downloading: Option<u8>,
    /// The file is on its way to the host.
    sending: Option<u8>,
    /// The row is about the connected host, not this computer.
    host: bool,
}

fn listed(wb: &Workbench, server: &Server) -> Listed {
    let cwd = std::env::current_dir().unwrap_or_default();
    let on_path = ferrum_lsp::resolve_program(server.name, std::env::var_os("PATH").as_deref(), &cwd).ok();
    let entry = component(server.name).map(|(_, e)| e);
    let installed = entry.and_then(|e| match e.tree {
        // The unpacked tree: the bytes of its files, as its listing has them.
        Some(_) => super::store().and_then(|s| ferrum_unpack::listed_bytes(&s.tree_of(e, super::VERSION))),
        None => super::located(&e.id).iter().find_map(|(_, p)| std::fs::metadata(p).ok().filter(|m| m.is_file() && m.len() == e.size).map(|m| m.len())),
    });
    let downloading = entry.and_then(|e| super::download_percent(wb, &e.id));
    Listed { on_path, entry, installed, downloading, sending: None, host: false }
}

/// The same for the connected host, from what it answered (`row`).
fn listed_on_host(wb: &Workbench, server: &Server, row: Option<&HostRow>) -> Listed {
    let entry = component_in(wb, server.name).map(|(_, e)| e);
    Listed {
        on_path: row.and_then(|r| r.on_path.as_ref()).map(PathBuf::from),
        entry,
        // The host says "installed" only of a copy that equals the entry, with the bytes it
        // takes there (a host that does not say them: the file's size).
        installed: entry.filter(|_| row.is_some_and(|r| r.installed)).map(|e| row.map(|r| r.bytes).filter(|b| *b > 0).unwrap_or(e.size)),
        downloading: entry.and_then(|e| super::download_percent(wb, &e.id)),
        sending: entry.and_then(|e| send_percent(wb, &e.id)),
        host: true,
    }
}

/// "Installed (Ferrum's copy, 12.3 MB)": the copy with its size on disk.
pub fn installed_text(bytes: u64) -> String {
    format!("Installed (Ferrum's copy, {})", super::megabytes(bytes))
}

pub const NOT_AVAILABLE: &str = "Not available as a download";
pub const NOT_FOR_HOST: &str = "Not available for this host";

impl Listed {
    /// The row's state: "On PATH (/usr/bin/ty)", "Installed (Ferrum's copy, 12.3 MB)" with the
    /// copy's size on disk, "Not installed (12.3 MB)" with the size of the download,
    /// "Downloading 40%", "Not available as a download". A program on `PATH` is named first,
    /// together with what there is of Ferrum's copy.
    fn text(&self) -> String {
        let copy = match (self.sending.map(|p| ("Sending", p)).or(self.downloading.map(|p| ("Downloading", p))), self.entry) {
            (Some((what, p)), _) => Some(format!("{what} {p}%")),
            (None, Some(_)) if self.installed.is_some() => self.installed.map(installed_text),
            (None, Some(e)) if self.on_path.is_none() => Some(format!("Not installed ({})", super::megabytes(e.size))),
            (None, None) if self.on_path.is_none() => Some(if self.host { NOT_FOR_HOST } else { NOT_AVAILABLE }.to_string()),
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
    if wb.host.is_remote() {
        return manage_host(wb);
    }
    let mut items: Vec<QuickItem> = lsp::SERVERS
        .iter()
        .map(|s| QuickItem { label: s.long_title.to_string(), description: listed(wb, s).text(), id: s.name.to_string(), ..Default::default() })
        .collect();
    let gopls = crate::lsp::gopls::local_program().map(|p| p.display().to_string());
    items.push(gopls_item(wb, gopls.as_deref()));
    crate::quick_input::open_pick(wb, "Language servers on this computer", items, |wb, cx, it| {
        if it.id == GOPLS_INSTALL {
            wb.run_command(cx, "ferrum.lsp.gopls.install", &Value::Null);
            return;
        }
        let Some(server) = lsp::server(&it.id) else { return };
        let l = listed(wb, server);
        let Some(entry) = l.entry else { return };
        if l.downloading.is_some() {
            return;
        }
        if l.installed.is_some() {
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

/// The id of the list's gopls row while choosing it builds gopls.
const GOPLS_INSTALL: &str = "gopls:install";

/// The list's row for gopls, which is no component: where the user's Go put it (`found`), or
/// that the user's Go can build it. Ferrum never removes it.
fn gopls_item(wb: &Workbench, found: Option<&str>) -> crate::quick_input::QuickItem {
    let (description, install) = crate::lsp::gopls::row(wb, found);
    crate::quick_input::QuickItem { label: "gopls (Go language server)".into(), description, id: if install { GOPLS_INSTALL.into() } else { String::new() }, ..Default::default() }
}

/// "Language Servers..." in a window on a host: ask the host what it has; the list opens with
/// its answer ([`show_host_list`]).
fn manage_host(wb: &mut Workbench) {
    let label = wb.host.label();
    let files: Vec<HostFile> = host_files(wb).into_iter().map(|(_, f)| f).collect();
    // First the channel (a question left on one that died is ended there), then the question.
    if host_store(wb).is_none() {
        let why = if wb.host.conn().is_none() { "it is not connected" } else { "its Ferrum server does not take language servers (reconnect to update it)" };
        return wb.notify(Level::Info, &format!("Language servers cannot be installed in {label} from here: {why}."));
    }
    if wb.components.host.listing.is_some() {
        return;
    }
    if let Some((_, store)) = wb.components.host.store.as_mut() {
        wb.components.host.listing = Some(store.query(&files));
    }
}

/// Every server of the catalogue with its state on the host. Choosing one that is not
/// installed installs it to the host; choosing Ferrum's copy there offers to remove it. A server
/// on the host's `PATH` is the user's: it is shown and left alone.
fn show_host_list(wb: &mut Workbench, rows: Vec<HostRow>) {
    use crate::quick_input::QuickItem;
    let row = |rows: &[HostRow], s: &Server| rows.iter().find(|r| r.server == s.name).cloned();
    let mut items: Vec<QuickItem> = lsp::SERVERS
        .iter()
        .map(|s| QuickItem { label: s.long_title.to_string(), description: listed_on_host(wb, s, row(&rows, s).as_ref()).text(), id: s.name.to_string(), ..Default::default() })
        .collect();
    let gopls = crate::lsp::gopls::host_program(wb);
    items.push(gopls_item(wb, gopls.as_deref()));
    let label = wb.host.label();
    crate::quick_input::open_pick(wb, &format!("Language servers in {label}"), items, move |wb, cx, it| {
        if it.id == GOPLS_INSTALL {
            wb.run_command(cx, "ferrum.lsp.gopls.install", &Value::Null);
            return;
        }
        let Some(server) = lsp::server(&it.id) else { return };
        let l = listed_on_host(wb, server, row(&rows, server).as_ref());
        let Some(entry) = l.entry else { return };
        if l.downloading.is_some() || l.sending.is_some() {
            return;
        }
        if l.installed.is_some() {
            let items = vec![
                QuickItem { label: format!("Remove {}", server.title), description: format!("Ferrum's copy in {label}"), id: entry.id.clone(), ..Default::default() },
                QuickItem { label: "Keep".into(), ..Default::default() },
            ];
            crate::quick_input::open_pick(wb, &format!("{} is installed in {label}", server.long_title), items, move |wb, cx, it| {
                if !it.id.is_empty() {
                    remove_from_host(wb, server, &it.id);
                    cx.request_redraw();
                }
            });
        } else if l.on_path.is_none() {
            install(wb, server.name);
            cx.request_redraw();
        }
    });
}

/// Remove the host's stored copies of `server`. The host stops the servers that run from its
/// stored copy first and waits for them to end; they report the program missing right after,
/// and the prompt does not offer it again in this session.
fn remove_from_host(wb: &mut Workbench, server: &'static Server, id: &str) {
    let label = wb.host.label();
    not_offered_again(wb, server);
    match host_store(wb) {
        Some(store) => {
            let request = store.remove(id);
            wb.components.host.removing.push((request, server));
        }
        None => wb.notify(Level::Error, &format!("{} could not be removed from {label}: it is not connected.", server.title)),
    }
}

/// `/components/host`: what this window is doing with its host's language servers.
pub fn dump_host(wb: &Workbench) -> Value {
    let h = &wb.components.host;
    json!({
        "platform": host_platform(wb),
        "sending": h.sending.map(|(_, e)| e.id.clone()),
        "wanted": h.wanted.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
        "percent": h.sending.and_then(|(_, e)| send_percent(wb, &e.id)),
        "channel": h.store.is_some(),
        "cannotRun": h.unrunnable,
    })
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
        let e = ENTRY.get_or_init(|| Entry { id: "lsp-ty-linux-x86_64".into(), file: "ty".into(), size: 12_340_000, sha256: [0; 32], tree: None });
        let size = |installed: bool| installed.then_some(e.size);
        let row = |on_path: Option<&str>, entry: bool, installed: bool, downloading: Option<u8>| Listed { on_path: on_path.map(PathBuf::from), entry: entry.then_some(e), installed: size(installed), downloading, sending: None, host: false }.text();
        let on_host = |on_path: Option<&str>, entry: bool, installed: bool, sending: Option<u8>| Listed { on_path: on_path.map(PathBuf::from), entry: entry.then_some(e), installed: size(installed), downloading: None, sending, host: true }.text();
        assert_eq!(on_host(None, true, false, None), "Not installed (12.3 MB)");
        assert_eq!(on_host(None, true, true, None), "Installed (Ferrum's copy, 12.3 MB)");
        assert_eq!(on_host(None, true, false, Some(40)), "Sending 40%");
        assert_eq!(on_host(None, false, false, None), "Not available for this host");
        assert_eq!(on_host(Some("/usr/bin/ty"), false, false, None), "On PATH (/usr/bin/ty)");
        assert_eq!(on_host(Some("/usr/bin/ty"), true, true, None), "On PATH (/usr/bin/ty), Installed (Ferrum's copy, 12.3 MB)");
        assert_eq!(row(None, true, false, None), "Not installed (12.3 MB)");
        assert_eq!(row(None, true, true, None), "Installed (Ferrum's copy, 12.3 MB)");
        assert_eq!(row(None, true, false, Some(40)), "Downloading 40%");
        assert_eq!(row(None, false, false, None), "Not available as a download");
        assert_eq!(row(Some("/usr/bin/ty"), false, false, None), "On PATH (/usr/bin/ty)");
        assert_eq!(row(Some("/usr/bin/ty"), true, false, None), "On PATH (/usr/bin/ty)");
        assert_eq!(row(Some("/usr/bin/ty"), true, true, None), "On PATH (/usr/bin/ty), Installed (Ferrum's copy, 12.3 MB)");
        assert_eq!(row(Some("/usr/bin/ty"), true, false, Some(7)), "On PATH (/usr/bin/ty), Downloading 7%");
        // The size shown for an installed copy is the file's own, not the list's.
        let small = Listed { on_path: None, entry: Some(e), installed: Some(2_600_000), downloading: None, sending: None, host: false };
        assert_eq!(small.text(), "Installed (Ferrum's copy, 2.6 MB)");
    }

    /// A channel that is gone with answers outstanding: everything that waited ends, each
    /// transfer and removal is said once with the host it was for, and nothing is said twice.
    #[test]
    fn a_lost_channel_ends_what_waited_and_says_it_once() {
        static ENTRY: std::sync::OnceLock<Entry> = std::sync::OnceLock::new();
        let e = ENTRY.get_or_init(|| Entry { id: "lsp-ty-linux-x86_64".into(), file: "ty".into(), size: 1, sha256: [0; 32], tree: None });
        let mut h = HostState { place: "WSL: Ubuntu".into(), sending: Some((7, e)), listing: Some(8), removing: vec![(9, lsp::server("taplo").unwrap())], ..Default::default() };
        assert_eq!(
            h.lost("the connection was lost"),
            ["ty (Python language server) was not installed in WSL: Ubuntu: the connection was lost.", "Taplo could not be removed from WSL: Ubuntu: the connection was lost."]
        );
        assert!(h.sending.is_none() && h.listing.is_none() && h.removing.is_empty());
        assert!(h.lost("the connection was lost").is_empty());
        // Nothing under way: nothing to say.
        assert!(HostState::default().lost("x").is_empty());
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
        let e = Entry { id: "lsp-taplo-linux-x86_64".into(), file: "srv".into(), size: data.len() as u64, sha256: h.finish(), tree: None };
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
