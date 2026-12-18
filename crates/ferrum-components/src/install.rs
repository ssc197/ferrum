//! Install from a file or a folder: one component file, or a folder of them, each size- and
//! SHA-256-checked through the store. No zip is read; the user extracts the offline bundle.
//! The source path is untrusted: a symlink is never followed for a file, the length comes from
//! the open handle, and never more than the expected size plus one byte is read.

use crate::hash::Sha256;
use crate::manifest::Entry;
use crate::store::{Store, StoreError};
use ferrum_platform::private::open_private_read;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallError {
    NotAComponent,
    NoComponents,
    Mismatch(String),
    Io(String),
}

impl InstallError {
    pub fn message(&self, version: &str) -> String {
        match self {
            InstallError::NotAComponent => format!("This file is not a component of Ferrum {version}."),
            InstallError::NoComponents => format!("This folder holds no component of Ferrum {version}."),
            InstallError::Mismatch(file) => format!("{file} did not match the expected checksum. Nothing was installed."),
            InstallError::Io(why) => format!("Ferrum could not install the component: {why}. Nothing was installed."),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub installed: Vec<String>,
    pub failed: Vec<(String, InstallError)>,
}

fn io_err(e: io::Error) -> InstallError {
    InstallError::Io(e.to_string())
}

/// `path` is a regular file or a directory. Blocking: run it on a thread.
pub fn install_from_path(path: &Path, manifest: &[Entry], version: &str, store: &Store) -> Result<Outcome, InstallError> {
    let is_dir = std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false);
    if is_dir { from_folder(path, manifest, version, store) } else { from_file(path, manifest, version, store) }
}

/// Make the store's directories once, before anything is copied. A store that cannot be opened
/// fails the whole call. (`Store::begin` creates only the root itself, so the parents come first.)
fn prepare_store(store: &Store) -> Result<(), InstallError> {
    if let Some(parent) = store.root().parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(io_err)?;
    }
    drop(store.begin().map_err(io_err)?);
    Ok(())
}

/// Read `src` through a cap of `size + 1` bytes and hand every chunk to `sink`. Returns the number
/// of bytes read: more than `size` means the source is too long (and nothing past one extra byte
/// was ever read).
fn copy_capped(src: impl Read, size: u64, mut sink: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<u64> {
    let mut r = src.take(size.saturating_add(1));
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            return Ok(total);
        }
        sink(&buf[..n])?;
        total += n as u64;
    }
}

fn not_regular(shown: &str) -> InstallError {
    InstallError::Io(format!("{shown} is not a regular file"))
}

/// Open an untrusted source file (Install from File or Folder, the folder source of a download): a
/// link or a non-regular file is refused with `InvalidInput`, never followed, and a FIFO is never
/// waited on.
pub(crate) fn open_untrusted(path: &Path) -> io::Result<File> {
    let is_link = || std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    let not_regular = || io::Error::new(io::ErrorKind::InvalidInput, "not a regular file");
    if is_link() {
        return Err(not_regular());
    }
    open_private_read(path).map_err(|e| if e.kind() == io::ErrorKind::InvalidInput || is_link() { not_regular() } else { e })
}

fn open_source(path: &Path, shown: &str) -> Result<File, InstallError> {
    open_untrusted(path).map_err(|e| if e.kind() == io::ErrorKind::InvalidInput { not_regular(shown) } else { io_err(e) })
}

fn shown_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Stream `f` (at most `e.size + 1` bytes) into a partial and commit it.
fn store_one(f: &mut File, e: &Entry, version: &str, store: &Store, shown: &str) -> Result<(), InstallError> {
    let mut p = store.begin().map_err(io_err)?;
    let total = copy_capped(&mut *f, e.size, |c| p.write(c)).map_err(io_err)?;
    if total != e.size {
        return Err(InstallError::Mismatch(shown.to_string()));
    }
    match store.commit(p, e, version) {
        Ok(_) => Ok(()),
        Err(StoreError::Mismatch | StoreError::Size { .. }) => Err(InstallError::Mismatch(shown.to_string())),
        Err(StoreError::Unpack(why)) => Err(InstallError::Io(format!("{shown} could not be unpacked: {why}"))),
        Err(StoreError::Io(m)) => Err(InstallError::Io(m)),
    }
}

fn from_file(path: &Path, manifest: &[Entry], version: &str, store: &Store) -> Result<Outcome, InstallError> {
    let shown = shown_name(path);
    let mut f = open_source(path, &shown)?;
    let len = f.metadata().map_err(io_err)?.len();
    let candidates: Vec<&Entry> = manifest.iter().filter(|e| e.size == len).collect();
    if candidates.is_empty() {
        return Err(InstallError::NotAComponent);
    }
    // Hash once (at most the size plus one byte), then copy the matching entries.
    let mut h = Sha256::new();
    let total = copy_capped(&mut f, len, |c| {
        h.update(c);
        Ok(())
    })
    .map_err(io_err)?;
    let digest = h.finish();
    if total != len {
        return Err(InstallError::NotAComponent);
    }
    let matches: Vec<&Entry> = candidates.into_iter().filter(|e| e.sha256 == digest).collect();
    if matches.is_empty() {
        return Err(InstallError::NotAComponent);
    }
    prepare_store(store)?;
    let mut out = Outcome { installed: Vec::new(), failed: Vec::new() };
    for e in matches {
        use std::io::Seek;
        let one = f.rewind().map_err(io_err).and_then(|()| store_one(&mut f, e, version, store, &shown));
        match one {
            Ok(()) => out.installed.push(e.id.clone()),
            Err(err) => out.failed.push((shown.clone(), err)),
        }
    }
    if out.installed.is_empty() && !out.failed.is_empty() {
        return Err(out.failed.remove(0).1);
    }
    Ok(out)
}

fn from_folder(dir: &Path, manifest: &[Entry], version: &str, store: &Store) -> Result<Outcome, InstallError> {
    let mut found = Vec::new();
    for e in manifest {
        if e.file.is_empty() || e.file.contains(['/', '\\', '\0']) || e.file == "." || e.file == ".." {
            continue;
        }
        let p = dir.join(&e.file);
        // symlink_metadata: a dangling or planted link still counts as "present" and is refused below.
        if std::fs::symlink_metadata(&p).is_ok() {
            found.push((e, p));
        }
    }
    if found.is_empty() {
        return Err(InstallError::NoComponents);
    }
    prepare_store(store)?;
    let mut out = Outcome { installed: Vec::new(), failed: Vec::new() };
    for (e, p) in found {
        let one = (|| -> Result<(), InstallError> {
            let mut f = open_source(&p, &e.file)?;
            let len = f.metadata().map_err(io_err)?.len();
            if len != e.size {
                return Err(InstallError::Mismatch(e.file.clone()));
            }
            store_one(&mut f, e, version, store, &e.file)
        })();
        match one {
            Ok(()) => out.installed.push(e.id.clone()),
            Err(err) => out.failed.push((e.file.clone(), err)),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Endless(u64);
    impl Read for Endless {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(1000usize.saturating_sub(self.0 as usize));
            self.0 += n as u64;
            Ok(n)
        }
    }

    #[test]
    fn capped_copy_stops_after_size_plus_one() {
        let mut src = Endless(0);
        let mut seen = 0u64;
        let total = copy_capped(&mut src, 10, |c| {
            seen += c.len() as u64;
            Ok(())
        })
        .unwrap();
        assert_eq!(total, 11);
        assert_eq!(seen, 11);
        assert!(total > 10, "overflow is visible to the caller");
        // The reader was asked for a buffer, but the cap bounds what it may deliver.
        let mut src = io::repeat(7).take(1_000_000);
        assert_eq!(copy_capped(&mut src, 100_000, |_| Ok(())).unwrap(), 100_001);
    }
}
