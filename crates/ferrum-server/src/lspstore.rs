//! The host's store of language servers (the `OpenLspStore` channel): programs the editor
//! downloaded on the user's computer and sends here, so a host without internet access gets a
//! language server too.
//!
//! **Where.** `$HOME/.ferrum-server/lsp/<server>/<first 16 hex digits of the SHA-256>/<file>`.
//! The path is worked out here from the component id and the hash; the editor names a file by
//! `(id, file, size, sha256)` and every part is checked with the rules of the component list
//! ([`rules`]): the id is a language server's for this host's platform, the file a single plain
//! name. Nothing the editor sends is used as a path.
//!
//! **Writing.** One transfer at a time per connection. The bytes go to a private file made in
//! the destination directory (created exclusively, mode 0600), never more than the size the
//! request named and never more than [`MAX_FILE`]; they are hashed as they arrive. Only a file
//! whose size and SHA-256 equal the request is given mode 0500 and renamed into place (a link
//! at the destination is replaced, never followed). Everything else is deleted, also when the
//! channel closes or the connection drops. The directories are made 0700 and must be the
//! user's own plain directories.
//!
//! **Running.** [`program`] is what the spawn check asks for a command that is not on `PATH`:
//! the stored file, only if its size and SHA-256 equal what the editor's component list says
//! (hashed the first time in this run and again whenever its size, time, identity or mode
//! differ), its owner may run it, nobody else may write it, and every directory above it up to
//! the store's root is the user's own and plain.

use crate::host::{Cx, Host, Service};
use ferrum_agent::sha256::Sha256;
use ferrum_remote_proto::msg::{self, Msg, code};
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// The line rules of the component list: the very file the editor's build checks its list with.
#[allow(dead_code)]
#[path = "../../ferrum-components/src/rules.rs"]
mod rules;

/// No language server file is larger than this, whatever a request says.
pub const MAX_FILE: u64 = 512 * 1024 * 1024;

/// A leftover of a transfer that never ended (the server was killed) is deleted when it is
/// older than this.
const STALE_PART: Duration = Duration::from_secs(3600);

/// A file of the editor's component list, every field checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreFile {
    /// The catalogue name of the server, which is also the command that starts it.
    pub server: &'static str,
    pub file: String,
    pub size: u64,
    pub sha256: [u8; 32],
}

fn hex(b: &[u8]) -> String {
    ferrum_agent::sha256::hex(b)
}

/// The platform name of this host in a component id (`linux-x86_64`); `None`: no language
/// server is built for it.
pub fn host_platform() -> Option<&'static str> {
    let want = format!("{}-{}", std::env::consts::OS, crate::switches::arch());
    rules::LSP_PLATFORMS.iter().find(|p| **p == want).copied()
}

/// Check what the editor sent with the rules of the component list. `Err`: why it is refused.
pub fn checked(w: &msg::LspFileW) -> Result<StoreFile, String> {
    if w.sha256.0.len() != 32 {
        return Err("the SHA-256 must be 32 bytes".into());
    }
    let line = format!("{}\t{}\t{}\t{}", w.id, w.file, w.size, hex(&w.sha256.0));
    let fields = rules::check_line(&line, &[])?;
    let Some((server, platform)) = rules::lsp_id(fields.id) else { return Err(format!("{:?} is not a language server", w.id)) };
    if host_platform() != Some(platform) {
        return Err(format!("{} is not for this host", w.id));
    }
    if w.size > MAX_FILE {
        return Err(format!("{} bytes is more than a language server may have", w.size));
    }
    let mut sha256 = [0u8; 32];
    sha256.copy_from_slice(&w.sha256.0);
    Ok(StoreFile { server, file: fields.file.to_string(), size: w.size, sha256 })
}

/// The catalogue server a component id of this host's platform names.
fn server_of(id: &str) -> Result<&'static str, String> {
    match rules::lsp_id(id) {
        Some((server, platform)) if host_platform() == Some(platform) => Ok(server),
        Some(_) => Err(format!("{id} is not for this host")),
        None => Err(format!("{id:?} is not a language server")),
    }
}

/// `$HOME/.ferrum-server/lsp` (`None`: no absolute home).
pub fn root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute())?;
    Some(home.join(".ferrum-server").join("lsp"))
}

fn dir_of(root: &Path, f: &StoreFile) -> PathBuf {
    root.join(f.server).join(&hex(&f.sha256)[..16])
}

/// Where the file `f` lies in the store at `root`.
pub fn path_of(root: &Path, f: &StoreFile) -> PathBuf {
    dir_of(root, f).join(&f.file)
}

/// Is `path` a program of the store?
pub fn is_own(path: &Path) -> bool {
    root().is_some_and(|r| path.starts_with(r))
}

fn euid() -> u32 {
    // SAFETY: geteuid cannot fail.
    unsafe { libc::geteuid() }
}

/// `dir` is a directory of the user's own that is no link and that nobody else may write.
fn plain_private(dir: &Path) -> Result<(), String> {
    let m = std::fs::symlink_metadata(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if !m.is_dir() {
        return Err(format!("{} is not a directory", dir.display()));
    }
    if m.uid() != euid() {
        return Err(format!("{} belongs to another user", dir.display()));
    }
    if m.mode() & 0o022 != 0 {
        return Err(format!("{} is writable by other users", dir.display()));
    }
    Ok(())
}

/// Make `dir` (mode 0700) or take it as it is when it is the user's own plain directory; one
/// that others may write is made private.
fn ensure_private(dir: &Path) -> Result<(), String> {
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let m = std::fs::symlink_metadata(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            if !m.is_dir() {
                return Err(format!("{} is not a directory", dir.display()));
            }
            if m.uid() != euid() {
                return Err(format!("{} belongs to another user", dir.display()));
            }
            if m.mode() & 0o022 != 0 {
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| format!("{}: {e}", dir.display()))?;
            }
            Ok(())
        }
        Err(e) => Err(format!("{}: {e}", dir.display())),
    }
}

/// The directories from the store's root down to `f`'s own, each made or checked.
fn ensure_dirs(root: &Path, f: &StoreFile) -> Result<PathBuf, String> {
    // `.ferrum-server` is where the server itself is installed: made here only when the
    // server runs from somewhere else.
    if let Some(base) = root.parent() {
        ensure_private(base)?;
    }
    ensure_private(root)?;
    ensure_private(&root.join(f.server))?;
    let dir = dir_of(root, f);
    ensure_private(&dir)?;
    Ok(dir)
}

// ---------------------------------------------------------------- a transfer

/// A file being received: what was written so far, in a private file next to its destination.
pub struct Transfer {
    file: StoreFile,
    root: PathBuf,
    part: PathBuf,
    out: Option<File>,
    hasher: Option<Sha256>,
    written: u64,
    committed: bool,
}

fn part_name() -> String {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    format!(".part-{}-{}-{nanos:08x}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}

fn remove_stale_parts(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let old = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|age| age > STALE_PART);
        if old && e.file_name().to_string_lossy().starts_with(".part-") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

impl Transfer {
    pub fn begin(root: &Path, file: StoreFile) -> Result<Transfer, String> {
        let dir = ensure_dirs(root, &file)?;
        remove_stale_parts(&dir);
        let part = dir.join(part_name());
        // Created exclusively: an existing name, a link included, is an error and is not opened.
        let out = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&part).map_err(|e| format!("cannot create a file in {}: {e}", dir.display()))?;
        Ok(Transfer { file, root: root.to_path_buf(), part, out: Some(out), hasher: Some(Sha256::new()), written: 0, committed: false })
    }

    /// Append `data`. More bytes than the request named are refused before any is written.
    pub fn write(&mut self, data: &[u8]) -> Result<(), String> {
        if self.written + data.len() as u64 > self.file.size {
            return Err(format!("more than the {} bytes the file has", self.file.size));
        }
        let (Some(out), Some(h)) = (self.out.as_mut(), self.hasher.as_mut()) else { return Err("the transfer has ended".into()) };
        out.write_all(data).map_err(|e| e.to_string())?;
        h.update(data);
        self.written += data.len() as u64;
        Ok(())
    }

    /// Size, then SHA-256, then mode 0500 and the rename into place.
    pub fn commit(mut self) -> Result<PathBuf, String> {
        if self.written != self.file.size {
            return Err(format!("{} of {} bytes arrived", self.written, self.file.size));
        }
        let digest = self.hasher.take().map(Sha256::finish).unwrap_or([0; 32]);
        if digest != self.file.sha256 {
            return Err("the file did not match its checksum".into());
        }
        let out = self.out.take().ok_or("the transfer has ended")?;
        out.set_permissions(std::fs::Permissions::from_mode(0o500)).map_err(|e| e.to_string())?;
        out.sync_all().map_err(|e| e.to_string())?;
        drop(out);
        let target = path_of(&self.root, &self.file);
        // `rename` replaces what the name is, a link too: it is never followed.
        std::fs::rename(&self.part, &target).map_err(|e| format!("{}: {e}", target.display()))?;
        self.committed = true;
        if let Some(dir) = target.parent().and_then(|d| File::open(d).ok()) {
            let _ = dir.sync_all();
        }
        forget(&target);
        Ok(target)
    }
}

impl Drop for Transfer {
    /// A transfer that did not end with the file in place leaves nothing: the private file goes,
    /// and the directories made for it when they are empty.
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        self.out = None;
        let _ = std::fs::remove_file(&self.part);
        let dir = dir_of(&self.root, &self.file);
        let _ = std::fs::remove_dir(&dir);
        let _ = std::fs::remove_dir(self.root.join(self.file.server));
    }
}

// ---------------------------------------------------------------- the stored program

/// What a verified file looked like: while it still looks so, it is not hashed again.
#[derive(Clone, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    /// Device, inode and mode: a replaced file, or one whose permissions changed, is another.
    identity: (u64, u64, u32),
}

fn stamp_of(m: &std::fs::Metadata) -> Stamp {
    Stamp { len: m.len(), modified: m.modified().ok(), identity: (m.dev(), m.ino(), m.mode()) }
}

/// The files that passed the size and SHA-256 check in this run, as they looked then.
static VERIFIED: Mutex<Vec<(PathBuf, [u8; 32], Stamp)>> = Mutex::new(Vec::new());

fn verified_list() -> std::sync::MutexGuard<'static, Vec<(PathBuf, [u8; 32], Stamp)>> {
    VERIFIED.lock().unwrap_or_else(|e| e.into_inner())
}

fn forget(path: &Path) {
    verified_list().retain(|(p, _, _)| p != path);
}

/// `Ok(false)`: no such file. `Ok(true)`: the file at `path` equals `f` (size and SHA-256) and
/// is a program of the user's own that nobody else may write. `Err`: why it is not used.
fn usable(path: &Path, f: &StoreFile) -> Result<bool, String> {
    // The file itself, never what a link at its name points to.
    let mut file = match std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.to_string()),
    };
    let m = file.metadata().map_err(|e| e.to_string())?;
    if !m.is_file() {
        return Err("it is not a regular file".into());
    }
    if m.uid() != euid() {
        return Err("it belongs to another user".into());
    }
    if m.mode() & 0o022 != 0 {
        return Err("it is writable by other users".into());
    }
    if m.mode() & 0o100 == 0 {
        return Err("it is not executable".into());
    }
    if m.len() != f.size {
        return Err(format!("it has {} bytes, not {}", m.len(), f.size));
    }
    let now = stamp_of(&m);
    if verified_list().iter().any(|(p, h, s)| p == path && *h == f.sha256 && *s == now) {
        return Ok(true);
    }
    forget(path);
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut left = f.size;
    while left > 0 {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        left = left.saturating_sub(n as u64);
    }
    if left != 0 || h.finish() != f.sha256 {
        return Err("it does not match its checksum".into());
    }
    // Unchanged while it was read: what was hashed is what the stamp describes.
    if file.metadata().is_ok_and(|m| stamp_of(&m) == now) {
        verified_list().push((path.to_path_buf(), f.sha256, now));
    }
    Ok(true)
}

/// The stored program of `f`, checked (see the module docs). Every refusal other than a missing
/// file is logged.
pub fn program(f: &StoreFile) -> Option<PathBuf> {
    program_in(&root()?, f)
}

pub fn program_in(root: &Path, f: &StoreFile) -> Option<PathBuf> {
    let path = path_of(root, f);
    if std::fs::symlink_metadata(&path).is_err() {
        return None;
    }
    let dirs = [root.to_path_buf(), root.join(f.server), dir_of(root, f)];
    let answer = dirs.iter().try_for_each(|d| plain_private(d)).and_then(|()| usable(&path, f));
    match answer {
        Ok(true) => Some(path),
        Ok(false) => None,
        Err(why) => {
            log::warn!("the stored language server {} ({}) is not used: {why}", f.server, path.display());
            None
        }
    }
}

/// Remove every stored copy of `server` (a catalogue name). A link in the place of its
/// directory is removed itself; nothing behind a link is touched.
pub fn remove(root: &Path, server: &str) -> Result<(), String> {
    if !rules::LSP_SERVERS.contains(&server) {
        return Err(format!("{server:?} is not a language server"));
    }
    match std::fs::symlink_metadata(root) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        _ => plain_private(root)?,
    }
    let dir = root.join(server);
    let gone = match std::fs::symlink_metadata(&dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(&dir),
        Ok(_) => std::fs::remove_file(&dir),
    };
    verified_list().retain(|(p, _, _)| !p.starts_with(&dir));
    gone.map_err(|e| format!("{}: {e}", dir.display()))
}

/// One row per server of the catalogue: its program on the login `PATH`, and whether the store
/// holds a file of the size `files` names for it (nothing is read or hashed for the list).
pub fn rows(root: Option<&Path>, files: &[StoreFile]) -> Vec<msg::LspStoreRowW> {
    let path = std::ffi::OsString::from(crate::loginenv::linux_only_path(&crate::loginenv::path(), &crate::env::automount_root()));
    rules::LSP_SERVERS
        .iter()
        .map(|server| {
            let on_path = ferrum_lsp::resolve_program(server, Some(path.as_os_str()), Path::new("/")).ok().map(|p| p.display().to_string());
            let installed = root.is_some_and(|root| {
                files.iter().filter(|f| f.server == *server).any(|f| std::fs::symlink_metadata(path_of(root, f)).is_ok_and(|m| m.is_file() && m.len() == f.size))
            });
            msg::LspStoreRowW { server: server.to_string(), on_path, installed }
        })
        .collect()
}

// ---------------------------------------------------------------- the channel

pub struct StoreSvc {
    host: Arc<Host>,
    root: Option<PathBuf>,
    /// The transfer of this channel, with the id of its request.
    transfer: Option<(u64, Transfer)>,
}

impl StoreSvc {
    pub fn open(cx: &Cx) -> StoreSvc {
        StoreSvc { host: cx.host.clone(), root: root(), transfer: None }
    }

    /// End this channel's transfer without the file: what was received is deleted and the
    /// connection may start another.
    fn abandon(&mut self) {
        if self.transfer.take().is_some() {
            self.host.lsp_transfer.store(false, Ordering::SeqCst);
        }
    }

    fn put(&mut self, cx: &Cx, p: msg::LspStorePut) {
        let file = match checked(&p.file) {
            Ok(f) => f,
            Err(why) => return cx.error(p.id, code::INVALID, why),
        };
        let Some(root) = self.root.clone() else { return cx.error(p.id, code::IO, "the host has no home folder") };
        if self.host.lsp_transfer.swap(true, Ordering::SeqCst) {
            return cx.error(p.id, code::BUSY, "another language server is being sent on this connection");
        }
        match Transfer::begin(&root, file) {
            Ok(t) => self.transfer = Some((p.id, t)),
            Err(why) => {
                self.host.lsp_transfer.store(false, Ordering::SeqCst);
                cx.error(p.id, code::IO, why);
            }
        }
    }
}

impl Service for StoreSvc {
    fn on_msg(&mut self, cx: &Cx, m: Msg) {
        match m {
            Msg::LspStoreQuery(q) => {
                // A file that does not pass the checks is not looked for.
                let files: Vec<StoreFile> = q.files.iter().filter_map(|f| checked(f).ok()).collect();
                cx.send(msg::LspStoreState { id: q.id, rows: rows(self.root.as_deref(), &files) });
            }
            Msg::LspStorePut(p) => self.put(cx, p),
            Msg::LspStoreData(d) => {
                let Some((id, t)) = self.transfer.as_mut().filter(|(id, _)| *id == d.id) else { return };
                let id = *id;
                if let Err(why) = t.write(&d.data.0) {
                    self.abandon();
                    cx.error(id, code::TOO_LARGE, why);
                }
            }
            Msg::LspStoreCommit(c) => {
                let Some((id, t)) = self.transfer.take_if(|(id, _)| *id == c.id) else { return };
                let done = t.commit();
                self.host.lsp_transfer.store(false, Ordering::SeqCst);
                match done {
                    Ok(path) => {
                        log::info!("language server stored at {}", path.display());
                        cx.send(msg::LspStoreDone { id });
                    }
                    Err(why) => cx.error(id, code::REFUSED, why),
                }
            }
            Msg::LspStoreCancel(c) => {
                if self.transfer.as_ref().is_some_and(|(id, _)| *id == c.id) {
                    self.abandon();
                    cx.error(c.id, code::CANCELLED, "cancelled");
                }
            }
            Msg::LspStoreRemove(r) => {
                let answer = server_of(&r.file_id).and_then(|server| {
                    if self.transfer.as_ref().is_some_and(|(_, t)| t.file.server == server) {
                        return Err("it is being sent".to_string());
                    }
                    match &self.root {
                        Some(root) => remove(root, server),
                        None => Ok(()),
                    }
                });
                match answer {
                    Ok(()) => {
                        cx.send(msg::LspStoreDone { id: r.id });
                    }
                    Err(why) => cx.error(r.id, code::REFUSED, why),
                }
            }
            other => {
                if let Some(id) = other.request_id() {
                    cx.error(id, code::UNSUPPORTED, format!("unsupported request {:#06x}", other.type_id()));
                }
            }
        }
    }

    fn on_wake(&mut self, _cx: &Cx) {}

    fn shutdown(&mut self, _cx: &Cx) {
        self.abandon();
    }
}

impl Drop for StoreSvc {
    fn drop(&mut self) {
        self.abandon();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_remote_proto::wire::Bytes;

    fn sha(data: &[u8]) -> [u8; 32] {
        ferrum_agent::sha256::sha256(data)
    }

    fn id(server: &str) -> String {
        format!("lsp-{server}-{}", host_platform().expect("a platform with language servers"))
    }

    fn wire(server: &str, file: &str, data: &[u8]) -> msg::LspFileW {
        msg::LspFileW { id: id(server), file: file.into(), size: data.len() as u64, sha256: Bytes(sha(data).to_vec()) }
    }

    fn mode(p: &Path) -> u32 {
        std::fs::symlink_metadata(p).unwrap().mode() & 0o7777
    }

    const DATA: &[u8] = b"#!/bin/sh\nexit 0\n";

    #[test]
    fn only_a_language_server_file_of_this_host_passes_the_checks() {
        let ok = checked(&wire("taplo", "taplo-1.0", DATA)).unwrap();
        assert_eq!((ok.server, ok.file.as_str(), ok.size), ("taplo", "taplo-1.0", DATA.len() as u64));
        let other = if host_platform() == Some("linux-x86_64") { "linux-aarch64" } else { "linux-x86_64" };
        let bad = |f: &dyn Fn(&mut msg::LspFileW)| {
            let mut w = wire("taplo", "taplo-1.0", DATA);
            f(&mut w);
            checked(&w)
        };
        for (what, r) in [
            ("not a server", bad(&|w| w.id = "lsp-pyright-linux-x86_64".into())),
            ("another component", bad(&|w| w.id = "grammars-web".into())),
            ("another platform", bad(&|w| w.id = format!("lsp-taplo-{other}"))),
            ("windows", bad(&|w| w.id = "lsp-taplo-windows-x86_64".into())),
            ("a path as id", bad(&|w| w.id = "lsp-../../x-linux-x86_64".into())),
            ("a tab in the id", bad(&|w| w.id = format!("{}\tx", id("taplo")))),
            ("a path", bad(&|w| w.file = "../taplo".into())),
            ("an absolute path", bad(&|w| w.file = "/tmp/taplo".into())),
            ("a dot file", bad(&|w| w.file = ".profile".into())),
            ("an empty name", bad(&|w| w.file = String::new())),
            ("an exe", bad(&|w| w.file = "taplo.exe".into())),
            ("a newline", bad(&|w| w.file = "taplo\nx".into())),
            ("no size", bad(&|w| w.size = 0)),
            ("too large", bad(&|w| w.size = MAX_FILE + 1)),
            ("a short hash", bad(&|w| w.sha256 = Bytes(vec![1; 31]))),
        ] {
            assert!(r.is_err(), "{what}: {r:?}");
        }
    }

    #[test]
    fn a_transfer_ends_in_a_private_program_at_the_computed_path_or_in_nothing() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join(".ferrum-server").join("lsp");
        let f = checked(&wire("taplo", "taplo-1.0", DATA)).unwrap();
        let mut t = Transfer::begin(&root, f.clone()).unwrap();
        t.write(&DATA[..5]).unwrap();
        t.write(&DATA[5..]).unwrap();
        let at = t.commit().unwrap();
        assert_eq!(at, root.join("taplo").join(&hex(&sha(DATA))[..16]).join("taplo-1.0"));
        assert_eq!(std::fs::read(&at).unwrap(), DATA);
        assert_eq!(mode(&at), 0o500);
        for dir in [root.clone(), root.join("taplo"), at.parent().unwrap().to_path_buf()] {
            assert_eq!(mode(&dir), 0o700, "{}", dir.display());
        }
        assert_eq!(std::fs::read_dir(at.parent().unwrap()).unwrap().count(), 1, "no private file is left");
        assert_eq!(program_in(&root, &f), Some(at.clone()));

        // Other bytes of the same size, one byte too many, too few: nothing is left.
        let g = checked(&wire("ty", "ty-1.0", DATA)).unwrap();
        let mut t = Transfer::begin(&root, g.clone()).unwrap();
        t.write(b"#!/bin/sh\nexit 1\n").unwrap();
        assert!(t.commit().unwrap_err().contains("checksum"));
        assert!(!root.join("ty").exists());
        let mut t = Transfer::begin(&root, g.clone()).unwrap();
        t.write(DATA).unwrap();
        assert!(t.write(b"x").is_err());
        drop(t);
        assert!(!root.join("ty").exists());
        let mut t = Transfer::begin(&root, g.clone()).unwrap();
        t.write(&DATA[..3]).unwrap();
        assert!(t.commit().unwrap_err().contains("3 of"));
        assert!(!root.join("ty").exists());
        assert_eq!(program_in(&root, &g), None);
    }

    #[test]
    fn a_link_at_the_destination_is_replaced_and_never_followed() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("lsp");
        let f = checked(&wire("taplo", "taplo-1.0", DATA)).unwrap();
        let victim = d.path().join("victim");
        std::fs::write(&victim, b"the user's own file").unwrap();
        let at = path_of(&root, &f);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&victim, &at).unwrap();
        assert_eq!(program_in(&root, &f), None, "a link is not a stored program");
        let mut t = Transfer::begin(&root, f.clone()).unwrap();
        t.write(DATA).unwrap();
        t.commit().unwrap();
        assert!(std::fs::symlink_metadata(&at).unwrap().is_file());
        assert_eq!(std::fs::read(&victim).unwrap(), b"the user's own file");
        // A link in the place of a directory: nothing is written through it.
        let g = checked(&wire("ty", "ty-1.0", DATA)).unwrap();
        let elsewhere = d.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join("ty")).unwrap();
        assert!(Transfer::begin(&root, g).is_err());
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
        // Removing a server whose directory is a link removes the link only.
        remove(&root, "ty").unwrap();
        assert!(elsewhere.is_dir() && std::fs::symlink_metadata(root.join("ty")).is_err());
    }

    #[test]
    fn a_stored_program_runs_only_while_it_equals_the_list() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("lsp");
        let f = checked(&wire("marksman", "marksman-1.0", DATA)).unwrap();
        assert_eq!(program_in(&root, &f), None);
        let mut t = Transfer::begin(&root, f.clone()).unwrap();
        t.write(DATA).unwrap();
        let at = t.commit().unwrap();
        let chmod = |p: &Path, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        assert_eq!(program_in(&root, &f), Some(at.clone()));
        assert_eq!(program_in(&root, &f), Some(at.clone()), "the second look agrees");
        // The list names other bytes for the same place (the directory is named after the
        // start of the hash only): refused.
        let mut other = f.clone();
        other.sha256[31] ^= 1;
        assert_eq!(path_of(&root, &other), at);
        assert_eq!(program_in(&root, &other), None);
        assert_eq!(program_in(&root, &f), Some(at.clone()));
        for m in [0o400, 0o520, 0o502] {
            chmod(&at, m);
            assert_eq!(program_in(&root, &f), None, "{m:o}");
        }
        // Same size, other bytes, although an earlier look passed.
        chmod(&at, 0o700);
        std::fs::write(&at, b"#!/bin/sh\nexit 1\n").unwrap();
        chmod(&at, 0o500);
        assert_eq!(program_in(&root, &f), None);
        chmod(&at, 0o700);
        std::fs::write(&at, DATA).unwrap();
        chmod(&at, 0o500);
        assert_eq!(program_in(&root, &f), Some(at.clone()));
        // A directory above it that others may write.
        chmod(at.parent().unwrap(), 0o777);
        assert_eq!(program_in(&root, &f), None);
        chmod(at.parent().unwrap(), 0o700);
        remove(&root, "marksman").unwrap();
        assert_eq!(program_in(&root, &f), None);
        assert!(!root.join("marksman").exists());
        assert!(remove(&root, "marksman").is_ok(), "nothing to remove is no error");
        assert!(remove(&root, "../x").is_err());
    }
}
