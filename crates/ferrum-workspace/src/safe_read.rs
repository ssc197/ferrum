//! The one way to read a file whose path someone else may control (a workspace's
//! `.vscode/settings.json`, a session's restored tabs, a theme in the config directory, a
//! file the explorer / command line / a language server names).
//!
//! [`read_file`] only reads **regular files** (a FIFO, socket or device is refused before
//! anything blocks: it opens with `O_NONBLOCK` and re-checks the opened descriptor; on
//! Windows device names such as `NUL` / `COM1`, `\\.\` device paths, named pipes and
//! alternate data streams are refused by name first, and the opened handle must be a disk
//! file, see `ferrum_platform::fsx`), applies
//! an explicit **symlink policy** ([`Symlinks`]), and enforces a **size cap** both from the
//! metadata and while reading (so `/proc`-style files that report a size of 0 but never end
//! are bounded too). [`check_regular`] is the same kind / size check without reading, for
//! callers that hand the read to a background loader.
//!
//! Caps used across the app: [`CONFIG_MAX_BYTES`] for settings / keybindings / themes /
//! state files (small, read on the UI thread); documents use their own cap and are read on
//! the background loader.

use std::fs::Metadata;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Cap for settings, keybindings, themes, trust and state files.
pub const CONFIG_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// What to do when the path itself is a symbolic link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Symlinks {
    /// Refuse a symlink (the final component is opened with `O_NOFOLLOW`).
    Refuse,
    /// Follow it (the target must still be a regular file within the cap). For files in
    /// the user's own configuration directory (dotfile managers symlink them).
    Follow,
    /// The FULLY resolved path (every component: a symlinked parent directory such as
    /// `.vscode -> /elsewhere` counts as much as a symlinked file) must lie inside one of
    /// these roots; anything resolving outside is refused.
    FollowWithin(Vec<PathBuf>),
}

/// Kind / size / symlink policy for one read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadPolicy {
    pub max_bytes: u64,
    pub symlinks: Symlinks,
}

impl ReadPolicy {
    /// A file in the user's configuration directory (symlinks followed).
    pub fn config() -> ReadPolicy {
        ReadPolicy { max_bytes: CONFIG_MAX_BYTES, symlinks: Symlinks::Follow }
    }
    /// A small file controlled by the workspace `root` (symlinks only within it).
    pub fn workspace(root: &Path) -> ReadPolicy {
        ReadPolicy { max_bytes: CONFIG_MAX_BYTES, symlinks: Symlinks::FollowWithin(vec![root.to_path_buf()]) }
    }
    pub fn with_max(mut self, max_bytes: u64) -> ReadPolicy {
        self.max_bytes = max_bytes;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadError {
    NotFound,
    /// Not a regular file (the kind: "directory", "FIFO", "socket", "character device"...).
    NotRegular(&'static str),
    TooLarge { len: u64, max: u64 },
    SymlinkRefused,
    /// A symlink whose target lies outside the allowed roots.
    OutsideRoots(PathBuf),
    InvalidUtf8,
    Io(String),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::NotFound => write!(f, "file not found"),
            ReadError::NotRegular(k) => write!(f, "not a regular file (it is a {k})"),
            ReadError::TooLarge { len, max } => write!(f, "file is too large ({len} bytes, limit {max})"),
            ReadError::SymlinkRefused => write!(f, "refusing to follow a symbolic link"),
            ReadError::OutsideRoots(t) => write!(f, "symbolic link points outside the workspace ({})", t.display()),
            ReadError::InvalidUtf8 => write!(f, "file is not valid UTF-8"),
            ReadError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ReadError {}

/// A missing path — including one whose parent is not a directory (ENOTDIR: e.g.
/// `.git/info/exclude` when `.git` is a *file*, as in worktrees and submodules) — is
/// `NotFound`, not an error.
fn io_err(e: std::io::Error) -> ReadError {
    match e.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => ReadError::NotFound,
        _ => ReadError::Io(e.to_string()),
    }
}

/// Human name of a file type ("regular file", "directory", "FIFO", ...).
pub fn kind_name(ft: std::fs::FileType) -> &'static str {
    if ft.is_file() {
        return "regular file";
    }
    if ft.is_dir() {
        return "directory";
    }
    if ft.is_symlink() {
        return "symbolic link";
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if ft.is_fifo() {
            return "FIFO";
        }
        if ft.is_socket() {
            return "socket";
        }
        if ft.is_char_device() {
            return "character device";
        }
        if ft.is_block_device() {
            return "block device";
        }
    }
    "special file"
}

/// Apply the symlink policy and the kind / size checks without reading. Returns the
/// metadata of the (followed) regular file.
pub fn check_regular(path: &Path, policy: &ReadPolicy) -> Result<Metadata, ReadError> {
    if let Some(why) = ferrum_platform::paths::io_refusal(path) {
        log::debug!("{why}");
        return Err(ReadError::NotRegular("device or stream"));
    }
    let lmd = std::fs::symlink_metadata(path).map_err(io_err)?;
    match &policy.symlinks {
        Symlinks::Refuse if lmd.file_type().is_symlink() => return Err(ReadError::SymlinkRefused),
        Symlinks::Refuse | Symlinks::Follow => {}
        Symlinks::FollowWithin(roots) => {
            // Resolve every component, not only the last one.
            let real = ferrum_platform::paths::canonicalize(path).map_err(io_err)?;
            if !within_roots(&real, roots) {
                return Err(ReadError::OutsideRoots(real));
            }
        }
    }
    let md = std::fs::metadata(path).map_err(io_err)?;
    if !md.is_file() {
        return Err(ReadError::NotRegular(kind_name(md.file_type())));
    }
    if md.len() > policy.max_bytes {
        return Err(ReadError::TooLarge { len: md.len(), max: policy.max_bytes });
    }
    Ok(md)
}

/// Is the canonical path `real` inside one of `roots` (each canonicalized)?
fn within_roots(real: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|r| {
        let rr = ferrum_platform::paths::canonicalize(r).unwrap_or_else(|_| r.clone());
        ferrum_platform::paths::starts_with(real, &rr)
    })
}

/// Read `path` under `policy` (see the module docs). Blocking only for as long as reading
/// at most `max_bytes` of a regular file takes.
pub fn read_file(path: &Path, policy: &ReadPolicy) -> Result<Vec<u8>, ReadError> {
    read_file_stamped(path, policy).map(|r| r.0)
}

/// [`read_file`], with the metadata of the OPENED file taken through the same handle right
/// before and right after the read: when they differ, the file changed while
/// it was read and the bytes may not be the file at either moment.
pub fn read_file_stamped(path: &Path, policy: &ReadPolicy) -> Result<(Vec<u8>, Metadata, Metadata), ReadError> {
    check_regular(path, policy)?;
    // O_NONBLOCK: a FIFO swapped in after the check does not block the open;
    // O_NOFOLLOW (Windows: FILE_FLAG_OPEN_REPARSE_POINT): a symlink swapped in after the
    // check is not followed when refused.
    let f = ferrum_platform::fsx::open_read(path, policy.symlinks == Symlinks::Refuse).map_err(io_err)?;
    // Re-check what was actually opened.
    let md = f.metadata().map_err(io_err)?;
    if let Symlinks::FollowWithin(roots) = &policy.symlinks {
        // A component swapped for a symlink between the check and the open: the opened
        // file must still be the one the (re-)resolved path names, inside the roots.
        let real = ferrum_platform::paths::canonicalize(path).map_err(io_err)?;
        let now = ferrum_platform::fsid::path_id(&real).map_err(io_err)?;
        if !within_roots(&real, roots) || ferrum_platform::fsid::file_id(&f).map_err(io_err)? != now {
            return Err(ReadError::OutsideRoots(real));
        }
    }
    if !md.is_file() {
        return Err(ReadError::NotRegular(kind_name(md.file_type())));
    }
    // Windows: a console, NUL, a serial port or a pipe reached through a link.
    if !ferrum_platform::fsid::is_disk_file(&f).map_err(io_err)? {
        return Err(ReadError::NotRegular("device"));
    }
    if md.len() > policy.max_bytes {
        return Err(ReadError::TooLarge { len: md.len(), max: policy.max_bytes });
    }
    let mut out = Vec::with_capacity(md.len().min(policy.max_bytes) as usize);
    (&f).take(policy.max_bytes.saturating_add(1)).read_to_end(&mut out).map_err(io_err)?;
    if out.len() as u64 > policy.max_bytes {
        return Err(ReadError::TooLarge { len: out.len() as u64, max: policy.max_bytes });
    }
    let after = f.metadata().map_err(io_err)?;
    Ok((out, md, after))
}

/// [`read_file`] as UTF-8 text.
pub fn read_to_string(path: &Path, policy: &ReadPolicy) -> Result<String, ReadError> {
    String::from_utf8(read_file(path, policy)?).map_err(|_| ReadError::InvalidUtf8)
}

/// [`read_to_string`] where a missing file is `Ok(None)`.
pub fn read_optional(path: &Path, policy: &ReadPolicy) -> Result<Option<String>, ReadError> {
    match read_to_string(path, policy) {
        Ok(t) => Ok(Some(t)),
        Err(ReadError::NotFound) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Ignore files the `ignore` crate reads for a directory (`.gitignore`, `.ignore`,
/// `.rgignore`, `.git/info/exclude`): each must be absent or a regular file within
/// [`CONFIG_MAX_BYTES`]. A FIFO or device there would block (or exhaust) the walker thread
/// that opens it, so walkers skip ignore handling for such a directory.
pub fn ignore_files_ok(dir: &Path) -> bool {
    [".gitignore", ".ignore", ".rgignore", ".git/info/exclude"].iter().all(|n| {
        let p = dir.join(n);
        match check_regular(&p, &ReadPolicy::config()) {
            Ok(_) | Err(ReadError::NotFound) => true,
            Err(e) => {
                log::warn!("ignoring {}: {e}", p.display());
                false
            }
        }
    })
}

/// Make an `ignore` walk safe against hostile ignore files: when `root` (or one of its
/// ancestors up to `stop`) has a non-regular ignore file, ignore handling is turned off for
/// the walk; directories below with one are not descended into.
pub fn guard_walk(b: &mut ignore::WalkBuilder, root: &Path, stop: &Path) {
    let mut ok = true;
    for a in root.ancestors() {
        ok &= ignore_files_ok(a);
        if a == stop || !a.starts_with(stop) {
            break;
        }
    }
    if !ok {
        b.git_ignore(false).git_exclude(false).ignore(false).parents(false).git_global(false);
    }
}

/// `filter_entry` predicate: do not descend into a directory whose ignore files are not
/// regular files (the walker would open them).
pub fn ignore_entry_ok(e: &ignore::DirEntry) -> bool {
    if e.depth() == 0 || !e.file_type().is_some_and(|t| t.is_dir()) {
        return true;
    }
    ignore_files_ok(e.path())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn mkfifo(p: &Path) {
        let c = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
    }

    #[test]
    fn regular_files_only_with_a_cap_and_a_symlink_policy() {
        let d = tempfile::tempdir().unwrap();
        let root = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("a.json"), "{}").unwrap();
        std::fs::write(root.join("outside.json"), "{\"x\":1}").unwrap();
        let pol = ReadPolicy::workspace(&ws);
        assert_eq!(read_to_string(&ws.join("a.json"), &pol).unwrap(), "{}");
        assert_eq!(read_optional(&ws.join("missing"), &pol).unwrap(), None);
        // A FIFO is refused at once (no reader blocks).
        mkfifo(&ws.join("fifo"));
        let t0 = Instant::now();
        assert_eq!(read_file(&ws.join("fifo"), &pol), Err(ReadError::NotRegular("FIFO")));
        assert!(t0.elapsed() < Duration::from_secs(2));
        // A directory, a device.
        assert_eq!(read_file(&ws, &pol), Err(ReadError::NotRegular("directory")));
        assert_eq!(read_file(Path::new("/dev/zero"), &ReadPolicy::config()), Err(ReadError::NotRegular("character device")));
        // Symlinks: within the root ok, outside refused, a link to /dev/zero refused.
        std::os::unix::fs::symlink(ws.join("a.json"), ws.join("in.json")).unwrap();
        std::os::unix::fs::symlink(root.join("outside.json"), ws.join("out.json")).unwrap();
        std::os::unix::fs::symlink("/dev/zero", ws.join("zero.json")).unwrap();
        assert!(read_file(&ws.join("in.json"), &pol).is_ok());
        assert!(matches!(read_file(&ws.join("out.json"), &pol), Err(ReadError::OutsideRoots(_))));
        assert!(read_file(&ws.join("zero.json"), &ReadPolicy::config()).is_err());
        let refuse = ReadPolicy { max_bytes: 100, symlinks: Symlinks::Refuse };
        assert_eq!(read_file(&ws.join("in.json"), &refuse), Err(ReadError::SymlinkRefused));
        // Size cap.
        std::fs::write(ws.join("big"), vec![b'x'; 200]).unwrap();
        assert!(matches!(read_file(&ws.join("big"), &refuse), Err(ReadError::TooLarge { .. })));
        assert_eq!(read_file(&ws.join("big"), &refuse.clone().with_max(200)).unwrap().len(), 200);
        // Ignore files: a FIFO .gitignore makes the directory unsafe to walk.
        assert!(ignore_files_ok(&ws));
        mkfifo(&ws.join(".gitignore"));
        assert!(!ignore_files_ok(&ws));
        // An "endless" file that reports size 0 is bounded by the cap while reading.
        if Path::new("/proc/self/status").exists() {
            let r = read_file(Path::new("/proc/self/status"), &ReadPolicy::config().with_max(16));
            assert!(matches!(r, Err(ReadError::TooLarge { .. })), "{r:?}");
        }
    }

    /// A `.git` FILE (worktree / submodule) makes `.git/info/exclude` ENOTDIR = absent.
    #[test]
    fn git_file_is_not_a_hostile_ignore_file() {
        let d = tempfile::tempdir().unwrap();
        let ws = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        std::fs::write(ws.join(".git"), "gitdir: /nowhere\n").unwrap();
        assert_eq!(check_regular(&ws.join(".git/info/exclude"), &ReadPolicy::config()).unwrap_err(), ReadError::NotFound);
        assert!(ignore_files_ok(&ws));
        assert_eq!(read_optional(&ws.join(".git/x"), &ReadPolicy::workspace(&ws)).unwrap(), None);
    }

    /// The symlink policy resolves EVERY component — a
    /// `.vscode` directory symlinked outside the workspace is refused, one inside is fine.
    #[test]
    fn follow_within_resolves_parent_components() {
        let d = tempfile::tempdir().unwrap();
        let root = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let (ws, outside) = (root.join("ws"), root.join("outside"));
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("settings.json"), "{}").unwrap();
        std::os::unix::fs::symlink(&outside, ws.join(".vscode")).unwrap();
        let pol = ReadPolicy::workspace(&ws);
        assert!(matches!(read_file(&ws.join(".vscode/settings.json"), &pol), Err(ReadError::OutsideRoots(_))));
        assert!(matches!(check_regular(&ws.join(".vscode/settings.json"), &pol), Err(ReadError::OutsideRoots(_))));
        // Inside the root: followed.
        std::fs::create_dir_all(ws.join("real")).unwrap();
        std::fs::write(ws.join("real/settings.json"), "{}").unwrap();
        std::os::unix::fs::symlink(ws.join("real"), ws.join("alias")).unwrap();
        assert!(read_file(&ws.join("alias/settings.json"), &pol).is_ok());
        // The user layer (Follow) still follows a linked directory.
        assert!(read_file(&ws.join(".vscode/settings.json"), &ReadPolicy::config()).is_ok());
    }
}
