//! Guarded opens and atomic replacement.
//!
//! * [`open_read`]: Unix opens with `O_NONBLOCK` (a FIFO swapped in after a check does not
//!   block the open) and, when links are refused, `O_NOFOLLOW`. Windows refuses device /
//!   pipe / stream paths up front ([`crate::winpath::io_refusal`]) and, when links are
//!   refused, opens with `FILE_FLAG_OPEN_REPARSE_POINT` (the link itself is opened, so the
//!   caller's "is a regular file" check on the handle fails instead of following it).
//!   Either way the caller must re-check the OPENED file ([`crate::fsid::is_disk_file`]).
//! * [`replace`]: Unix `rename(2)`. Windows `ReplaceFileW` when the target exists (keeps
//!   the target's ACL, attributes, alternate data streams, creation time and short name; it
//!   fails rather than drop an ACL it cannot copy) and `MoveFileExW(REPLACE_EXISTING |
//!   WRITE_THROUGH)` when it does not. Sharing violations (the file is open in a program
//!   that did not allow deletion, or briefly held by an indexer / virus scanner) are retried
//!   for about 300 ms and then reported as [`ReplaceError::Busy`].
//! * [`replace_durable`]: the commit of a vault's change of form. The
//!   new file is flushed (opened without following a link), then Unix `rename(2)` and the
//!   directory's fsync (a failed fsync is logged; the rename happened, so it is still `Ok`);
//!   Windows `MoveFileExW(REPLACE_EXISTING | WRITE_THROUGH)` whether or not the target
//!   exists (not `ReplaceFileW`, which is neither one step nor written through). A sharing
//!   or lock violation or an access denial (a scanner holding the new file for a moment),
//!   whether at the open that flushes the new file or at the move, is tried again, both
//!   steps, up to 4 times, 25, 50, 100 and 200 ms apart (375 ms in all); a failed
//!   `MoveFileExW` on one volume changes nothing, so the source stays until a try succeeds.
//!   Anything else, or the last failure, is returned.

use std::fs::File;
use std::io;
use std::path::Path;

/// Open `path` for reading (see the module docs).
pub fn open_read(path: &Path, refuse_links: bool) -> io::Result<File> {
    imp::open_read(path, refuse_links)
}

/// Why [`replace`] failed.
#[derive(Debug)]
pub enum ReplaceError {
    /// The target is in use by another process (Windows sharing / lock violation).
    Busy(io::Error),
    /// Not allowed (Windows: read-only target, ACL that cannot be carried over, a folder
    /// that denies delete). Writing in place may still work.
    Denied(io::Error),
    Other(io::Error),
}

impl ReplaceError {
    pub fn into_io(self) -> io::Error {
        match self {
            ReplaceError::Busy(e) | ReplaceError::Denied(e) | ReplaceError::Other(e) => e,
        }
    }
}

impl std::fmt::Display for ReplaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReplaceError::Busy(e) => write!(f, "the file is in use by another program ({e})"),
            ReplaceError::Denied(e) | ReplaceError::Other(e) => write!(f, "{e}"),
        }
    }
}

/// Atomically put `tmp` (a fully written file in the same directory) in place of `target`.
pub fn replace(tmp: &Path, target: &Path) -> Result<(), ReplaceError> {
    imp::replace(tmp, target)
}

/// Replace `target` by `tmp` and make the change durable: Unix `replace` then the directory's fsync;
/// Windows `MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)` (not `ReplaceFileW`).
/// `tmp` (a fully written file in the same directory) is flushed first.
///
/// Blocking (on Windows up to about 375 ms of retries): call it from a worker thread (the
/// vault service thread), never a UI thread. After an error `tmp` is left in place for the
/// caller to remove.
pub fn replace_durable(tmp: &Path, target: &Path) -> io::Result<()> {
    imp::replace_durable(tmp, target)
}

/// Open `tmp` for writing without following a link and flush it to disk.
fn flush_source(tmp: &Path) -> io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    o.open(tmp)?.sync_all()
}

/// Rename `from` to `to` WITHOUT replacing an existing `to` (fails with
/// `ErrorKind::AlreadyExists` then). Linux: `renameat2(RENAME_NOREPLACE)`, falling back to
/// `link` + `unlink` where the file system does not support the flag, and to
/// create-exclusive + copy + sync where it has no hard links either; other Unix: `link` +
/// `unlink` (then the copy); Windows: `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`
/// (write-through). The fallback chain is [`crate::vfs::Vfs::rename_noreplace`].
pub fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    use crate::vfs::Vfs;
    crate::vfs::OsFs.rename_noreplace(from, to)
}

/// The platform's own no-replace rename only: `ErrorKind::Unsupported` where the kernel /
/// file system has none.
pub fn rename_noreplace_native(from: &Path, to: &Path) -> io::Result<()> {
    imp::rename_noreplace_native(from, to)
}

/// Does `a` (the identity of a file handle we held) still name the same file as `b` (the
/// identity at its path now)? Pure: unknown identities never match.
pub fn same_held_identity(a: Option<crate::fsid::FileId>, b: Option<crate::fsid::FileId>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a == b)
}

/// Delete `path`, a file we hold open as `handle` (and may hold locked), without a window in
/// which another process could take its name or read it: Unix unlinks while the handle (and
/// its lock) is still held — after checking that the name still refers to that file (lstat);
/// Windows deletes through a second handle opened on the name itself (no
/// reparse point followed) whose identity is checked against ours by the same method
/// ([`crate::fsid::same_file_ids`]), with POSIX semantics (`FileDispositionInfoEx`: the name
/// goes at once) while ours — and its lock — is still held; where POSIX deletion is not
/// available it closes ours and reopens the name EXCLUSIVELY (no other reader can open it),
/// checks the identity on that handle and deletes it on close. Returns `Ok(false)` when the
/// name now refers to another file (nothing deleted); a sharing violation (another window
/// has it open) is an error the caller classifies as "kept, in use".
pub fn remove_held(path: &Path, handle: Option<File>) -> io::Result<bool> {
    let Some(f) = handle else {
        std::fs::remove_file(path)?;
        return Ok(true);
    };
    #[cfg(unix)]
    {
        let held = crate::fsid::file_ids(&f);
        let now = crate::fsid::path_ids_nofollow(path)?;
        if !crate::fsid::same_file_ids(&held, &now) {
            return Ok(false);
        }
        std::fs::remove_file(path)?;
        drop(f);
        Ok(true)
    }
    #[cfg(windows)]
    {
        imp::remove_held(path, f)
    }
    #[cfg(not(any(unix, windows)))]
    {
        drop(f);
        std::fs::remove_file(path)?;
        Ok(true)
    }
}

/// Recreate the symbolic link `src` at `dst` with the same target (never follows it).
/// Windows: a directory link (or junction) becomes a directory symlink, anything else a
/// file symlink; this needs Developer Mode or `SeCreateSymbolicLinkPrivilege`.
pub fn copy_link(src: &Path, dst: &Path) -> io::Result<()> {
    let target = std::fs::read_link(src)?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, dst)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        if std::fs::symlink_metadata(src)?.file_type().is_symlink_dir() {
            std::os::windows::fs::symlink_dir(target, dst)
        } else {
            std::os::windows::fs::symlink_file(target, dst)
        }
    }
}

/// Is this error a Windows sharing / lock violation ("used by another process")?
pub fn is_sharing_violation(e: &io::Error) -> bool {
    cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33 | 1224))
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::os::unix::fs::OpenOptionsExt;

    pub fn open_read(path: &Path, refuse_links: bool) -> io::Result<File> {
        let mut flags = libc::O_NONBLOCK;
        if refuse_links {
            flags |= libc::O_NOFOLLOW;
        }
        std::fs::OpenOptions::new().read(true).custom_flags(flags).open(path)
    }

    pub fn replace(tmp: &Path, target: &Path) -> Result<(), ReplaceError> {
        std::fs::rename(tmp, target).map_err(ReplaceError::Other)
    }

    pub fn replace_durable(tmp: &Path, target: &Path) -> io::Result<()> {
        super::flush_source(tmp)?;
        std::fs::rename(tmp, target)?;
        let dir = target.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
        if let Err(e) = File::open(dir).and_then(|d| d.sync_all()) {
            log::warn!("{} replaced, but its folder could not be synced to disk ({e}); a power loss now may undo the replacement", target.display());
        }
        Ok(())
    }

    pub fn rename_noreplace_native(from: &Path, to: &Path) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt;
            let (a, b) = (std::ffi::CString::new(from.as_os_str().as_bytes())?, std::ffi::CString::new(to.as_os_str().as_bytes())?);
            // SAFETY: both are NUL-terminated paths that outlive the call; AT_FDCWD resolves
            // them like rename(2). The raw system call is used because the musl libc the
            // static server links against has no renameat2 wrapper.
            let r = unsafe {
                libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), libc::RENAME_NOREPLACE as libc::c_uint)
            };
            if r == 0 {
                return Ok(());
            }
            let e = io::Error::last_os_error();
            // Not supported by this kernel / file system: the portable fallbacks
            // (`Vfs::rename_noreplace`: link + unlink, then create-exclusive + copy).
            if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::ENOTSUP)) {
                return Err(io::Error::from(io::ErrorKind::Unsupported));
            }
            Err(e)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (from, to);
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::Duration;
    use windows_sys::Win32::Storage::FileSystem as fs;

    pub fn open_read(path: &Path, refuse_links: bool) -> io::Result<File> {
        if let Some(why) = crate::paths::io_refusal(path) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, why));
        }
        let mut o = std::fs::OpenOptions::new();
        o.read(true).share_mode(fs::FILE_SHARE_READ | fs::FILE_SHARE_WRITE | fs::FILE_SHARE_DELETE);
        if refuse_links {
            o.custom_flags(fs::FILE_FLAG_OPEN_REPARSE_POINT);
        }
        o.open(path)
    }

    fn attempt(tmp: &Path, target: &Path) -> io::Result<()> {
        let (t, r) = (crate::wide(target.as_os_str()), crate::wide(tmp.as_os_str()));
        let exists = std::fs::symlink_metadata(target).is_ok();
        // SAFETY: both strings are NUL-terminated UTF-16 buffers that outlive the call; the
        // optional backup / exclude / reserved pointers are null as documented.
        let ok = unsafe {
            if exists {
                fs::ReplaceFileW(t.as_ptr(), r.as_ptr(), std::ptr::null(), 0, std::ptr::null(), std::ptr::null())
            } else {
                fs::MoveFileExW(r.as_ptr(), t.as_ptr(), fs::MOVEFILE_REPLACE_EXISTING | fs::MOVEFILE_WRITE_THROUGH)
            }
        };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    pub fn replace(tmp: &Path, target: &Path) -> Result<(), ReplaceError> {
        // Two ReplaceFileW calls racing on one target can fail half-way and leave
        // ReplaceFile's own `~RF*.TMP` backup behind: replaces within this process are
        // serialized (they are rare; another process can still race).
        static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _g = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let mut delay = Duration::from_millis(10);
        let mut denied_retries = 2;
        loop {
            let e = match attempt(tmp, target) {
                Ok(()) => return Ok(()),
                Err(e) => e,
            };
            let retry = delay <= Duration::from_millis(160);
            match e.raw_os_error() {
                // SHARING_VIOLATION, LOCK_VIOLATION, UNABLE_TO_REMOVE_REPLACED, USER_MAPPED_FILE
                Some(32 | 33 | 1175 | 1224) if retry => {}
                Some(32 | 33 | 1175 | 1224) => return Err(ReplaceError::Busy(e)),
                // UNABLE_TO_MOVE_REPLACEMENT(_2): the target was replaced or removed by someone
                // else between our steps (a concurrent writer). Retry; finally fall back to a
                // plain replacing rename (last writer wins, as with rename(2)).
                // FILE_NOT_FOUND: the target vanished between the existence check and the call.
                Some(2 | 1176 | 1177) if retry => {}
                Some(1176 | 1177) => return move_replace(tmp, target).map_err(ReplaceError::Other),
                // ACCESS_DENIED: also what a pending delete or a scanner briefly causes.
                Some(5) if denied_retries > 0 => denied_retries -= 1,
                Some(5) => return Err(ReplaceError::Denied(e)),
                _ => return Err(ReplaceError::Other(e)),
            }
            std::thread::sleep(delay);
            delay *= 2;
        }
    }

    /// See [`super::replace_durable`]: flush the source, then `MoveFileExW`, written through.
    /// Each try is both steps (a scanner may hold the new file when it is opened to be
    /// flushed, too); tried again only on a sharing or lock violation or an access denial, 4
    /// times at most.
    pub fn replace_durable(tmp: &Path, target: &Path) -> io::Result<()> {
        let attempt = || super::flush_source(tmp).and_then(|()| move_replace(tmp, target));
        let mut delay = Duration::from_millis(25);
        for _ in 0..4 {
            match attempt() {
                // SHARING_VIOLATION, LOCK_VIOLATION, ACCESS_DENIED
                Err(e) if matches!(e.raw_os_error(), Some(32 | 33 | 5)) => {}
                r => return r,
            }
            std::thread::sleep(delay);
            delay *= 2;
        }
        attempt()
    }

    pub fn rename_noreplace_native(from: &Path, to: &Path) -> io::Result<()> {
        let (t, r) = (crate::wide(to.as_os_str()), crate::wide(from.as_os_str()));
        // SAFETY: both strings are NUL-terminated UTF-16 buffers that outlive the call.
        // Without MOVEFILE_REPLACE_EXISTING an existing target fails with
        // ERROR_ALREADY_EXISTS / ERROR_FILE_EXISTS (ErrorKind::AlreadyExists).
        let ok = unsafe { fs::MoveFileExW(r.as_ptr(), t.as_ptr(), fs::MOVEFILE_WRITE_THROUGH) };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    /// Open the name itself (no reparse point followed) for deletion; `share`: what other
    /// openers may do meanwhile (0: nobody — the exclusive fallback).
    fn open_for_delete(path: &Path, share: u32) -> io::Result<File> {
        std::fs::OpenOptions::new()
            .access_mode(fs::DELETE | fs::FILE_READ_ATTRIBUTES)
            .share_mode(share)
            .custom_flags(fs::FILE_FLAG_OPEN_REPARSE_POINT | fs::FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
    }

    fn set_disposition(f: &File, posix: bool) -> io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: the handle is open (with DELETE access) for the duration of the call; each
        // buffer is exactly one structure of the class named.
        let ok = unsafe {
            if posix {
                let info = fs::FILE_DISPOSITION_INFO_EX { Flags: fs::FILE_DISPOSITION_FLAG_DELETE | fs::FILE_DISPOSITION_FLAG_POSIX_SEMANTICS };
                fs::SetFileInformationByHandle(f.as_raw_handle(), fs::FileDispositionInfoEx, (&info as *const fs::FILE_DISPOSITION_INFO_EX).cast(), std::mem::size_of::<fs::FILE_DISPOSITION_INFO_EX>() as u32)
            } else {
                let info = fs::FILE_DISPOSITION_INFO { DeleteFile: true };
                fs::SetFileInformationByHandle(f.as_raw_handle(), fs::FileDispositionInfo, (&info as *const fs::FILE_DISPOSITION_INFO).cast(), std::mem::size_of::<fs::FILE_DISPOSITION_INFO>() as u32)
            }
        };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    /// See [`super::remove_held`].
    pub fn remove_held(path: &Path, held: File) -> io::Result<bool> {
        let ids = crate::fsid::file_ids(&held);
        let all = fs::FILE_SHARE_READ | fs::FILE_SHARE_WRITE | fs::FILE_SHARE_DELETE;
        // 1. POSIX delete while our handle (and lock) is still held: no gap at all.
        match open_for_delete(path, all) {
            Ok(d) => {
                if !crate::fsid::same_file_ids(&ids, &crate::fsid::file_ids(&d)) {
                    return Ok(false);
                }
                if set_disposition(&d, true).is_ok() {
                    drop(d);
                    drop(held);
                    return Ok(true);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(e),
            Err(_) => {}
        }
        // 2. No POSIX semantics here (FAT, older Windows): ours closes, the name is reopened
        // exclusively (another window opening it now gets a sharing violation: "in use"),
        // identity checked on that handle, deleted when it closes.
        drop(held);
        let d = open_for_delete(path, 0)?;
        if !crate::fsid::same_file_ids(&ids, &crate::fsid::file_ids(&d)) {
            return Ok(false);
        }
        set_disposition(&d, false)?;
        drop(d);
        Ok(true)
    }

    fn move_replace(tmp: &Path, target: &Path) -> io::Result<()> {
        let (t, r) = (crate::wide(target.as_os_str()), crate::wide(tmp.as_os_str()));
        // SAFETY: both strings are NUL-terminated UTF-16 buffers that outlive the call.
        let ok = unsafe { fs::MoveFileExW(r.as_ptr(), t.as_ptr(), fs::MOVEFILE_REPLACE_EXISTING | fs::MOVEFILE_WRITE_THROUGH) };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_and_guarded_open() {
        let d = tempfile::tempdir().unwrap();
        let (t, tmp) = (d.path().join("t"), d.path().join("tmp"));
        std::fs::write(&tmp, "new").unwrap();
        replace(&tmp, &t).unwrap();
        assert_eq!(std::fs::read_to_string(&t).unwrap(), "new");
        std::fs::write(&tmp, "newer").unwrap();
        replace(&tmp, &t).unwrap();
        assert_eq!(std::fs::read_to_string(&t).unwrap(), "newer");
        assert!(!tmp.exists());
        let f = open_read(&t, true).unwrap();
        assert!(crate::fsid::is_disk_file(&f).unwrap());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&t, d.path().join("l")).unwrap();
            assert!(open_read(&d.path().join("l"), true).is_err(), "O_NOFOLLOW");
            assert!(open_read(&d.path().join("l"), false).is_ok());
        }
    }

    #[test]
    fn rename_noreplace_never_replaces_and_remove_held_checks_identity() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a.part"), d.path().join("a.fjl"));
        std::fs::write(&a, "mine").unwrap();
        std::fs::write(&b, "theirs").unwrap();
        let e = rename_noreplace(&a, &b).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "theirs", "never replaced");
        std::fs::remove_file(&b).unwrap();
        rename_noreplace(&a, &b).unwrap();
        assert!(!a.exists() && std::fs::read_to_string(&b).unwrap() == "mine");
        // remove_held: the name replaced by another file -> nothing deleted.
        let f = File::open(&b).unwrap();
        std::fs::remove_file(&b).unwrap();
        std::fs::write(&b, "another file").unwrap();
        assert!(!remove_held(&b, Some(f)).unwrap(), "another file now has the name");
        assert!(b.exists());
        let f = File::open(&b).unwrap();
        assert!(remove_held(&b, Some(f)).unwrap());
        assert!(!b.exists());
        use crate::fsid::FileId;
        assert!(same_held_identity(Some(FileId { dev: 1, ino: 2 }), Some(FileId { dev: 1, ino: 2 })));
        assert!(!same_held_identity(Some(FileId { dev: 1, ino: 2 }), Some(FileId { dev: 1, ino: 3 })));
        assert!(!same_held_identity(None, Some(FileId { dev: 1, ino: 2 })), "unknown never matches");
    }

    #[test]
    fn replace_durable_replaces_and_keeps_the_content() {
        let d = tempfile::tempdir().unwrap();
        let (t, tmp) = (d.path().join("vault.bin"), d.path().join(".vault.bin.tmp-1-ab"));
        // A missing target is created.
        std::fs::write(&tmp, b"first").unwrap();
        replace_durable(&tmp, &t).unwrap();
        assert_eq!(std::fs::read(&t).unwrap(), b"first");
        assert!(!tmp.exists());
        // An existing one is replaced.
        std::fs::write(&tmp, b"second, longer").unwrap();
        replace_durable(&tmp, &t).unwrap();
        assert_eq!(std::fs::read(&t).unwrap(), b"second, longer");
        assert!(!tmp.exists());
        let mut names: Vec<_> = std::fs::read_dir(d.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, vec![std::ffi::OsString::from("vault.bin")], "nothing else left behind");
        // A missing source fails and leaves the target.
        assert!(replace_durable(&tmp, &t).is_err());
        assert_eq!(std::fs::read(&t).unwrap(), b"second, longer");
    }
}
