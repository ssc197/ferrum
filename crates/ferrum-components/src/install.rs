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

fn prepare_store(store: &Store) -> Result<(), InstallError> {
    // `Store::begin` creates only the root itself.
    if let Some(parent) = store.root().parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(io_err)?;
    }
    Ok(())
}

/// Stream `f` (at most `e.size + 1` bytes) into a partial and commit it.
fn store_one(f: &mut File, e: &Entry, version: &str, store: &Store, shown: &str) -> Result<(), InstallError> {
    let mut p = store.begin().map_err(io_err)?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut r = f.take(e.size.saturating_add(1));
    loop {
        let n = r.read(&mut buf).map_err(io_err)?;
        if n == 0 {
            break;
        }
        p.write(&buf[..n]).map_err(io_err)?;
    }
    match store.commit(p, e, version) {
        Ok(_) => Ok(()),
        Err(StoreError::Mismatch | StoreError::Size { .. }) => Err(InstallError::Mismatch(shown.to_string())),
        Err(StoreError::Io(m)) => Err(InstallError::Io(m)),
    }
}

fn from_file(path: &Path, manifest: &[Entry], version: &str, store: &Store) -> Result<Outcome, InstallError> {
    let mut f = open_private_read(path).map_err(io_err)?;
    let len = f.metadata().map_err(io_err)?.len();
    let candidates: Vec<&Entry> = manifest.iter().filter(|e| e.size == len).collect();
    if candidates.is_empty() {
        return Err(InstallError::NotAComponent);
    }
    // Hash once (at most the size plus one byte), then copy the matching entries.
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    {
        let mut r = (&mut f).take(len.saturating_add(1));
        loop {
            let n = r.read(&mut buf).map_err(io_err)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
            total += n as u64;
        }
    }
    let digest = h.finish();
    if total != len {
        return Err(InstallError::NotAComponent);
    }
    let matches: Vec<&Entry> = candidates.into_iter().filter(|e| e.sha256 == digest).collect();
    if matches.is_empty() {
        return Err(InstallError::NotAComponent);
    }
    prepare_store(store)?;
    let shown = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut installed = Vec::new();
    for e in matches {
        use std::io::Seek;
        f.rewind().map_err(io_err)?;
        store_one(&mut f, e, version, store, &shown)?;
        installed.push(e.id.clone());
    }
    Ok(Outcome { installed, failed: Vec::new() })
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
            let mut f = open_private_read(&p).map_err(io_err)?;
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
