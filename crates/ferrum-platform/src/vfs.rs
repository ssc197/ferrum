//! The file-system seam of the save pipeline.
//!
//! Everything a document's save, load and file operations do to the file system goes
//! through [`Vfs`]: the production implementation ([`OsFs`]) is the operating system; the
//! test implementation ([`mem::MemFs`]) is an in-memory, deterministic file system with
//! identities (inodes), hard links, symbolic links, read-only files and folders, a logical
//! clock, injectable failures, and a hook that runs before every operation (so a test can
//! let "another program" act between any two steps of a save).
//!
//! The decisions (what to check, when to refuse, what stamp to adopt) stay in the callers;
//! this module only performs single operations.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Symlink,
    Other,
}

/// What a stat reports (of a path, or of an open handle).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Meta {
    /// (device, inode) / (volume, file index) where the platform reports one.
    pub id: Option<(u64, u64)>,
    pub len: u64,
    pub mtime: Option<SystemTime>,
    pub kind: Kind,
    /// No write permission bit at all.
    pub readonly: bool,
    pub nlink: u64,
    /// Unix permission bits (0 elsewhere).
    pub mode: u32,
    /// Unix (uid, gid) (0 elsewhere).
    pub owner: (u32, u32),
}

impl Meta {
    pub fn of(m: &std::fs::Metadata) -> Meta {
        let ft = m.file_type();
        let kind = if ft.is_symlink() {
            Kind::Symlink
        } else if ft.is_dir() {
            Kind::Dir
        } else if ft.is_file() {
            Kind::File
        } else {
            Kind::Other
        };
        #[cfg(unix)]
        let (id, nlink, mode, owner) = {
            use std::os::unix::fs::MetadataExt;
            (Some((m.dev(), m.ino())), m.nlink(), m.mode() & 0o7777, (m.uid(), m.gid()))
        };
        #[cfg(not(unix))]
        let (id, nlink, mode, owner) = (None, 1, 0, (0, 0));
        Meta { id, len: m.len(), mtime: m.modified().ok(), kind, readonly: m.permissions().readonly(), nlink, mode, owner }
    }
    pub fn is_file(&self) -> bool {
        self.kind == Kind::File
    }
    pub fn is_dir(&self) -> bool {
        self.kind == Kind::Dir
    }
}

/// Why the atomic replace failed (see `fsx::ReplaceError`).
pub use crate::fsx::ReplaceError;

/// A handle on a folder, held while a file in it is being made: the names inside stay
/// reachable through it even if the folder is renamed or moved meanwhile (a save's temp
/// file is removed from wherever its folder went).
pub trait VDir: Send + Sync {
    /// Remove the file `name` of this folder (wherever the folder is now).
    fn remove_file(&self, name: &std::ffi::OsStr) -> io::Result<()>;
}

/// An open file.
pub trait VFile: io::Write + Send {
    /// The stat of THIS open file (not of whatever its path names now).
    fn meta(&self) -> io::Result<Meta>;
    /// fsync (file systems that do not support it are not an error).
    fn sync(&mut self) -> io::Result<()>;
    fn set_len(&mut self, len: u64) -> io::Result<()>;
    /// Give this (new) file the owner and the exact mode of `like`. `Ok(false)`: the owner
    /// cannot be restored (a rename would hand the file to us).
    fn adopt_owner_and_mode(&mut self, like: &Meta) -> io::Result<bool>;
}

pub trait Vfs: Send + Sync {
    /// Stat, following links.
    fn metadata(&self, p: &Path) -> io::Result<Meta>;
    fn symlink_metadata(&self, p: &Path) -> io::Result<Meta>;
    fn read_link(&self, p: &Path) -> io::Result<PathBuf>;
    /// Create a new file (fails with `AlreadyExists` when the name is taken). `mode`: Unix
    /// permission bits (never more than the original's).
    fn create_new(&self, p: &Path, mode: Option<u32>) -> io::Result<Box<dyn VFile>>;
    /// Open an existing file for writing WITHOUT truncating it.
    fn open_write(&self, p: &Path) -> io::Result<Box<dyn VFile>>;
    /// The whole file (regular files only, bounded), with the stat of the opened handle
    /// right before and right after the read.
    fn read_stamped(&self, p: &Path, max: u64) -> io::Result<(Vec<u8>, Meta, Meta)>;
    /// Grant ourselves write access (`writable`), or put the mode of `like` back.
    fn set_writable(&self, p: &Path, writable: bool, like: &Meta) -> io::Result<()>;
    /// Atomically put `tmp` in place of `target` (replacing it).
    fn replace(&self, tmp: &Path, target: &Path) -> Result<(), ReplaceError>;
    /// The platform's own no-replace rename; `Unsupported` where there is none.
    fn rename_noreplace_native(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// `link(2)`; `Unsupported` / `PermissionDenied` where the file system has no hard links.
    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn remove_file(&self, p: &Path) -> io::Result<()>;
    /// A handle on the folder `dir` ([`VDir`]); `Unsupported` where there is none (the
    /// caller then removes by path).
    fn open_dir(&self, dir: &Path) -> io::Result<Box<dyn VDir>> {
        let _ = dir;
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    fn create_dir_all(&self, p: &Path) -> io::Result<()>;
    /// Remove a file, or a folder with everything below it.
    fn remove_all(&self, p: &Path) -> io::Result<()>;
    fn sync_dir(&self, p: &Path);
    /// Copy the bytes of `from` into the open file `to` (the last-resort no-replace rename).
    fn copy_into(&self, from: &Path, to: &mut dyn VFile) -> io::Result<()>;

    /// Rename `from` to `to` WITHOUT replacing an existing `to` (`AlreadyExists` then):
    /// the native call; where it is not supported `link` + `unlink`; where the file system
    /// has no hard links either (FAT / exFAT, some network and FUSE mounts): create `to`
    /// exclusively, copy, sync, remove `from` — never replacing, though not atomic (a crash
    /// in the middle leaves a partial `to` and the complete `from`).
    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()> {
        use io::ErrorKind as K;
        match self.rename_noreplace_native(from, to) {
            Err(e) if e.kind() == K::Unsupported => {}
            r => return r,
        }
        match self.hard_link(from, to) {
            Ok(()) => {
                if let Err(e) = self.remove_file(from) {
                    log::debug!("rename_noreplace: {} stays as a second name: {e}", from.display());
                }
                return Ok(());
            }
            Err(e) if e.kind() == K::AlreadyExists => return Err(e),
            Err(e) if matches!(e.kind(), K::Unsupported | K::PermissionDenied) || no_links_errno(&e) => {}
            Err(e) => return Err(e),
        }
        let like = self.metadata(from)?;
        let mut f = self.create_new(to, (like.mode != 0).then_some(like.mode))?;
        let r = self.copy_into(from, f.as_mut()).and_then(|()| f.sync());
        drop(f);
        match r {
            Ok(()) => {
                if let Err(e) = self.remove_file(from) {
                    log::debug!("rename_noreplace: {} stays (copied): {e}", from.display());
                }
                Ok(())
            }
            Err(e) => {
                // We created `to` ourselves (exclusively): removing it replaces nothing.
                let _ = self.remove_file(to);
                Err(e)
            }
        }
    }
}

/// `link(2)` errors that mean "this file system has no hard links".
fn no_links_errno(e: &io::Error) -> bool {
    #[cfg(unix)]
    {
        matches!(e.raw_os_error(), Some(libc::EPERM | libc::ENOTSUP | libc::ENOSYS | libc::EMLINK | libc::EXDEV))
    }
    #[cfg(not(unix))]
    {
        let _ = e;
        false
    }
}

/// The operating system.
pub struct OsFs;

/// The production file system.
pub fn os() -> Arc<dyn Vfs> {
    static OS: std::sync::OnceLock<Arc<dyn Vfs>> = std::sync::OnceLock::new();
    OS.get_or_init(|| Arc::new(OsFs)).clone()
}

struct OsFile(std::fs::File);

impl io::Write for OsFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl VFile for OsFile {
    fn meta(&self) -> io::Result<Meta> {
        self.0.metadata().map(|m| Meta::of(&m))
    }
    fn sync(&mut self) -> io::Result<()> {
        match self.0.sync_all() {
            Err(e) if matches!(e.kind(), io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput) => Ok(()),
            r => r,
        }
    }
    fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.0.set_len(len)
    }
    fn adopt_owner_and_mode(&mut self, like: &Meta) -> io::Result<bool> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let mine = self.0.metadata()?;
            if (mine.uid(), mine.gid()) != like.owner && std::os::unix::fs::fchown(&self.0, Some(like.owner.0), Some(like.owner.1)).is_err() {
                return Ok(false);
            }
            // Exact original mode (umask-independent; chown may have cleared setuid).
            self.0.set_permissions(std::fs::Permissions::from_mode(like.mode & 0o7777))?;
            Ok(true)
        }
        // Windows: ReplaceFileW carries the target's attributes (read-only included) and ACL
        // over; nothing to copy onto the temp file.
        #[cfg(not(unix))]
        {
            let _ = like;
            Ok(true)
        }
    }
}

impl Vfs for OsFs {
    fn metadata(&self, p: &Path) -> io::Result<Meta> {
        let m = std::fs::metadata(p)?;
        #[allow(unused_mut)]
        let mut meta = Meta::of(&m);
        // Windows: the link count comes from the handle; unreadable counts as "linked" (a
        // save then writes in place, the safe choice).
        #[cfg(windows)]
        {
            meta.nlink = crate::fsid::link_count(p).unwrap_or(2);
        }
        Ok(meta)
    }
    fn symlink_metadata(&self, p: &Path) -> io::Result<Meta> {
        std::fs::symlink_metadata(p).map(|m| Meta::of(&m))
    }
    fn read_link(&self, p: &Path) -> io::Result<PathBuf> {
        std::fs::read_link(p)
    }
    fn create_new(&self, p: &Path, mode: Option<u32>) -> io::Result<Box<dyn VFile>> {
        let mut oo = std::fs::OpenOptions::new();
        oo.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Never more permissive than the original (umask can only remove bits).
            oo.mode(mode.unwrap_or(0o666) & 0o777);
        }
        #[cfg(not(unix))]
        let _ = mode;
        Ok(Box::new(OsFile(oo.open(p)?)))
    }
    fn open_write(&self, p: &Path) -> io::Result<Box<dyn VFile>> {
        Ok(Box::new(OsFile(std::fs::OpenOptions::new().write(true).open(p)?)))
    }
    fn read_stamped(&self, p: &Path, max: u64) -> io::Result<(Vec<u8>, Meta, Meta)> {
        use io::Read;
        let f = crate::fsx::open_read(p, false)?;
        let before = f.metadata()?;
        if !before.is_file() {
            return Err(io::Error::other("not a regular file"));
        }
        let mut out = Vec::with_capacity(before.len().min(max) as usize);
        (&f).take(max.saturating_add(1)).read_to_end(&mut out)?;
        let after = f.metadata()?;
        Ok((out, Meta::of(&before), Meta::of(&after)))
    }
    fn set_writable(&self, p: &Path, writable: bool, like: &Meta) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if writable { like.mode | 0o200 } else { like.mode };
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode & 0o7777))
        }
        #[cfg(not(unix))]
        {
            let _ = like;
            let mut perm = std::fs::metadata(p)?.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(!writable);
            std::fs::set_permissions(p, perm)
        }
    }
    fn replace(&self, tmp: &Path, target: &Path) -> Result<(), ReplaceError> {
        crate::fsx::replace(tmp, target)
    }
    fn rename_noreplace_native(&self, from: &Path, to: &Path) -> io::Result<()> {
        crate::fsx::rename_noreplace_native(from, to)
    }
    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()> {
        std::fs::hard_link(from, to)
    }
    fn remove_file(&self, p: &Path) -> io::Result<()> {
        std::fs::remove_file(p)
    }
    fn open_dir(&self, dir: &Path) -> io::Result<Box<dyn VDir>> {
        os_dir::open(dir).map(|d| Box::new(d) as Box<dyn VDir>)
    }
    fn create_dir_all(&self, p: &Path) -> io::Result<()> {
        std::fs::create_dir_all(p)
    }
    fn remove_all(&self, p: &Path) -> io::Result<()> {
        if std::fs::symlink_metadata(p)?.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) }
    }
    fn sync_dir(&self, p: &Path) {
        #[cfg(unix)]
        if let Ok(d) = std::fs::File::open(p) {
            d.sync_all().ok();
        }
        #[cfg(not(unix))]
        let _ = p;
    }
    fn copy_into(&self, from: &Path, to: &mut dyn VFile) -> io::Result<()> {
        let mut src = std::fs::File::open(from)?;
        io::copy(&mut src, to).map(|_| ())
    }
}

/// [`VDir`] of the real file system: Unix `unlinkat` on the folder's descriptor; Windows:
/// the folder's current path from its handle (`GetFinalPathNameByHandleW`), then the name.
mod os_dir {
    use super::*;

    pub struct OsDir(std::fs::File);

    #[cfg(unix)]
    pub fn open(dir: &Path) -> io::Result<OsDir> {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC).open(dir).map(OsDir)
    }

    #[cfg(unix)]
    impl VDir for OsDir {
        fn remove_file(&self, name: &std::ffi::OsStr) -> io::Result<()> {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::io::AsRawFd;
            let c = std::ffi::CString::new(name.as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            // SAFETY: a valid directory descriptor (owned by `self.0`) and a NUL-terminated
            // name that outlives the call.
            let r = unsafe { libc::unlinkat(self.0.as_raw_fd(), c.as_ptr(), 0) };
            if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
        }
    }

    #[cfg(windows)]
    pub fn open(dir: &Path) -> io::Result<OsDir> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem as fs;
        // Shared for read, write and delete: holding it never stops anyone renaming the folder.
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(fs::FILE_SHARE_READ | fs::FILE_SHARE_WRITE | fs::FILE_SHARE_DELETE)
            .custom_flags(fs::FILE_FLAG_BACKUP_SEMANTICS)
            .open(dir)
            .map(OsDir)
    }

    #[cfg(windows)]
    impl VDir for OsDir {
        fn remove_file(&self, name: &std::ffi::OsStr) -> io::Result<()> {
            use std::os::windows::ffi::OsStringExt;
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem as fs;
            let mut buf = vec![0u16; 1024];
            loop {
                // SAFETY: a valid handle owned by `self.0`; `buf` is writable for its length.
                let n = unsafe { fs::GetFinalPathNameByHandleW(self.0.as_raw_handle() as _, buf.as_mut_ptr(), buf.len() as u32, 0) } as usize;
                if n == 0 {
                    return Err(io::Error::last_os_error());
                }
                if n < buf.len() {
                    buf.truncate(n);
                    break;
                }
                buf.resize(n + 1, 0);
            }
            let dir = PathBuf::from(std::ffi::OsString::from_wide(&buf));
            std::fs::remove_file(dir.join(name))
        }
    }

    #[cfg(not(any(unix, windows)))]
    pub fn open(_dir: &Path) -> io::Result<OsDir> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    #[cfg(not(any(unix, windows)))]
    impl VDir for OsDir {
        fn remove_file(&self, _name: &std::ffi::OsStr) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
    }
}

pub mod mem {

    //! An in-memory, deterministic [`Vfs`] for tests (see the module docs above).
    use super::*;
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::sync::Mutex;
    use std::time::Duration;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum OpKind {
        Stat,
        Lstat,
        ReadLink,
        Read,
        CreateNew,
        OpenWrite,
        Write,
        Sync,
        SetLen,
        Chmod,
        Replace,
        RenameNoReplace,
        HardLink,
        Remove,
        Mkdir,
        SyncDir,
    }

    /// One operation about to be performed through the [`Vfs`] interface.
    #[derive(Clone, Debug)]
    pub struct Op {
        pub kind: OpKind,
        pub path: PathBuf,
        pub to: Option<PathBuf>,
    }

    /// What the hook decides about an operation.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Verdict {
        Go,
        Fail(io::ErrorKind),
        /// The process "dies" here: this and every later operation fails and changes nothing.
        Crash,
    }

    pub type Hook = Box<dyn FnMut(&MemFs, &Op) -> Verdict + Send>;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum ChangeKind {
        Create,
        /// Rename over an existing file.
        Replace,
        /// Bytes written into an existing file.
        Rewrite,
        Remove,
        /// Rename to a free name.
        Rename,
    }

    /// One change of the name space or of a file's bytes (the audit log of invariant (c)).
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Change {
        pub kind: ChangeKind,
        /// The name changed (for a rename: the destination).
        pub path: PathBuf,
        /// For a rename / replace: the source name.
        pub from: Option<PathBuf>,
        /// The file now at `path` (0 for a removal).
        pub ino: u64,
        /// The file that was at `path` before (replace / remove / rewrite).
        pub was: Option<u64>,
        /// Done through the [`Vfs`] interface (the application), not by `ext_*`.
        pub app: bool,
        /// The bytes that were there before (a replace or an in-place rewrite by the
        /// application): what the audit of "never replaces text the user did not see" reads.
        pub old: Option<Vec<u8>>,
        /// The bytes the application put there (a rename into place: the moved file's bytes
        /// at that moment).
        pub new: Option<Vec<u8>>,
    }

    #[derive(Clone, Debug)]
    struct Node {
        data: Vec<u8>,
        mtime: u64,
        nlink: u64,
        readonly: bool,
    }

    #[derive(Clone, Debug)]
    enum Name {
        File(u64),
        Link(PathBuf),
    }

    #[derive(Default)]
    struct State {
        nodes: HashMap<u64, Node>,
        names: BTreeMap<PathBuf, Name>,
        dirs: BTreeSet<PathBuf>,
        /// Folders in which no name can be created, removed or renamed.
        ro_dirs: BTreeSet<PathBuf>,
        next_ino: u64,
        tick: u64,
        crashed: bool,
        full: bool,
        no_native_noreplace: bool,
        no_hard_links: bool,
        log: Vec<Change>,
        ops: u64,
    }

    struct Shared {
        st: Mutex<State>,
        hook: Mutex<Option<Hook>>,
    }

    #[derive(Clone)]
    pub struct MemFs(Arc<Shared>);

    fn nf() -> io::Error {
        io::Error::from(io::ErrorKind::NotFound)
    }
    fn denied() -> io::Error {
        io::Error::from(io::ErrorKind::PermissionDenied)
    }

    impl Default for MemFs {
        fn default() -> Self {
            MemFs::new()
        }
    }

    impl State {
        fn stamp(&mut self) -> u64 {
            self.tick += 1;
            self.tick
        }
        fn resolve(&self, p: &Path) -> PathBuf {
            let mut p = p.to_path_buf();
            for _ in 0..40 {
                match self.names.get(&p) {
                    Some(Name::Link(t)) => p = if t.is_absolute() { t.clone() } else { p.parent().unwrap_or(Path::new("")).join(t) },
                    _ => break,
                }
            }
            p
        }
        fn ino(&self, p: &Path) -> Option<u64> {
            match self.names.get(&self.resolve(p)) {
                Some(Name::File(i)) => Some(*i),
                _ => None,
            }
        }
        fn meta_of(&self, ino: u64) -> io::Result<Meta> {
            let n = self.nodes.get(&ino).ok_or_else(nf)?;
            Ok(Meta {
                id: Some((1, ino)),
                len: n.data.len() as u64,
                mtime: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(n.mtime)),
                kind: Kind::File,
                readonly: n.readonly,
                nlink: n.nlink,
                mode: if n.readonly { 0o444 } else { 0o644 },
                owner: (1000, 1000),
            })
        }
        fn dir_meta(&self) -> Meta {
            Meta { id: None, len: 0, mtime: None, kind: Kind::Dir, readonly: false, nlink: 1, mode: 0o755, owner: (1000, 1000) }
        }
        fn parent_ok(&self, p: &Path, write: bool) -> io::Result<()> {
            let par = p.parent().unwrap_or(Path::new("/"));
            if !self.dirs.contains(par) {
                return Err(nf());
            }
            if write && self.ro_dirs.contains(par) {
                return Err(denied());
            }
            Ok(())
        }
        fn unlink(&mut self, ino: u64) {
            if let Some(n) = self.nodes.get_mut(&ino) {
                n.nlink = n.nlink.saturating_sub(1);
            }
        }
        fn new_file(&mut self, data: Vec<u8>) -> u64 {
            self.next_ino += 1;
            let ino = self.next_ino;
            let mtime = self.stamp();
            self.nodes.insert(ino, Node { data, mtime, nlink: 1, readonly: false });
            ino
        }
        fn rename(&mut self, from: &Path, to: &Path, noreplace: bool, app: bool) -> io::Result<()> {
            if self.dirs.contains(from) {
                // A folder: every name below it moves.
                if self.dirs.contains(to) || self.names.contains_key(to) {
                    return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                }
                self.parent_ok(to, true)?;
                let moved: Vec<PathBuf> = self.names.keys().filter(|k| k.starts_with(from)).cloned().collect();
                for k in moved {
                    if let (Some(v), Ok(rel)) = (self.names.remove(&k), k.strip_prefix(from)) {
                        self.names.insert(to.join(rel), v);
                    }
                }
                let dirs: Vec<PathBuf> = self.dirs.iter().filter(|k| k.starts_with(from)).cloned().collect();
                for k in dirs {
                    self.dirs.remove(&k);
                    if let Ok(rel) = k.strip_prefix(from) {
                        self.dirs.insert(if rel.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rel) });
                    }
                }
                self.log.push(Change { kind: ChangeKind::Rename, path: to.to_path_buf(), from: Some(from.to_path_buf()), ino: 0, was: None, app, old: None, new: None });
                return Ok(());
            }
            let Some(src) = self.names.get(from).cloned() else { return Err(nf()) };
            self.parent_ok(from, true)?;
            self.parent_ok(to, true)?;
            if self.dirs.contains(to) {
                return Err(io::Error::other("is a directory"));
            }
            let was = match self.names.get(to) {
                Some(_) if noreplace => return Err(io::Error::from(io::ErrorKind::AlreadyExists)),
                Some(Name::File(i)) => Some(*i),
                Some(Name::Link(_)) => Some(0),
                None => None,
            };
            if let Some(w) = was {
                self.unlink(w);
            }
            self.names.remove(from);
            let ino = if let Name::File(i) = &src { *i } else { 0 };
            self.names.insert(to.to_path_buf(), src);
            let old = was.filter(|_| app).and_then(|w| self.nodes.get(&w)).map(|n| n.data.clone());
            let new = Some(ino).filter(|i| app && *i != 0).and_then(|i| self.nodes.get(&i)).map(|n| n.data.clone());
            self.log.push(Change { kind: if was.is_some() { ChangeKind::Replace } else { ChangeKind::Rename }, path: to.to_path_buf(), from: Some(from.to_path_buf()), ino, was, app, old, new });
            Ok(())
        }
    }

    impl MemFs {
        pub fn new() -> MemFs {
            let mut st = State::default();
            st.dirs.insert(PathBuf::from("/"));
            MemFs(Arc::new(Shared { st: Mutex::new(st), hook: Mutex::new(None) }))
        }

        fn st(&self) -> std::sync::MutexGuard<'_, State> {
            self.0.st.lock().unwrap_or_else(|e| e.into_inner())
        }

        /// Run `hook` before every operation made through the [`Vfs`] interface.
        pub fn set_hook(&self, hook: Option<Hook>) {
            *self.0.hook.lock().unwrap_or_else(|e| e.into_inner()) = hook;
        }

        /// Operations made through the [`Vfs`] interface so far.
        pub fn ops(&self) -> u64 {
            self.st().ops
        }

        /// The hook's turn, then the crash / fault checks.
        fn gate(&self, kind: OpKind, path: &Path, to: Option<&Path>) -> io::Result<()> {
            if self.st().crashed {
                return Err(io::Error::other("crashed"));
            }
            self.st().ops += 1;
            let hook = self.0.hook.lock().unwrap_or_else(|e| e.into_inner()).take();
            let verdict = match hook {
                Some(mut h) => {
                    let v = h(self, &Op { kind, path: path.to_path_buf(), to: to.map(Path::to_path_buf) });
                    let mut slot = self.0.hook.lock().unwrap_or_else(|e| e.into_inner());
                    if slot.is_none() {
                        *slot = Some(h);
                    }
                    v
                }
                None => Verdict::Go,
            };
            match verdict {
                Verdict::Go => Ok(()),
                Verdict::Fail(k) => Err(io::Error::from(k)),
                Verdict::Crash => {
                    self.st().crashed = true;
                    Err(io::Error::other("crashed"))
                }
            }
        }

        pub fn crashed(&self) -> bool {
            self.st().crashed
        }
        /// The "process" starts again: operations work again.
        pub fn revive(&self) {
            self.st().crashed = false;
        }
        /// Every write fails with "no space left" while set.
        pub fn set_full(&self, full: bool) {
            self.st().full = full;
        }
        /// A file system without a native no-replace rename and / or without hard links.
        pub fn set_caps(&self, native_noreplace: bool, hard_links: bool) {
            let mut s = self.st();
            s.no_native_noreplace = !native_noreplace;
            s.no_hard_links = !hard_links;
        }

        // ---- "another program" (no hook, not marked as the application's)

        pub fn ext_mkdir(&self, p: &Path) {
            let mut s = self.st();
            let mut cur = PathBuf::new();
            for c in p.components() {
                cur.push(c);
                s.dirs.insert(cur.clone());
            }
        }
        /// Write `data` into the file at `p` in place (same file), creating it if missing.
        pub fn ext_write(&self, p: &Path, data: &[u8]) -> u64 {
            let mut s = self.st();
            let p = s.resolve(p);
            if s.parent_ok(&p, false).is_err() {
                return 0; // (no such folder: nothing is written)
            }
            let t = s.stamp();
            match s.ino(&p) {
                Some(ino) => {
                    if let Some(n) = s.nodes.get_mut(&ino) {
                        n.data = data.to_vec();
                        n.mtime = t;
                    }
                    s.log.push(Change { kind: ChangeKind::Rewrite, path: p, from: None, ino, was: Some(ino), app: false, old: None, new: None });
                    ino
                }
                None => {
                    let ino = s.new_file(data.to_vec());
                    s.names.insert(p.clone(), Name::File(ino));
                    s.log.push(Change { kind: ChangeKind::Create, path: p, from: None, ino, was: None, app: false, old: None, new: None });
                    ino
                }
            }
        }
        /// Put a NEW file with `data` at `p` (what an editor's atomic save does).
        pub fn ext_replace(&self, p: &Path, data: &[u8]) -> u64 {
            let mut s = self.st();
            if s.parent_ok(p, false).is_err() {
                return 0;
            }
            let was = match s.names.get(p) {
                Some(Name::File(i)) => Some(*i),
                _ => None,
            };
            if let Some(w) = was {
                s.unlink(w);
            }
            let ino = s.new_file(data.to_vec());
            s.names.insert(p.to_path_buf(), Name::File(ino));
            s.log.push(Change { kind: if was.is_some() { ChangeKind::Replace } else { ChangeKind::Create }, path: p.to_path_buf(), from: None, ino, was, app: false, old: None, new: None });
            ino
        }
        /// `mv from to` (replaces a file at `to`; folders move with everything below).
        pub fn ext_rename(&self, from: &Path, to: &Path) -> bool {
            self.st().rename(from, to, false, false).is_ok()
        }
        pub fn ext_remove(&self, p: &Path) -> bool {
            let mut s = self.st();
            match s.names.remove(p) {
                Some(Name::File(i)) => {
                    s.unlink(i);
                    s.log.push(Change { kind: ChangeKind::Remove, path: p.to_path_buf(), from: None, ino: 0, was: Some(i), app: false, old: None, new: None });
                    true
                }
                Some(Name::Link(_)) => true,
                None => false,
            }
        }
        pub fn ext_symlink(&self, link: &Path, target: &Path) {
            let mut s = self.st();
            if let Some(Name::File(i)) = s.names.insert(link.to_path_buf(), Name::Link(target.to_path_buf())) {
                s.unlink(i);
            }
        }
        pub fn ext_hard_link(&self, from: &Path, to: &Path) -> bool {
            let mut s = self.st();
            let Some(ino) = s.ino(from) else { return false };
            if s.names.contains_key(to) {
                return false;
            }
            s.names.insert(to.to_path_buf(), Name::File(ino));
            if let Some(n) = s.nodes.get_mut(&ino) {
                n.nlink += 1;
            }
            true
        }
        pub fn ext_set_readonly(&self, p: &Path, ro: bool) {
            let mut s = self.st();
            if let Some(ino) = s.ino(p)
                && let Some(n) = s.nodes.get_mut(&ino)
            {
                n.readonly = ro;
            }
        }
        pub fn ext_set_dir_readonly(&self, p: &Path, ro: bool) {
            let mut s = self.st();
            if ro {
                s.ro_dirs.insert(p.to_path_buf());
            } else {
                s.ro_dirs.remove(p);
            }
        }

        // ---- observation

        /// The bytes at `p` (following links).
        pub fn read(&self, p: &Path) -> Option<Vec<u8>> {
            let s = self.st();
            s.ino(p).and_then(|i| s.nodes.get(&i)).map(|n| n.data.clone())
        }
        /// The bytes of the file with identity `ino` (also after its last name is gone).
        pub fn read_ino(&self, ino: u64) -> Option<Vec<u8>> {
            self.st().nodes.get(&ino).map(|n| n.data.clone())
        }
        pub fn stat(&self, p: &Path) -> Option<Meta> {
            let s = self.st();
            s.ino(p).and_then(|i| s.meta_of(i).ok())
        }
        pub fn exists(&self, p: &Path) -> bool {
            let s = self.st();
            s.names.contains_key(p) || s.dirs.contains(p)
        }
        /// Every name (files and links), sorted.
        pub fn names(&self) -> Vec<PathBuf> {
            self.st().names.keys().cloned().collect()
        }
        /// The change log since the last call.
        pub fn take_log(&self) -> Vec<Change> {
            std::mem::take(&mut self.st().log)
        }
    }

    struct MemFile {
        fs: MemFs,
        ino: u64,
        path: PathBuf,
        /// An existing file opened for writing: its first change is logged as a rewrite
        /// (with the bytes that were there); merely opening it (a permission probe) is not.
        rewrite_logged: bool,
    }

    impl MemFile {
        fn log_rewrite(&mut self, s: &mut State) {
            if !self.rewrite_logged {
                self.rewrite_logged = true;
                let old = s.nodes.get(&self.ino).map(|n| n.data.clone());
                s.log.push(Change { kind: ChangeKind::Rewrite, path: self.path.clone(), from: None, ino: self.ino, was: Some(self.ino), app: true, old, new: None });
            }
        }
    }

    impl io::Write for MemFile {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.fs.gate(OpKind::Write, &self.path, None)?;
            let fs = self.fs.clone();
            let mut s = fs.st();
            if s.full {
                return Err(io::Error::from(io::ErrorKind::StorageFull));
            }
            self.log_rewrite(&mut s);
            let t = s.stamp();
            let n = s.nodes.get_mut(&self.ino).ok_or_else(nf)?;
            n.data.extend_from_slice(buf);
            n.mtime = t;
            // (The audit log knows what an in-place rewrite put there.)
            let data = n.data.clone();
            let ino = self.ino;
            if let Some(c) = s.log.iter_mut().rev().find(|c| c.app && c.kind == ChangeKind::Rewrite && c.ino == ino) {
                c.new = Some(data);
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl VFile for MemFile {
        fn meta(&self) -> io::Result<Meta> {
            self.fs.st().meta_of(self.ino)
        }
        fn sync(&mut self) -> io::Result<()> {
            self.fs.gate(OpKind::Sync, &self.path, None)
        }
        fn set_len(&mut self, len: u64) -> io::Result<()> {
            self.fs.gate(OpKind::SetLen, &self.path, None)?;
            let fs = self.fs.clone();
            let mut s = fs.st();
            self.log_rewrite(&mut s);
            let t = s.stamp();
            let n = s.nodes.get_mut(&self.ino).ok_or_else(nf)?;
            n.data.truncate(len as usize);
            n.mtime = t;
            Ok(())
        }
        fn adopt_owner_and_mode(&mut self, like: &Meta) -> io::Result<bool> {
            let mut s = self.fs.st();
            if let Some(n) = s.nodes.get_mut(&self.ino) {
                n.readonly = like.readonly;
            }
            Ok(true)
        }
    }

    impl Vfs for MemFs {
        fn metadata(&self, p: &Path) -> io::Result<Meta> {
            self.gate(OpKind::Stat, p, None)?;
            let s = self.st();
            if s.dirs.contains(p) {
                return Ok(s.dir_meta());
            }
            s.ino(p).ok_or_else(nf).and_then(|i| s.meta_of(i))
        }
        fn symlink_metadata(&self, p: &Path) -> io::Result<Meta> {
            self.gate(OpKind::Lstat, p, None)?;
            let s = self.st();
            if s.dirs.contains(p) {
                return Ok(s.dir_meta());
            }
            match s.names.get(p) {
                Some(Name::File(i)) => s.meta_of(*i),
                Some(Name::Link(_)) => Ok(Meta { kind: Kind::Symlink, ..s.dir_meta() }),
                None => Err(nf()),
            }
        }
        fn read_link(&self, p: &Path) -> io::Result<PathBuf> {
            self.gate(OpKind::ReadLink, p, None)?;
            match self.st().names.get(p) {
                Some(Name::Link(t)) => Ok(t.clone()),
                _ => Err(io::Error::from(io::ErrorKind::InvalidInput)),
            }
        }
        fn create_new(&self, p: &Path, _mode: Option<u32>) -> io::Result<Box<dyn VFile>> {
            self.gate(OpKind::CreateNew, p, None)?;
            let mut s = self.st();
            s.parent_ok(p, true)?;
            if s.names.contains_key(p) || s.dirs.contains(p) {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            if s.full {
                return Err(io::Error::from(io::ErrorKind::StorageFull));
            }
            let ino = s.new_file(Vec::new());
            s.names.insert(p.to_path_buf(), Name::File(ino));
            s.log.push(Change { kind: ChangeKind::Create, path: p.to_path_buf(), from: None, ino, was: None, app: true, old: None, new: None });
            Ok(Box::new(MemFile { fs: self.clone(), ino, path: p.to_path_buf(), rewrite_logged: true }))
        }
        fn open_write(&self, p: &Path) -> io::Result<Box<dyn VFile>> {
            self.gate(OpKind::OpenWrite, p, None)?;
            let s = self.st();
            let ino = s.ino(p).ok_or_else(nf)?;
            if s.nodes.get(&ino).is_some_and(|n| n.readonly) {
                return Err(denied());
            }
            let path = s.resolve(p);
            Ok(Box::new(MemFile { fs: self.clone(), ino, path, rewrite_logged: false }))
        }
        fn read_stamped(&self, p: &Path, max: u64) -> io::Result<(Vec<u8>, Meta, Meta)> {
            self.gate(OpKind::Read, p, None)?;
            let (ino, before, data) = {
                let s = self.st();
                if s.dirs.contains(p) {
                    return Err(io::Error::other("not a regular file"));
                }
                let ino = s.ino(p).ok_or_else(nf)?;
                (ino, s.meta_of(ino)?, s.nodes.get(&ino).map(|n| n.data.clone()).unwrap_or_default())
            };
            if data.len() as u64 > max {
                return Err(io::Error::other("too large"));
            }
            // (The hook may let another program write between the read and the second stat.)
            self.gate(OpKind::Stat, p, None)?;
            let after = self.st().meta_of(ino)?;
            Ok((data, before, after))
        }
        fn set_writable(&self, p: &Path, writable: bool, like: &Meta) -> io::Result<()> {
            self.gate(OpKind::Chmod, p, None)?;
            let mut s = self.st();
            let ino = s.ino(p).ok_or_else(nf)?;
            if let Some(n) = s.nodes.get_mut(&ino) {
                n.readonly = if writable { false } else { like.readonly };
            }
            Ok(())
        }
        fn replace(&self, tmp: &Path, target: &Path) -> Result<(), ReplaceError> {
            self.gate(OpKind::Replace, tmp, Some(target)).map_err(ReplaceError::Other)?;
            self.st().rename(tmp, target, false, true).map_err(ReplaceError::Other)
        }
        fn rename_noreplace_native(&self, from: &Path, to: &Path) -> io::Result<()> {
            if self.st().no_native_noreplace {
                return Err(io::Error::from(io::ErrorKind::Unsupported));
            }
            self.gate(OpKind::RenameNoReplace, from, Some(to))?;
            self.st().rename(from, to, true, true)
        }
        fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()> {
            if self.st().no_hard_links {
                return Err(io::Error::from(io::ErrorKind::Unsupported));
            }
            self.gate(OpKind::HardLink, from, Some(to))?;
            let mut s = self.st();
            let ino = s.ino(from).ok_or_else(nf)?;
            s.parent_ok(to, true)?;
            if s.names.contains_key(to) || s.dirs.contains(to) {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            s.names.insert(to.to_path_buf(), Name::File(ino));
            if let Some(n) = s.nodes.get_mut(&ino) {
                n.nlink += 1;
            }
            s.log.push(Change { kind: ChangeKind::Rename, path: to.to_path_buf(), from: Some(from.to_path_buf()), ino, was: None, app: true, old: None, new: None });
            Ok(())
        }
        fn remove_file(&self, p: &Path) -> io::Result<()> {
            self.gate(OpKind::Remove, p, None)?;
            let mut s = self.st();
            s.parent_ok(p, true)?;
            match s.names.remove(p) {
                Some(Name::File(i)) => {
                    s.unlink(i);
                    s.log.push(Change { kind: ChangeKind::Remove, path: p.to_path_buf(), from: None, ino: 0, was: Some(i), app: true, old: None, new: None });
                    Ok(())
                }
                Some(Name::Link(_)) => Ok(()),
                None => Err(nf()),
            }
        }
        fn create_dir_all(&self, p: &Path) -> io::Result<()> {
            self.gate(OpKind::Mkdir, p, None)?;
            self.ext_mkdir(p);
            Ok(())
        }
        fn remove_all(&self, p: &Path) -> io::Result<()> {
            if !self.st().dirs.contains(p) {
                return self.remove_file(p);
            }
            self.gate(OpKind::Remove, p, None)?;
            let mut s = self.st();
            s.parent_ok(p, true)?;
            let gone: Vec<PathBuf> = s.names.keys().filter(|k| k.starts_with(p)).cloned().collect();
            for k in gone {
                if let Some(Name::File(i)) = s.names.remove(&k) {
                    s.unlink(i);
                    s.log.push(Change { kind: ChangeKind::Remove, path: k, from: None, ino: 0, was: Some(i), app: true, old: None, new: None });
                }
            }
            s.dirs.retain(|d| !d.starts_with(p));
            Ok(())
        }
        fn sync_dir(&self, p: &Path) {
            let _ = self.gate(OpKind::SyncDir, p, None);
        }
        fn copy_into(&self, from: &Path, to: &mut dyn VFile) -> io::Result<()> {
            let data = self.read(from).ok_or_else(nf)?;
            to.write_all(&data)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mem::*;
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    /// Where the file system has neither a native no-replace rename nor hard links,
    /// a new file is still created without ever replacing one: create-exclusive + copy.
    #[test]
    fn rename_noreplace_falls_back_to_link_then_to_exclusive_copy() {
        for (native, links) in [(true, true), (false, true), (false, false)] {
            let fs = MemFs::new();
            fs.ext_mkdir(Path::new("/d"));
            fs.ext_write(&p("/d/tmp"), b"new text");
            fs.set_caps(native, links);
            fs.rename_noreplace(&p("/d/tmp"), &p("/d/a.txt")).unwrap();
            assert_eq!(fs.read(&p("/d/a.txt")).as_deref(), Some(&b"new text"[..]), "native {native} links {links}");
            assert!(!fs.exists(&p("/d/tmp")), "the source name is gone");
            // An existing target is never replaced, whatever the mechanism.
            fs.ext_write(&p("/d/tmp2"), b"other");
            let e = fs.rename_noreplace(&p("/d/tmp2"), &p("/d/a.txt")).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(fs.read(&p("/d/a.txt")).as_deref(), Some(&b"new text"[..]));
            assert!(fs.exists(&p("/d/tmp2")), "the source stays when nothing was renamed");
        }
    }

    /// The copy fallback that fails half-way removes only what it created itself.
    #[test]
    fn a_failed_exclusive_copy_leaves_the_source_and_no_partial_target() {
        let fs = MemFs::new();
        fs.ext_mkdir(Path::new("/d"));
        fs.ext_write(&p("/d/tmp"), b"new text");
        fs.set_caps(false, false);
        fs.set_hook(Some(Box::new(|_, op| if op.kind == OpKind::Sync { Verdict::Fail(io::ErrorKind::StorageFull) } else { Verdict::Go })));
        assert!(fs.rename_noreplace(&p("/d/tmp"), &p("/d/a.txt")).is_err());
        assert!(fs.exists(&p("/d/tmp")) && !fs.exists(&p("/d/a.txt")));
    }

    #[test]
    fn identities_and_stamps_change_as_on_a_real_file_system() {
        let fs = MemFs::new();
        fs.ext_mkdir(Path::new("/d"));
        let a = fs.ext_write(&p("/d/a"), b"one");
        let s1 = fs.stat(&p("/d/a")).unwrap();
        assert_eq!(fs.ext_write(&p("/d/a"), b"two"), a, "an in-place write keeps the file");
        let s2 = fs.stat(&p("/d/a")).unwrap();
        assert!(s1.id == s2.id && s1.mtime != s2.mtime);
        assert_ne!(fs.ext_replace(&p("/d/a"), b"two"), a, "a replace is another file");
        assert!(fs.ext_hard_link(&p("/d/a"), &p("/d/b")));
        assert_eq!(fs.stat(&p("/d/b")).unwrap().nlink, 2);
        fs.ext_symlink(&p("/d/l"), &p("a"));
        assert_eq!(fs.read(&p("/d/l")).as_deref(), Some(&b"two"[..]));
        assert!(fs.ext_rename(&p("/d"), &p("/e")));
        assert!(fs.exists(&p("/e/a")) && !fs.exists(&p("/d/a")));
    }
}
