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
}
