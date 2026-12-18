//! The component store: `<root>/<id>/<version>/<file>`, filled only through an owner-only
//! partial file that is size- and SHA-256-checked before an atomic rename, and read back
//! only through a size + SHA-256 check.
//!
//! `<version>` is Ferrum's, except for a language server: that is kept under the server's own
//! version ([`Entry::store_version`]), so an update of Ferrum that names the same server file
//! finds it installed. Only one copy of a language server is kept: when a file of it has been
//! checked and is in place, the directories of its other versions are removed.
//!
//! A language server of several files (`Entry::tree`) is downloaded as one archive. The archive
//! is size- and SHA-256-checked like every file, then unpacked (`ferrum_unpack`, with its
//! bounds) to `<root>/<id>/<version>/tree`, and it is not kept: what is read back later is the
//! tree, which passes only while the digest of its files equals the entry's ([`verify_tree`]).
//! Only an archive that is to be sent to another computer is kept as the file it is
//! ([`Store::commit_archive`]), next to where its tree would be.

use crate::hash::Sha256;
use crate::manifest::Entry;
use ferrum_platform::private::{create_new_private, ensure_private_dir, sync_dir};
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};

const MISMATCH: &str = "The download did not match the expected checksum. Nothing was installed.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    Mismatch,
    Size { found: u64, expected: u64 },
    /// The archive of a several-file component is not one that may be unpacked.
    Unpack(String),
    Io(String),
}

impl StoreError {
    pub fn message(&self) -> String {
        match self {
            StoreError::Mismatch => MISMATCH.to_string(),
            StoreError::Unpack(why) => format!("The download could not be unpacked: {why}. Nothing was installed."),
            StoreError::Size { found, expected } => {
                format!("The download has the wrong size ({found} bytes, expected {expected}). Nothing was installed.")
            }
            StoreError::Io(m) => format!("Could not store the download: {m}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyError {
    Missing,
    NotAFile,
    Size { found: u64, expected: u64 },
    Mismatch,
    /// This user may not read the file (its permissions): it stays so until someone changes
    /// them, unlike an [`Io`](VerifyError::Io) error, which may pass. A Windows sharing or lock
    /// violation (another program holds the file) is `Io`.
    Denied,
    /// The unpacked files of a several-file component are not the expected ones: why.
    Tree(String),
    Io(String),
}

impl VerifyError {
    pub fn message(&self) -> String {
        match self {
            VerifyError::Tree(why) => format!("The installed files did not match the expected checksum ({why})."),
            VerifyError::Missing => "The file is missing.".to_string(),
            VerifyError::NotAFile => "The path is not a regular file.".to_string(),
            VerifyError::Size { found, expected } => {
                format!("The file has the wrong size ({found} bytes, expected {expected}).")
            }
            VerifyError::Mismatch => MISMATCH.to_string(),
            VerifyError::Denied => "The file cannot be read: permission denied.".to_string(),
            VerifyError::Io(m) => format!("Could not read the file: {m}"),
        }
    }
}

pub struct Store {
    root: PathBuf,
}

/// A download in progress: an owner-only file under `<root>/.partial`, hashed as it is
/// written. Dropping it deletes the file unless it was committed.
pub struct Partial {
    path: PathBuf,
    file: Option<File>,
    hasher: Option<Sha256>,
    written: u64,
    committed: bool,
}

impl Partial {
    pub fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        let f = self.file.as_mut().ok_or_else(|| io::Error::other("partial file is closed"))?;
        f.write_all(chunk)?;
        if let Some(h) = self.hasher.as_mut() {
            h.update(chunk);
        }
        self.written += chunk.len() as u64;
        Ok(())
    }

    pub fn written(&self) -> u64 {
        self.written
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        if !self.committed {
            self.file = None;
            // A read-only partial (set before the rename) cannot be deleted on Windows.
            #[cfg(windows)]
            clear_file_read_only(&self.path);
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn io_err(e: io::Error) -> StoreError {
    StoreError::Io(e.to_string())
}

fn plain_component(s: &str) -> io::Result<()> {
    if s.is_empty() || s == "." || s == ".." || s.contains(['/', '\\', '\0']) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("bad path component {s:?}")));
    }
    Ok(())
}

impl Store {
    pub fn new(root: PathBuf) -> Store {
        Store { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where the file of `e` is kept by the Ferrum of `version` (a language server: under its
    /// own version, whatever `version` is).
    pub fn path_of(&self, e: &Entry, version: &str) -> PathBuf {
        self.root.join(&e.id).join(e.store_version(version)).join(&e.file)
    }

    /// Where the unpacked tree of the several-file component `e` is kept by the Ferrum of
    /// `version`: next to where its archive would be.
    pub fn tree_of(&self, e: &Entry, version: &str) -> PathBuf {
        self.root.join(&e.id).join(e.store_version(version)).join(TREE_DIR)
    }

    pub fn begin(&self) -> io::Result<Partial> {
        ensure_private_dir(&self.root)?;
        let dir = self.root.join(".partial");
        ensure_private_dir(&dir)?;
        let mut last = io::Error::other("no partial name");
        for _ in 0..8 {
            let mut r = [0u8; 8];
            getrandom::fill(&mut r).map_err(|e| io::Error::other(e.to_string()))?;
            let name: String = r.iter().map(|b| format!("{b:02x}")).collect();
            let path = dir.join(name);
            match create_new_private(&path) {
                Ok(file) => {
                    return Ok(Partial { path, file: Some(file), hasher: Some(Sha256::new()), written: 0, committed: false });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last = e,
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }

    /// Check size, then hash, then publish the partial at `path_of(e, version)` by rename.
    /// A target that already verifies is kept and the partial is dropped. With a language
    /// server's file checked and in place, the stored copies of its other versions are removed
    /// ([`Store::remove_other_copies`]).
    ///
    /// The archive of a several-file language server for this platform is unpacked instead
    /// ([`Store::tree_of`] is what is returned) and not kept; one for another platform cannot
    /// run here and is kept as the file it is ([`Store::commit_archive`]).
    pub fn commit(&self, p: Partial, e: &Entry, version: &str) -> Result<PathBuf, StoreError> {
        let lsp = crate::rules::lsp_id(&e.id);
        match (e.tree, lsp) {
            (Some(_), Some((_, platform))) if crate::lsp::this_platform() == Some(platform) => self.commit_tree(p, e, version),
            (Some(_), _) => self.commit_archive(p, e, version),
            // A language server is run from the store: its file is a program.
            (None, _) => self.commit_file(p, e, version, lsp.is_some()),
        }
    }

    /// [`Store::commit`] for the archive of a several-file component that is not unpacked here:
    /// it is kept as a file (to be sent to the computer it is for), and nothing else of the
    /// component is touched.
    pub fn commit_archive(&self, p: Partial, e: &Entry, version: &str) -> Result<PathBuf, StoreError> {
        self.commit_file(p, e, version, false)
    }

    /// Size, then SHA-256, of what was written to the partial.
    fn checked(p: &mut Partial, e: &Entry) -> Result<(), StoreError> {
        if p.written != e.size {
            return Err(StoreError::Size { found: p.written, expected: e.size });
        }
        let digest = p.hasher.take().map(Sha256::finish).unwrap_or([0; 32]);
        if digest != e.sha256 {
            return Err(StoreError::Mismatch);
        }
        let file = p.file.take().ok_or_else(|| StoreError::Io("partial file is closed".into()))?;
        file.sync_all().map_err(io_err)?;
        Ok(())
    }

    /// The directory of `e`'s version, made with the ones above it.
    fn version_dir(&self, e: &Entry, version: &str) -> Result<PathBuf, StoreError> {
        plain_component(&e.id).and_then(|_| plain_component(e.store_version(version))).and_then(|_| plain_component(&e.file)).map_err(io_err)?;
        let dir = self.root.join(&e.id).join(e.store_version(version));
        ensure_private_dir(&self.root).map_err(io_err)?;
        ensure_private_dir(&self.root.join(&e.id)).map_err(io_err)?;
        ensure_private_dir(&dir).map_err(io_err)?;
        Ok(dir)
    }

    fn commit_file(&self, mut p: Partial, e: &Entry, version: &str, program: bool) -> Result<PathBuf, StoreError> {
        Self::checked(&mut p, e)?;
        let dir = self.version_dir(e, version)?;
        make_read_only(&p.path, program).map_err(io_err)?;
        let target = self.path_of(e, version);

        if read_verified(&target, e).is_ok() {
            if program {
                make_read_only(&target, true).map_err(io_err)?;
                self.remove_other_copies(e, version);
            }
            return Ok(target);
        }
        replace_file(&p.path, &target).map_err(io_err)?;
        p.committed = true;
        sync_dir(&dir);
        if program {
            self.remove_other_copies(e, version);
        }
        Ok(target)
    }

    /// The archive in the partial passed its size and SHA-256: unpack it next to where the tree
    /// goes and move the tree into place only when every file is written and the digest of the
    /// files is the entry's. A tree that is in place and verifies is kept. The archive goes with
    /// the partial. Whatever fails, no tree of this download is left.
    fn commit_tree(&self, mut p: Partial, e: &Entry, version: &str) -> Result<PathBuf, StoreError> {
        Self::checked(&mut p, e)?;
        let (Some(digest), Some(program)) = (e.tree, e.tree_program()) else { return Err(StoreError::Io(format!("{} is not a component of several files", e.id))) };
        self.version_dir(e, version)?;
        let target = self.tree_of(e, version);
        if verify_tree(&target, e).is_ok() {
            self.remove_other_copies(e, version);
            return Ok(target);
        }
        ferrum_unpack::remove_stale(&target, STALE_UNPACK);
        let archive = ferrum_platform::private::open_private_read(&p.path).map_err(io_err)?;
        ferrum_unpack::unpack::<Sha256>(archive, &target, &[program], Some(&digest), &ferrum_unpack::LIMITS).map_err(|err| match err {
            ferrum_unpack::Error::Refused(why) => StoreError::Unpack(why),
            ferrum_unpack::Error::Io(why) => StoreError::Io(why),
        })?;
        self.remove_other_copies(e, version);
        Ok(target)
    }

    /// Remove the stored copies of the language server `e` other than the one `path_of(e,
    /// version)` names: older versions of the server, and copies kept under a version of
    /// Ferrum. Called once that one has passed its check, never before. Returns how many
    /// directories went; one that cannot be removed (on Windows: its program is running) stays
    /// and is listed by [`Store::other_versions`].
    pub fn remove_other_copies(&self, e: &Entry, version: &str) -> usize {
        if crate::rules::lsp_id(&e.id).is_none() {
            return 0;
        }
        let kept = e.store_version(version);
        let mut gone = 0;
        for v in self.versions_of(&e.id).into_iter().filter(|v| v != kept) {
            match self.remove(&e.id, &v) {
                Ok(()) => gone += 1,
                Err(err) => log::warn!("an older copy of {} ({v}) was not removed: {err}", e.id),
            }
        }
        gone
    }

    /// The versions `id` is stored under: the plain directories of `<root>/<id>` whose name has
    /// the shape of a version (a language server's own version included). Empty for anything
    /// that is not a component id, and under a root that is a link.
    pub fn versions_of(&self, id: &str) -> Vec<String> {
        let mut out = Vec::new();
        if !crate::manifest::is_id(id) || !self.root_is_plain() {
            return out;
        }
        let dir = self.root.join(id);
        if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            return out;
        }
        let lsp = crate::rules::lsp_id(id).is_some();
        let Ok(vs) = std::fs::read_dir(&dir) else { return out };
        for v in vs.flatten() {
            let vn = v.file_name().to_string_lossy().into_owned();
            let shaped = is_version(&vn) || (lsp && crate::rules::lsp_version(&vn));
            if shaped && plain_component(&vn).is_ok() && v.file_type().is_ok_and(|t| t.is_dir()) {
                out.push(vn);
            }
        }
        out
    }

    /// The root is a plain directory (never a link): anything under a symlinked root could be
    /// somebody else's data, so nothing is listed from it and nothing is removed.
    fn root_is_plain(&self) -> bool {
        std::fs::symlink_metadata(&self.root).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
    }

    pub fn remove(&self, id: &str, version: &str) -> io::Result<()> {
        plain_component(id)?;
        plain_component(version)?;
        match std::fs::symlink_metadata(&self.root) {
            Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a plain directory", self.root.display())));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        }
        // `<root>/<id>` and the version directory are never followed when they are links: a
        // link there could point anywhere, and `remove_dir_all` would delete what it points at.
        let idir = self.root.join(id);
        match std::fs::symlink_metadata(&idir) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a plain directory", idir.display()))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        }
        let vdir = idir.join(version);
        match std::fs::symlink_metadata(&vdir) {
            Ok(m) if m.is_dir() => {
                clear_read_only(&vdir);
                std::fs::remove_dir_all(&vdir)?;
            }
            Ok(m) if m.file_type().is_symlink() => {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is a link", vdir.display())));
            }
            Ok(_) => std::fs::remove_file(&vdir)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let _ = std::fs::remove_dir(&idir);
        Ok(())
    }

    /// `(id, version, bytes)` of every stored copy this Ferrum (`version`, with the component
    /// list `entries`) does not use: for a language server every version but the one its entry
    /// names (all of them when the list has no entry for it), for every other component every
    /// version but `version`. Only what this store could have written is listed: the first
    /// level must be a component id (`manifest::is_id`) and a plain directory, the second a
    /// plain directory whose name has the shape of a version (see [`is_version`];
    /// [`Store::versions_of`]). Anything else under the root is somebody else's data and is
    /// never listed, so it can never be removed.
    pub fn other_versions(&self, version: &str, entries: &[Entry]) -> Vec<(String, String, u64)> {
        let mut out = Vec::new();
        if !self.root_is_plain() {
            return out;
        }
        let Ok(ids) = std::fs::read_dir(&self.root) else { return out };
        for id in ids.flatten() {
            let idn = id.file_name().to_string_lossy().into_owned();
            let current = if crate::rules::lsp_id(&idn).is_some() { entries.iter().find(|e| e.id == idn).map(|e| e.store_version(version)) } else { Some(version) };
            for vn in self.versions_of(&idn) {
                if Some(vn.as_str()) != current {
                    let bytes = dir_bytes(&id.path().join(&vn));
                    out.push((idn.clone(), vn, bytes));
                }
            }
        }
        out
    }
}

/// The directory of a several-file component's unpacked tree, in its version's directory.
pub const TREE_DIR: &str = "tree";

/// What an unpacking that never ended left behind is deleted when it is older than this.
const STALE_UNPACK: std::time::Duration = std::time::Duration::from_secs(3600);

/// Is the tree at `dir` the unpacked tree of the several-file component `e`: every file and
/// directory of it and nothing else, each file with its size and SHA-256, its program one its
/// owner may run, nothing that others may write (`ferrum_unpack::verify`)? Everything is read.
/// Returns what the tree looked like, to notice a later change without reading it again
/// (`ferrum_unpack::stamp`).
pub fn verify_tree(dir: &Path, e: &Entry) -> Result<ferrum_unpack::TreeStamp, VerifyError> {
    let (Some(digest), Some(program)) = (e.tree, e.tree_program()) else { return Err(VerifyError::Tree("the component is not one of several files".into())) };
    ferrum_unpack::verify::<Sha256>(dir, &digest, &[program], &ferrum_unpack::LIMITS).map_err(|err| match err {
        ferrum_unpack::TreeError::Missing => VerifyError::Missing,
        ferrum_unpack::TreeError::Mismatch(why) => VerifyError::Tree(why),
        ferrum_unpack::TreeError::Io(why) => VerifyError::Io(why),
    })
}

/// The shape of a version directory name: dot-separated decimal numbers (`0.1.0`), optionally
/// followed by `-` and a pre-release suffix of letters, digits, `.` and `-` (`0.2.0-rc.1`).
pub fn is_version(s: &str) -> bool {
    let (core, pre) = match s.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (s, None),
    };
    let numeric = !core.is_empty() && core.split('.').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    let suffix = pre.is_none_or(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'));
    numeric && suffix
}

fn dir_bytes(dir: &Path) -> u64 {
    let mut n = 0;
    if let Ok(rd) = std::fs::read_dir(dir) {
        for f in rd.flatten() {
            if let Ok(m) = f.metadata() {
                n += if m.is_dir() { dir_bytes(&f.path()) } else { m.len() };
            }
        }
    }
    n
}

/// Nobody may write the file; only its owner may read it and, when it is a `program`, run it.
#[cfg(unix)]
fn make_read_only(path: &Path, program: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(if program { 0o500 } else { 0o400 }))
}

#[cfg(windows)]
fn make_read_only(path: &Path, _program: bool) -> io::Result<()> {
    let mut p = std::fs::metadata(path)?.permissions();
    p.set_readonly(true);
    std::fs::set_permissions(path, p)
}

#[cfg(windows)]
fn clear_file_read_only(path: &Path) {
    if let Ok(m) = std::fs::metadata(path) {
        let mut perm = m.permissions();
        if perm.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            let _ = std::fs::set_permissions(path, perm);
        }
    }
}

/// Windows cannot delete a read-only file (or a tree of them); clear the attribute first.
#[cfg(windows)]
fn clear_read_only(path: &Path) {
    if let Ok(rd) = std::fs::read_dir(path) {
        for f in rd.flatten() {
            let p = f.path();
            if f.file_type().is_ok_and(|t| t.is_dir()) {
                clear_read_only(&p);
            } else {
                clear_file_read_only(&p);
            }
        }
    }
}

#[cfg(unix)]
fn clear_read_only(_path: &Path) {}

/// Rename `from` over `to`. Unix replaces atomically. Windows cannot rename onto a read-only
/// file, so the old file is removed first, only now that the new one is complete.
fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    // Windows: remove-then-rename, so not atomic; a failed rename leaves no file.
    #[cfg(windows)]
    if let Ok(m) = std::fs::symlink_metadata(to) {
        if m.is_dir() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "target is a directory"));
        }
        let mut perm = m.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        let _ = std::fs::set_permissions(to, perm);
        std::fs::remove_file(to)?;
    }
    std::fs::rename(from, to)
}

fn verify_handle(mut f: File, e: &Entry, keep: Option<&mut Vec<u8>>) -> Result<File, VerifyError> {
    let io = |e: io::Error| VerifyError::Io(e.to_string());
    let len = f.metadata().map_err(io)?.len();
    if len != e.size {
        return Err(VerifyError::Size { found: len, expected: e.size });
    }
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    let mut keep = keep;
    // At most size + 1 bytes, so a file that grows while read is caught.
    let mut r = (&mut f).take(e.size.saturating_add(1));
    loop {
        let n = r.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        if let Some(k) = keep.as_deref_mut() {
            k.extend_from_slice(&buf[..n]);
        }
        total += n as u64;
    }
    if total != e.size {
        return Err(VerifyError::Size { found: total, expected: e.size });
    }
    if h.finish() != e.sha256 {
        return Err(VerifyError::Mismatch);
    }
    f.rewind().map_err(io)?;
    Ok(f)
}

#[cfg(unix)]
fn open_for_verify(path: &Path) -> io::Result<File> {
    ferrum_platform::private::open_private_read(path)
}

#[cfg(windows)]
fn open_for_verify(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    // Shared for reading only: nobody can write, replace or delete the file while the handle
    // lives. A reparse point is opened as itself and refused below, never followed.
    let f = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let m = f.metadata()?;
    if m.file_type().is_symlink() || !m.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    Ok(f)
}

fn open_checked(path: &Path) -> Result<File, VerifyError> {
    match std::fs::symlink_metadata(path) {
        // A folder, a link (never followed) or any other non-regular file is a refusal, never an
        // error that may pass.
        Ok(m) if !m.is_file() => return Err(VerifyError::NotAFile),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(VerifyError::Missing),
        // The folder holding the file cannot be searched: the same refusal as for the file.
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied && !(cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33))) => return Err(VerifyError::Denied),
        Err(e) => return Err(VerifyError::Io(e.to_string())),
    }
    open_for_verify(path).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => VerifyError::Missing,
        io::ErrorKind::InvalidInput => VerifyError::NotAFile,
        // Windows: a sharing (32) or lock (33) violation passes when the other program lets go.
        io::ErrorKind::PermissionDenied if !(cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33))) => VerifyError::Denied,
        _ => VerifyError::Io(e.to_string()),
    })
}

/// The whole file, only if its size and SHA-256 equal `e`'s.
pub fn read_verified(path: &Path, e: &Entry) -> Result<Vec<u8>, VerifyError> {
    let f = open_checked(path)?;
    let mut bytes = Vec::with_capacity(e.size.min(1 << 30) as usize);
    verify_handle(f, e, Some(&mut bytes))?;
    Ok(bytes)
}

/// A handle at offset 0 to a file that was hashed through this same handle (on Windows it is
/// also locked against writes and deletion for as long as it lives).
pub fn open_verified(path: &Path, e: &Entry) -> Result<File, VerifyError> {
    verify_handle(open_checked(path)?, e, None)
}
