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
//! user's own plain directories. Once a file is in place the server's older copies (other
//! hashes) are removed, and so is what a transfer that never ended left behind.
//!
//! **A server of several files** (`LspFileW.tree`) arrives as one archive, written and checked
//! as above. It is then unpacked here, by the editor's own unpacker with its bounds
//! (`ferrum_unpack`: regular files and directories only, plain relative paths, bounded
//! counts and sizes), into a new directory next to `<hash>/tree`, which is moved into place
//! only when the digest of the unpacked files is the one the request named. The archive is
//! not kept, and a failed unpacking leaves nothing.
//!
//! **Removing.** A server is removed with every copy the store has of it. The language servers
//! of the connection that run from a stored copy are stopped first, and the removal waits
//! (at most [`STOP_WAIT`]) until they have ended; a server that runs from the user's own program
//! is not touched.
//!
//! **Running.** [`program`] is what the spawn check asks for a command that is not on `PATH`:
//! the stored file, only if its size and SHA-256 equal what the editor's component list says
//! (hashed the first time in this run and again whenever its size, time, identity or mode
//! differ), its owner may run it, nobody else may write it, and every directory above it up to
//! `.ferrum-server` is the user's own and plain. For a server of several files it is the
//! program inside the unpacked tree, only while the whole tree is the one the editor's
//! component list names: every file is read and hashed the first time in this run, and again
//! whenever any entry's size, times, identity or mode differ. The list of what the host has
//! says "installed" only for a copy that passes this same check.

use crate::host::{Cx, Host, Service};
use ferrum_agent::sha256::Sha256;
use ferrum_remote_proto::msg::{self, Msg, code};
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};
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

/// How long a removal waits for the language servers it stopped to end. One that does not
/// answer is killed after two steps of 1.5 s, so this is reached only when something is badly
/// wrong; the removal is tried then all the same.
pub const STOP_WAIT: Duration = Duration::from_secs(8);

/// A file of the editor's component list, every field checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreFile {
    /// The catalogue name of the server, which is also the command that starts it.
    pub server: &'static str,
    pub file: String,
    pub size: u64,
    pub sha256: [u8; 32],
    /// A server of several files: the digest of its unpacked files and its program in the tree.
    pub tree: Option<([u8; 32], &'static str)>,
}

/// The directory of a several-file server's unpacked tree, in its `<hash>` directory.
pub const TREE_DIR: &str = "tree";

/// The SHA-256 of this server for the unpacker.
struct Sha(Sha256);

impl ferrum_unpack::Digest for Sha {
    fn new() -> Self {
        Sha(Sha256::new())
    }

    fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    fn finish(self) -> [u8; 32] {
        self.0.finish()
    }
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
    let digest = match &w.tree {
        Some(t) if t.0.len() != 32 => return Err("the digest of the files must be 32 bytes".into()),
        Some(t) => Some(t.0.clone()),
        None => None,
    };
    // The line as the component list has it: with the digest of the files for a server of
    // several files, which the rules require of such a server and refuse of every other.
    let line = match &digest {
        Some(t) => format!("{}\t{}\t{}\t{}\t{}", w.id, w.file, w.size, hex(&w.sha256.0), hex(t)),
        None => format!("{}\t{}\t{}\t{}", w.id, w.file, w.size, hex(&w.sha256.0)),
    };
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
    let tree = match (digest, rules::lsp_tree(server, platform)) {
        (Some(t), Some(program)) => {
            let mut d = [0u8; 32];
            d.copy_from_slice(&t);
            Some((d, program))
        }
        _ => None,
    };
    Ok(StoreFile { server, file: fields.file.to_string(), size: w.size, sha256, tree })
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

/// Where the program of `f` lies in the store at `root`: the file itself, or the program in
/// the unpacked tree of a server of several files.
pub fn path_of(root: &Path, f: &StoreFile) -> PathBuf {
    match f.tree {
        Some((_, program)) => program.split('/').fold(tree_of(root, f), |p, name| p.join(name)),
        None => dir_of(root, f).join(&f.file),
    }
}

/// Where the unpacked tree of the several-file server `f` lies.
pub fn tree_of(root: &Path, f: &StoreFile) -> PathBuf {
    dir_of(root, f).join(TREE_DIR)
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

/// Delete what transfers that never ended left in the directories of one server
/// (`server_dir`: `root/<server>`): private files older than [`STALE_PART`], in every `<hash>`
/// directory that is a plain directory. Nothing behind a link is looked at.
fn remove_stale_parts(server_dir: &Path, older_than: Duration) {
    let Ok(dirs) = std::fs::read_dir(server_dir) else { return };
    for dir in dirs.flatten() {
        if !std::fs::symlink_metadata(dir.path()).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let Ok(files) = std::fs::read_dir(dir.path()) else { continue };
        for e in files.flatten() {
            // `DirEntry::metadata` does not follow a link.
            let old = e.metadata().ok().filter(|m| m.is_file()).and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|age| age > older_than);
            if old && e.file_name().to_string_lossy().starts_with(".part-") {
                let _ = std::fs::remove_file(e.path());
            }
        }
        // What an unpacking that never ended left next to a tree.
        ferrum_unpack::remove_stale(&dir.path().join(TREE_DIR), older_than);
        // A directory that held nothing else goes too (not the one about to be written: it
        // is made again right after).
        let _ = std::fs::remove_dir(dir.path());
    }
}

/// Remove `path` itself: a directory with what is in it, anything else (a link too) as the one
/// name it is. Nothing behind a link is touched.
fn remove_plain(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
    }
}

/// The server's older copies: everything in `root/<server>` but the directory of `keep`.
fn remove_other_copies(root: &Path, keep: &StoreFile) {
    let kept = dir_of(root, keep);
    let Ok(rd) = std::fs::read_dir(root.join(keep.server)) else { return };
    for e in rd.flatten() {
        let path = e.path();
        if path == kept {
            continue;
        }
        match remove_plain(&path) {
            Ok(()) => forget_under(&path),
            Err(err) => log::warn!("an older copy of {} was not removed ({}): {err}", keep.server, path.display()),
        }
    }
}

/// Why bytes were not taken.
#[derive(Debug, PartialEq, Eq)]
pub enum WriteError {
    /// More bytes than the request named.
    TooLarge(String),
    Io(String),
}

impl WriteError {
    /// The wire code and the text of the refusal.
    pub fn answer(self) -> (u16, String) {
        match self {
            WriteError::TooLarge(why) => (code::TOO_LARGE, why),
            WriteError::Io(why) => (code::IO, why),
        }
    }
}

impl Transfer {
    pub fn begin(root: &Path, file: StoreFile) -> Result<Transfer, String> {
        // What a killed transfer of this server left, whichever copy it was for.
        remove_stale_parts(&root.join(file.server), STALE_PART);
        let dir = ensure_dirs(root, &file)?;
        let part = dir.join(part_name());
        // Created exclusively: an existing name, a link included, is an error and is not opened.
        let out = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&part).map_err(|e| format!("cannot create a file in {}: {e}", dir.display()))?;
        Ok(Transfer { file, root: root.to_path_buf(), part, out: Some(out), hasher: Some(Sha256::new()), written: 0, committed: false })
    }

    /// Append `data`. More bytes than the request named are refused before any is written.
    pub fn write(&mut self, data: &[u8]) -> Result<(), WriteError> {
        if self.written + data.len() as u64 > self.file.size {
            return Err(WriteError::TooLarge(format!("more than the {} bytes the file has", self.file.size)));
        }
        let (Some(out), Some(h)) = (self.out.as_mut(), self.hasher.as_mut()) else { return Err(WriteError::Io("the transfer has ended".into())) };
        out.write_all(data).map_err(|e| WriteError::Io(format!("the file could not be written: {e}")))?;
        h.update(data);
        self.written += data.len() as u64;
        Ok(())
    }

    /// Size, then SHA-256, then mode 0500 and the rename into place. For a server of several
    /// files: size, then SHA-256 of the archive, then the unpacking next to the tree's place,
    /// the digest of the unpacked files, and the rename of the tree into place; the archive is
    /// deleted. The program's path is returned.
    pub fn commit(mut self) -> Result<PathBuf, String> {
        if self.written != self.file.size {
            return Err(format!("{} of {} bytes arrived", self.written, self.file.size));
        }
        let digest = self.hasher.take().map(Sha256::finish).unwrap_or([0; 32]);
        if digest != self.file.sha256 {
            return Err("the file did not match its checksum".into());
        }
        let out = self.out.take().ok_or("the transfer has ended")?;
        if let Some((digest, program)) = self.file.tree {
            out.sync_all().map_err(|e| e.to_string())?;
            drop(out);
            let tree = tree_of(&self.root, &self.file);
            // The archive itself, never what a link put in its place points to.
            let archive = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&self.part).map_err(|e| e.to_string())?;
            ferrum_unpack::unpack::<Sha>(archive, &tree, &[program], Some(&digest), &ferrum_unpack::LIMITS).map_err(|e| e.message())?;
            // The tree is what is kept: the archive goes.
            forget_under(&tree);
            let _ = std::fs::remove_file(&self.part);
            self.committed = true;
            remove_other_copies(&self.root, &self.file);
            return Ok(path_of(&self.root, &self.file));
        }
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
        // The copies this one replaces (another version's, other hashes) are not kept.
        remove_other_copies(&self.root, &self.file);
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

/// The trees that passed their check in this run, as they looked then.
static VERIFIED_TREES: Mutex<Vec<(PathBuf, [u8; 32], ferrum_unpack::TreeStamp)>> = Mutex::new(Vec::new());

fn verified_trees() -> std::sync::MutexGuard<'static, Vec<(PathBuf, [u8; 32], ferrum_unpack::TreeStamp)>> {
    VERIFIED_TREES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Nothing at `path` or below it counts as checked any more.
fn forget_under(path: &Path) {
    verified_list().retain(|(p, _, _)| !p.starts_with(path));
    verified_trees().retain(|(p, _, _)| !p.starts_with(path));
}

/// `Ok(false)`: no tree. `Ok(true)`: the tree at `tree` is the one with the digest `digest`, every
/// file with its size and SHA-256 and nothing else in it, the user's own, its program one the
/// owner may run, nothing that others may write. `Err`: why it is not used.
fn usable_tree(tree: &Path, digest: &[u8; 32], program: &'static str) -> Result<bool, String> {
    let m = match std::fs::symlink_metadata(tree) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.to_string()),
    };
    if !m.is_dir() {
        return Err("it is not a directory".into());
    }
    for own in [tree.to_path_buf(), path_of_tree_program(tree, program)] {
        match std::fs::symlink_metadata(&own) {
            Ok(m) if m.uid() != euid() => return Err(format!("{} belongs to another user", own.display())),
            Ok(_) => {}
            Err(e) => return Err(format!("{}: {e}", own.display())),
        }
    }
    let limits = &ferrum_unpack::LIMITS;
    // As it looks now: unchanged since it was read whole, it is not read again.
    if let Some(now) = ferrum_unpack::stamp(tree, limits)
        && verified_trees().iter().any(|(p, d, s)| p == tree && d == digest && *s == now)
    {
        return Ok(true);
    }
    verified_trees().retain(|(p, _, _)| p != tree);
    let seen = ferrum_unpack::verify::<Sha>(tree, digest, &[program], limits).map_err(|e| e.message())?;
    // Unchanged while it was read: what was hashed is what the stamp describes.
    if ferrum_unpack::stamp(tree, limits).as_ref() == Some(&seen) {
        verified_trees().push((tree.to_path_buf(), *digest, seen));
    }
    Ok(true)
}

fn path_of_tree_program(tree: &Path, program: &str) -> PathBuf {
    program.split('/').fold(tree.to_path_buf(), |p, name| p.join(name))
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
    let present = match f.tree {
        Some(_) => tree_of(root, f),
        None => path.clone(),
    };
    if std::fs::symlink_metadata(&present).is_err() {
        return None;
    }
    let dirs = store_dirs(root).iter().chain(&[root.join(f.server), dir_of(root, f)]).try_for_each(|d| plain_private(d));
    let answer = dirs.and_then(|()| match f.tree {
        Some((digest, program)) => usable_tree(&tree_of(root, f), &digest, program),
        None => usable(&path, f),
    });
    match answer {
        Ok(true) => Some(path),
        Ok(false) => None,
        Err(why) => {
            log::warn!("the stored language server {} ({}) is not used: {why}", f.server, path.display());
            None
        }
    }
}

/// `.ferrum-server` and the store's root in it: what must be the user's own, plain and private
/// before anything below is run or removed.
fn store_dirs(root: &Path) -> Vec<PathBuf> {
    root.parent().map(Path::to_path_buf).into_iter().chain([root.to_path_buf()]).collect()
}

/// Remove every stored copy of `server` (a catalogue name). A link in the place of its
/// directory is removed itself; nothing behind a link is touched.
pub fn remove(root: &Path, server: &str) -> Result<(), String> {
    if !rules::LSP_SERVERS.contains(&server) {
        return Err(format!("{server:?} is not a language server"));
    }
    match std::fs::symlink_metadata(root) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        _ => store_dirs(root).iter().try_for_each(|d| plain_private(d))?,
    }
    let dir = root.join(server);
    let gone = remove_plain(&dir);
    forget_under(&dir);
    gone.map_err(|e| format!("{}: {e}", dir.display()))
}

/// Does the store hold a copy of `server` that would be started: one of `files` that passes
/// the check of [`program_in`] (hashed unless it was in this run and has not changed since)?
#[cfg(test)]
pub fn installed(root: Option<&Path>, files: &[StoreFile], server: &str) -> bool {
    installed_bytes(root, files, server).is_some()
}

/// The bytes on disk of the copy of `server` that would be started ([`installed`]): the file's
/// size, or the sizes of all files of an unpacked tree. `None`: no such copy.
pub fn installed_bytes(root: Option<&Path>, files: &[StoreFile], server: &str) -> Option<u64> {
    let root = root?;
    files.iter().filter(|f| f.server == server).find_map(|f| {
        program_in(root, f)?;
        Some(match f.tree {
            Some(_) => ferrum_unpack::listed_bytes(&tree_of(root, f)).unwrap_or(0),
            None => f.size,
        })
    })
}

/// The login `PATH` of this host, without the Windows entries interop appends.
fn login_path() -> std::ffi::OsString {
    std::ffi::OsString::from(crate::loginenv::linux_only_path(&crate::loginenv::path(), &crate::env::automount_root()))
}

/// The host's `go`, and its gopls (on the login `PATH`, or where Go installs programs).
pub fn go_tools() -> (Option<String>, Option<String>) {
    let path = login_path();
    let on_path = |name: &str| ferrum_lsp::resolve_program(name, Some(path.as_os_str()), Path::new("/")).ok();
    let gopls = on_path("gopls").or_else(|| ferrum_lsp::gotool::find("gopls", &|_| None));
    (on_path("go").map(|p| p.display().to_string()), gopls.map(|p| p.display().to_string()))
}

/// One row per server of the catalogue: its program on the login `PATH`, and whether the store
/// holds a copy of it that would be started ([`installed`]). Runs on the store channel's own
/// thread.
pub fn rows(root: Option<&Path>, files: &[StoreFile]) -> Vec<msg::LspStoreRowW> {
    let path = login_path();
    rules::LSP_SERVERS
        .iter()
        .map(|server| {
            let on_path = ferrum_lsp::resolve_program(server, Some(path.as_os_str()), Path::new("/")).ok().map(|p| p.display().to_string());
            let bytes = installed_bytes(root, files, server);
            msg::LspStoreRowW { server: server.to_string(), on_path, installed: bytes.is_some(), bytes: bytes.unwrap_or(0) }
        })
        .collect()
}

/// The language server channels of the connection that were asked to stop what runs from a
/// directory of the store. Dropped (the removal is over, however it ended), it tells them to
/// look for their program again.
struct Stopped(Vec<(crossbeam_channel::Sender<crate::lsp::StoreAsk>, crate::host::Waker)>);

impl Drop for Stopped {
    fn drop(&mut self) {
        for (tx, waker) in &self.0 {
            let _ = tx.send(crate::lsp::StoreAsk::Resume);
            waker();
        }
    }
}

/// Stop the language servers of this connection that run from a program under `dir`, and wait,
/// at most `wait`, until their processes have ended. Runs on the store channel's own thread.
fn stop_running(host: &Host, dir: &Path, wait: Duration) -> Stopped {
    let deadline = std::time::Instant::now() + wait;
    let left = || deadline.saturating_duration_since(std::time::Instant::now());
    let mut asked = Vec::new();
    let mut answers = Vec::new();
    for link in host.lsp_links.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        let (answer, rx) = crossbeam_channel::bounded(1);
        if link.tx.send(crate::lsp::StoreAsk::Stop { dir: dir.to_path_buf(), answer }).is_ok() {
            (link.waker)();
            asked.push((link.tx.clone(), link.waker.clone()));
            answers.push(rx);
        }
    }
    let gone: Vec<_> = answers.iter().filter_map(|rx| rx.recv_timeout(left()).ok()).flatten().collect();
    while gone.iter().any(|g| !g.load(Ordering::SeqCst)) && !left().is_zero() {
        std::thread::sleep(Duration::from_millis(10));
    }
    Stopped(asked)
}

// ---------------------------------------------------------------- the channel

/// The server of the transfer that runs on this connection.
fn running(host: &Host) -> MutexGuard<'_, Option<&'static str>> {
    host.lsp_transfer.lock().unwrap_or_else(|e| e.into_inner())
}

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
            *running(&self.host) = None;
        }
    }

    fn put(&mut self, cx: &Cx, p: msg::LspStorePut) {
        let file = match checked(&p.file) {
            Ok(f) => f,
            Err(why) => return cx.error(p.id, code::INVALID, why),
        };
        let Some(root) = self.root.clone() else { return cx.error(p.id, code::IO, "the host has no home folder") };
        {
            let mut now = running(&self.host);
            if now.is_some() {
                return cx.error(p.id, code::BUSY, "another language server is being sent on this connection");
            }
            *now = Some(file.server);
        }
        match Transfer::begin(&root, file) {
            Ok(t) => self.transfer = Some((p.id, t)),
            Err(why) => {
                *running(&self.host) = None;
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
                let (go, gopls) = go_tools();
                cx.send(msg::LspStoreState { id: q.id, rows: rows(self.root.as_deref(), &files), go, gopls });
            }
            Msg::LspStorePut(p) => self.put(cx, p),
            Msg::LspStoreData(d) => {
                let Some((id, t)) = self.transfer.as_mut().filter(|(id, _)| *id == d.id) else { return };
                let id = *id;
                if let Err(refusal) = t.write(&d.data.0) {
                    self.abandon();
                    let (code, why) = refusal.answer();
                    cx.error(id, code, why);
                }
            }
            Msg::LspStoreCommit(c) => {
                let Some((id, t)) = self.transfer.take_if(|(id, _)| *id == c.id) else { return };
                let done = t.commit();
                *running(&self.host) = None;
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
                    // Whichever channel of the connection receives it.
                    if *running(&self.host) == Some(server) {
                        return Err("it is being sent".to_string());
                    }
                    match &self.root {
                        Some(root) => {
                            // A running program is stopped before its file goes.
                            let _stopped = stop_running(&self.host, &root.join(server), STOP_WAIT);
                            remove(root, server)
                        }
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

    /// A server's file as the component list names it, for this host's platform.
    fn named(server: &str, version: &str) -> String {
        format!("ferrum-lsp-{server}-{version}-{}", host_platform().expect("a platform with language servers"))
    }

    fn wire(server: &str, file: &str, data: &[u8]) -> msg::LspFileW {
        msg::LspFileW { id: id(server), file: file.into(), size: data.len() as u64, sha256: Bytes(sha(data).to_vec()), tree: None }
    }

    fn mode(p: &Path) -> u32 {
        std::fs::symlink_metadata(p).unwrap().mode() & 0o7777
    }

    const DATA: &[u8] = b"#!/bin/sh\nexit 0\n";

    #[test]
    fn only_a_language_server_file_of_this_host_passes_the_checks() {
        let ok = checked(&wire("taplo", &named("taplo", "1.0"), DATA)).unwrap();
        assert_eq!((ok.server, ok.file.as_str(), ok.size), ("taplo", named("taplo", "1.0").as_str(), DATA.len() as u64));
        let other = if host_platform() == Some("linux-x86_64") { "linux-aarch64" } else { "linux-x86_64" };
        let bad = |f: &dyn Fn(&mut msg::LspFileW)| {
            let mut w = wire("taplo", &named("taplo", "1.0"), DATA);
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
            ("an exe", bad(&|w| w.file = format!("{}.exe", named("taplo", "1.0")))),
            ("a name without the server's version", bad(&|w| w.file = "taplo".into())),
            ("another server's name", bad(&|w| w.file = named("ty", "1.0"))),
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
        let f = checked(&wire("taplo", &named("taplo", "1.0"), DATA)).unwrap();
        let mut t = Transfer::begin(&root, f.clone()).unwrap();
        t.write(&DATA[..5]).unwrap();
        t.write(&DATA[5..]).unwrap();
        let at = t.commit().unwrap();
        assert_eq!(at, root.join("taplo").join(&hex(&sha(DATA))[..16]).join(named("taplo", "1.0")));
        assert_eq!(std::fs::read(&at).unwrap(), DATA);
        assert_eq!(mode(&at), 0o500);
        for dir in [root.clone(), root.join("taplo"), at.parent().unwrap().to_path_buf()] {
            assert_eq!(mode(&dir), 0o700, "{}", dir.display());
        }
        assert_eq!(std::fs::read_dir(at.parent().unwrap()).unwrap().count(), 1, "no private file is left");
        assert_eq!(program_in(&root, &f), Some(at.clone()));

        // Other bytes of the same size, one byte too many, too few: nothing is left.
        let g = checked(&wire("ty", &named("ty", "1.0"), DATA)).unwrap();
        let mut t = Transfer::begin(&root, g.clone()).unwrap();
        t.write(b"#!/bin/sh\nexit 1\n").unwrap();
        assert!(t.commit().unwrap_err().contains("checksum"));
        assert!(!root.join("ty").exists());
        let mut t = Transfer::begin(&root, g.clone()).unwrap();
        t.write(DATA).unwrap();
        assert!(matches!(t.write(b"x"), Err(WriteError::TooLarge(_))));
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
        let f = checked(&wire("taplo", &named("taplo", "1.0"), DATA)).unwrap();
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
        let g = checked(&wire("ty", &named("ty", "1.0"), DATA)).unwrap();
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
        let f = checked(&wire("marksman", &named("marksman", "1.0"), DATA)).unwrap();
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

    fn put(root: &Path, f: &StoreFile, data: &[u8]) -> PathBuf {
        let mut t = Transfer::begin(root, f.clone()).unwrap();
        t.write(data).unwrap();
        t.commit().unwrap()
    }

    /// A newer file of a server replaces the older copies: other hash directories go, a link
    /// among them as the link it is, and another server's copies stay.
    #[test]
    fn a_stored_file_replaces_the_servers_older_copies() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("lsp");
        const NEWER: &[u8] = b"#!/bin/sh\nexit 0 # newer\n";
        let old = checked(&wire("taplo", &named("taplo", "1.0"), DATA)).unwrap();
        let new = checked(&wire("taplo", &named("taplo", "1.1"), NEWER)).unwrap();
        let other = checked(&wire("ty", &named("ty", "1.0"), DATA)).unwrap();
        let old_at = put(&root, &old, DATA);
        let other_at = put(&root, &other, DATA);
        assert_eq!(program_in(&root, &old), Some(old_at.clone()));
        let elsewhere = d.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("keep"), b"the user's").unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join("taplo").join("0000000000000000")).unwrap();
        std::fs::write(root.join("taplo").join("stray"), b"x").unwrap();
        let new_at = put(&root, &new, NEWER);
        let left: Vec<_> = std::fs::read_dir(root.join("taplo")).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(left, vec![new_at.parent().unwrap().to_path_buf()], "only the new copy's directory");
        assert!(!old_at.exists());
        assert_eq!(program_in(&root, &old), None, "the older copy is forgotten too");
        assert_eq!(program_in(&root, &new), Some(new_at));
        assert_eq!(std::fs::read(elsewhere.join("keep")).unwrap(), b"the user's", "nothing behind the link was touched");
        assert!(other_at.is_file(), "another server's copy stays");
    }

    /// What a transfer that never ended left behind goes with the next transfer of that server,
    /// whichever copy it was for; a young private file (a transfer that may still run) stays.
    #[test]
    fn leftovers_of_killed_transfers_are_removed_by_the_next_one() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("lsp");
        let f = checked(&wire("taplo", &named("taplo", "1.0"), DATA)).unwrap();
        let aged = |p: &Path, age: Duration| {
            std::fs::write(p, b"half a file").unwrap();
            File::options().write(true).open(p).unwrap().set_modified(SystemTime::now() - age).unwrap();
        };
        let (same, other) = (dir_of(&root, &f), root.join("taplo").join("1111111111111111"));
        std::fs::create_dir_all(&same).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        aged(&same.join(".part-1-0-old"), STALE_PART * 2);
        aged(&other.join(".part-1-1-old"), STALE_PART * 2);
        aged(&other.join(".part-2-0-young"), Duration::from_secs(5));
        // Another server's leftovers are not this transfer's to look at.
        std::fs::create_dir_all(root.join("ty").join("2222222222222222")).unwrap();
        aged(&root.join("ty").join("2222222222222222").join(".part-9-9-old"), STALE_PART * 2);
        let t = Transfer::begin(&root, f.clone()).unwrap();
        assert!(!same.join(".part-1-0-old").exists() && !other.join(".part-1-1-old").exists());
        assert!(other.join(".part-2-0-young").exists(), "a transfer that may still run keeps its file");
        assert!(root.join("ty").join("2222222222222222").join(".part-9-9-old").exists());
        assert_eq!(std::fs::read_dir(&same).unwrap().count(), 1, "only this transfer's own private file");
        drop(t);
        // With no age to wait for, everything private goes and the emptied directories with it.
        remove_stale_parts(&root.join("taplo"), Duration::ZERO);
        assert!(!other.exists());
    }

    /// `.ferrum-server` itself must be the user's own plain private directory: a stored program
    /// below one that others may write, or below a link, is not started and not listed.
    #[test]
    fn the_directory_above_the_store_must_be_private_and_plain() {
        let d = tempfile::tempdir().unwrap();
        let base = d.path().join("base");
        let root = base.join("lsp");
        let f = checked(&wire("taplo", &named("taplo", "1.0"), DATA)).unwrap();
        let at = put(&root, &f, DATA);
        let files = std::slice::from_ref(&f);
        assert_eq!(program_in(&root, &f), Some(at.clone()));
        assert!(installed(Some(&root), files, "taplo") && !installed(Some(&root), files, "ty") && !installed(None, files, "taplo"));
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert_eq!(program_in(&root, &f), None, "writable by the group");
        assert!(!installed(Some(&root), files, "taplo"));
        assert!(remove(&root, "taplo").is_err() && at.is_file(), "nothing is removed below it either");
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(program_in(&root, &f), Some(at.clone()));
        // The same store reached through a link in the place of `.ferrum-server`.
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&base, &link).unwrap();
        assert_eq!(program_in(&link.join("lsp"), &f), None, "a link above the store");
        assert!(remove(&link.join("lsp"), "taplo").is_err() && at.is_file());
    }

    /// The list says "installed" only for a copy that would be started.
    #[test]
    fn only_a_copy_that_passes_the_check_is_listed_as_installed() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("lsp");
        let f = checked(&wire("taplo", &named("taplo", "1.0"), DATA)).unwrap();
        let at = put(&root, &f, DATA);
        let files = std::slice::from_ref(&f);
        assert!(installed(Some(&root), files, "taplo"));
        let chmod = |m: u32| std::fs::set_permissions(&at, std::fs::Permissions::from_mode(m)).unwrap();
        // Same size, other bytes.
        chmod(0o700);
        std::fs::write(&at, b"#!/bin/sh\nexit 1\n").unwrap();
        chmod(0o500);
        assert!(!installed(Some(&root), files, "taplo"));
        chmod(0o700);
        std::fs::write(&at, DATA).unwrap();
        chmod(0o520);
        assert!(!installed(Some(&root), files, "taplo"), "writable by the group");
        chmod(0o500);
        assert!(installed(Some(&root), files, "taplo"));
    }

    /// A failed write is an input/output error with its reason; only bytes past the size are
    /// "too large".
    #[test]
    fn a_write_error_is_not_reported_as_too_large() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("lsp");
        let f = checked(&wire("taplo", &named("taplo", "1.0"), DATA)).unwrap();
        let mut t = Transfer::begin(&root, f.clone()).unwrap();
        // The private file as a handle that cannot be written.
        t.out = Some(File::open(&t.part).unwrap());
        let refusal = t.write(&DATA[..4]).unwrap_err();
        assert!(matches!(&refusal, WriteError::Io(why) if why.starts_with("the file could not be written: ")), "{refusal:?}");
        assert_eq!(refusal.answer().0, code::IO);
        let mut t = Transfer::begin(&root, f).unwrap();
        t.write(DATA).unwrap();
        let (c, why) = t.write(b"x").unwrap_err().answer();
        assert_eq!(c, code::TOO_LARGE);
        assert!(why.contains("more than"), "{why}");
    }
}
