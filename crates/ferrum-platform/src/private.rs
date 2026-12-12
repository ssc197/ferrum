//! Owner-only storage for user-private data (the crash-recovery journals) and a hard exit.
//!
//! * [`ensure_private_dir`]: create a directory if missing and check it is a real directory
//!   (never a symbolic link / junction), owned by this user. Unix: mode forced to 0700.
//!   Windows: created under the per-user profile (`%LOCALAPPDATA%`), it inherits that
//!   folder's default ACL (the user, SYSTEM and Administrators; no other user has access);
//!   nothing is changed.
//! * [`create_new_private`]: create a file that must not exist yet (`O_CREAT | O_EXCL`,
//!   which never follows a symlink at the final component; plus `O_NOFOLLOW`), mode 0600 on
//!   Unix; Windows `CREATE_NEW` (fails on any existing name, links included).
//! * [`open_private_read`]: open for reading without following a link at the final component.
//! * [`sync_dir`]: make a directory's entries (a created / removed file) durable. Unix:
//!   fsync of the directory; Windows: nothing to do (NTFS journals metadata itself).
//! * [`hard_exit`]: end the process NOW, running no destructors, atexit handlers or buffered
//!   writes (Unix `_exit`, Windows `TerminateProcess` of the current process): what a crash
//!   or kill leaves behind, for crash tests.

use std::fs::File;
use std::io;
use std::path::Path;

/// See the module docs.
pub fn ensure_private_dir(path: &Path) -> io::Result<()> {
    match imp::mkdir(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let m = std::fs::symlink_metadata(path)?;
    if m.file_type().is_symlink() || !m.is_dir() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a plain directory", path.display())));
    }
    imp::check_owner_and_mode(path, &m)
}

/// [`ensure_private_dir`] without making the directory: it must exist (NotFound
/// otherwise), be a real directory owned by this user; Unix: mode forced to 0700.
pub fn check_private_dir(path: &Path) -> io::Result<()> {
    let m = std::fs::symlink_metadata(path)?;
    if m.file_type().is_symlink() || !m.is_dir() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a plain directory", path.display())));
    }
    imp::check_owner_and_mode(path, &m)
}

/// See the module docs.
pub fn create_new_private(path: &Path) -> io::Result<File> {
    imp::create_new(path)
}

/// See the module docs.
pub fn open_private_read(path: &Path) -> io::Result<File> {
    let f = crate::fsx::open_read(path, true)?;
    if !crate::fsid::is_disk_file(&f)? {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    Ok(f)
}

/// See the module docs.
pub fn sync_dir(path: &Path) {
    imp::sync_dir(path)
}

/// See the module docs.
pub fn hard_exit(code: i32) -> ! {
    imp::hard_exit(code)
}

/// Is the file / directory `m` describes owned by this process's user? (Unix: the
/// effective uid; Windows: always true — owner-only access comes from the profile ACL.)
pub fn owned_by_me(m: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions and never fails.
        m.uid() == unsafe { libc::geteuid() }
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        true
    }
}

/// Ignore SIGXFSZ for the whole process (call once at startup): a write past the file-size
/// limit (`ulimit -f`) then fails with EFBIG — an ordinary write error the journal reports
/// ("Recovery off") — instead of the signal's default action killing the editor. A no-op
/// on Windows (no such signal).
pub fn ignore_sigxfsz() {
    #[cfg(unix)]
    // SAFETY: setting a signal's disposition to SIG_IGN has no preconditions; no handler runs.
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
    }
}

/// Set the process umask, returning the previous one (tests of umask-independent modes).
#[cfg(unix)]
pub fn set_umask(mask: u32) -> u32 {
    // SAFETY: umask has no preconditions and never fails.
    unsafe { libc::umask(mask as libc::mode_t) as u32 }
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};

    pub fn mkdir(path: &Path) -> io::Result<()> {
        std::fs::DirBuilder::new().mode(0o700).create(path)
    }

    pub fn check_owner_and_mode(path: &Path, m: &std::fs::Metadata) -> io::Result<()> {
        // SAFETY: geteuid has no preconditions and never fails.
        let me = unsafe { libc::geteuid() };
        if m.uid() != me {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{} belongs to another user", path.display())));
        }
        if m.mode() & 0o777 != 0o700 {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    pub fn create_new(path: &Path) -> io::Result<File> {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
    }

    pub fn sync_dir(path: &Path) {
        if let Ok(d) = File::open(path) {
            let _ = d.sync_all();
        }
    }

    pub fn hard_exit(code: i32) -> ! {
        // SAFETY: _exit is async-signal-safe and never returns.
        unsafe { libc::_exit(code) }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;

    pub fn mkdir(path: &Path) -> io::Result<()> {
        std::fs::create_dir(path)
    }

    pub fn check_owner_and_mode(_path: &Path, _m: &std::fs::Metadata) -> io::Result<()> {
        // Inherited per-user profile ACL (see the module docs).
        Ok(())
    }

    pub fn create_new(path: &Path) -> io::Result<File> {
        std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(path)
    }

    pub fn sync_dir(_path: &Path) {}

    pub fn hard_exit(code: i32) -> ! {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        // SAFETY: the pseudo handle of the current process is always valid.
        unsafe {
            TerminateProcess(GetCurrentProcess(), code as u32);
        }
        std::process::abort()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_dir_and_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("j");
        ensure_private_dir(&p).unwrap();
        ensure_private_dir(&p).unwrap();
        let f = p.join("a");
        drop(create_new_private(&f).unwrap());
        assert!(create_new_private(&f).is_err(), "create-new semantics");
        assert!(open_private_read(&f).is_ok());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            ensure_private_dir(&p).unwrap();
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o700, "mode repaired");
            let l = d.path().join("link");
            std::os::unix::fs::symlink(&p, &l).unwrap();
            assert!(ensure_private_dir(&l).is_err(), "a symlinked directory is refused");
            let fl = p.join("fl");
            std::os::unix::fs::symlink(&f, &fl).unwrap();
            assert!(create_new_private(&fl).is_err());
            assert!(open_private_read(&fl).is_err(), "never read through a link");
        }
        sync_dir(&p);
    }
}
