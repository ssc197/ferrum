//! File identity and kind.
//!
//! * Unix: `(st_dev, st_ino)`, `st_nlink`, `S_ISREG`.
//! * Windows: `(volume serial number, file id)` from `GetFileInformationByHandleEx(FileIdInfo)`
//!   (128-bit ReFS ids are folded into 64 bits), falling back to
//!   `GetFileInformationByHandle` (`nFileIndexHigh/Low`, `nNumberOfLinks`). An NTFS file id
//!   includes the MFT sequence number, so a folder deleted and recreated at the same path
//!   gets a new id. "Regular file" additionally requires `GetFileType == FILE_TYPE_DISK`
//!   (consoles, `NUL`, serial ports and pipes are `FILE_TYPE_CHAR` / `FILE_TYPE_PIPE`).

use std::fs::File;
use std::io;
use std::path::Path;

/// Where a file lives: device + inode (Unix) or volume serial + file id (Windows).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileId {
    pub dev: u64,
    pub ino: u64,
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    pub fn file_id(f: &File) -> io::Result<FileId> {
        let m = f.metadata()?;
        Ok(FileId { dev: m.dev(), ino: m.ino() })
    }
    pub fn path_id(p: &Path) -> io::Result<FileId> {
        let m = std::fs::metadata(p)?;
        Ok(FileId { dev: m.dev(), ino: m.ino() })
    }
    pub fn link_count(p: &Path) -> io::Result<u64> {
        Ok(std::fs::metadata(p)?.nlink())
    }
    pub fn file_link_count(f: &File) -> io::Result<u64> {
        Ok(f.metadata()?.nlink())
    }
    pub fn is_disk_file(f: &File) -> io::Result<bool> {
        let ft = f.metadata()?.file_type();
        Ok(ft.is_file() && !ft.is_fifo() && !ft.is_char_device() && !ft.is_block_device() && !ft.is_socket())
    }
    pub fn is_remote(_p: &Path) -> bool {
        false
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem as fs;

    /// Open anything (file or directory) for attribute queries only, following links,
    /// without blocking other readers, writers or deleters.
    fn open_attrs(p: &Path) -> io::Result<File> {
        std::fs::OpenOptions::new()
            .access_mode(fs::FILE_READ_ATTRIBUTES)
            .share_mode(fs::FILE_SHARE_READ | fs::FILE_SHARE_WRITE | fs::FILE_SHARE_DELETE)
            .custom_flags(fs::FILE_FLAG_BACKUP_SEMANTICS)
            .open(p)
    }

    fn by_handle(f: &File) -> io::Result<fs::BY_HANDLE_FILE_INFORMATION> {
        // SAFETY: plain-data out structure, all-zero is a valid value.
        let mut info: fs::BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the handle is open for the duration of the call; `info` is a valid out pointer.
        let ok = unsafe { fs::GetFileInformationByHandle(f.as_raw_handle(), &mut info) };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(info) }
    }

    pub fn file_id(f: &File) -> io::Result<FileId> {
        // SAFETY: plain-data out structure, all-zero is a valid value.
        let mut id: fs::FILE_ID_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: the handle is open; the buffer is exactly one FILE_ID_INFO.
        let ok = unsafe {
            fs::GetFileInformationByHandleEx(
                f.as_raw_handle(),
                fs::FileIdInfo,
                (&mut id as *mut fs::FILE_ID_INFO).cast(),
                std::mem::size_of::<fs::FILE_ID_INFO>() as u32,
            )
        };
        if ok != 0 {
            let b = id.FileId.Identifier;
            let lo = u64::from_le_bytes(b[..8].try_into().unwrap_or_default());
            let hi = u64::from_le_bytes(b[8..].try_into().unwrap_or_default());
            // NTFS ids fit in 64 bits (hi == 0); fold ReFS' 128-bit ids.
            let ino = if hi == 0 { lo } else { lo ^ hi.rotate_left(29) ^ 0x9e37_79b9_7f4a_7c15 };
            return Ok(FileId { dev: id.VolumeSerialNumber, ino });
        }
        // FAT / older servers: the 32-bit serial and 64-bit index.
        let i = by_handle(f)?;
        Ok(FileId { dev: u64::from(i.dwVolumeSerialNumber), ino: (u64::from(i.nFileIndexHigh) << 32) | u64::from(i.nFileIndexLow) })
    }
    pub fn path_id(p: &Path) -> io::Result<FileId> {
        file_id(&open_attrs(p)?)
    }
    pub fn link_count(p: &Path) -> io::Result<u64> {
        file_link_count(&open_attrs(p)?)
    }
    pub fn file_link_count(f: &File) -> io::Result<u64> {
        Ok(u64::from(by_handle(f)?.nNumberOfLinks))
    }
    pub fn is_disk_file(f: &File) -> io::Result<bool> {
        // SAFETY: the handle is open for the duration of the call.
        let t = unsafe { fs::GetFileType(f.as_raw_handle()) };
        Ok(t == fs::FILE_TYPE_DISK && f.metadata()?.is_file())
    }
    pub fn is_remote(p: &Path) -> bool {
        let s = p.to_string_lossy();
        let wp = crate::winpath::parse(&s);
        match wp.prefix {
            crate::winpath::Prefix::Unc { .. } => true,
            crate::winpath::Prefix::Drive(d) => {
                let root = crate::wide(std::ffi::OsStr::new(&format!("{}:\\", d as char)));
                // SAFETY: `root` is a NUL-terminated UTF-16 string that outlives the call.
                // DRIVE_REMOTE = 4 (WinBase.h; windows-sys keeps it behind an unrelated feature).
                unsafe { fs::GetDriveTypeW(root.as_ptr()) == 4 }
            }
            _ => false,
        }
    }
}

/// Identity of an open file.
pub fn file_id(f: &File) -> io::Result<FileId> {
    imp::file_id(f)
}

/// Identity of the file or directory at `p` (links followed).
pub fn path_id(p: &Path) -> io::Result<FileId> {
    imp::path_id(p)
}

/// Number of hard links to the file at `p` (links followed).
pub fn link_count(p: &Path) -> io::Result<u64> {
    imp::link_count(p)
}

/// Number of hard links to an open file.
pub fn file_link_count(f: &File) -> io::Result<u64> {
    imp::file_link_count(f)
}

/// Is the open file a regular file on a disk (not a FIFO, device, console or pipe)?
pub fn is_disk_file(f: &File) -> io::Result<bool> {
    imp::is_disk_file(f)
}

/// Is `p` on a network share (Windows: UNC path or a mapped network drive)? Identity
/// reported by a file server is weaker than a local file system's.
pub fn is_remote(p: &Path) -> bool {
    imp::is_remote(p)
}

/// Is `dir` the root of a different file system than its parent (a mount point; on
/// Windows also a volume mounted in a folder)?
pub fn is_mount_point(dir: &Path) -> bool {
    let Some(parent) = dir.parent() else { return false };
    match (path_id(dir), path_id(parent)) {
        (Ok(a), Ok(b)) => a.dev != b.dev,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_link_count_and_kind() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("a");
        std::fs::write(&f, "x").unwrap();
        let open = File::open(&f).unwrap();
        assert_eq!(file_id(&open).unwrap(), path_id(&f).unwrap());
        assert_ne!(path_id(&f).unwrap(), path_id(d.path()).unwrap());
        assert_eq!(link_count(&f).unwrap(), 1);
        std::fs::hard_link(&f, d.path().join("b")).unwrap();
        assert_eq!(link_count(&f).unwrap(), 2);
        assert_eq!(file_link_count(&open).unwrap(), 2);
        assert!(is_disk_file(&open).unwrap());
        assert!(!is_mount_point(d.path()));
        assert!(!is_remote(d.path()));
    }
}
