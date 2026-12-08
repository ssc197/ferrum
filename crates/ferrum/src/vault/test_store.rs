//! The key stores of a scripted test run (debug builds only: the module is compiled only
//! under `debug_assertions`, so a release build contains neither the type nor the variable).
//! A debug build run with `--script` (or headless) never builds the OS store; it
//! uses one of these instead ([`super::keystore_choice`]):
//!
//! * `FERRUM_TEST_KEYSTORE=<dir>`: a [`FileKeyStore`] in `<dir>`
//! A relative `<dir>` gives no
//!   store (it would depend on the working directory).
//! * `FERRUM_TEST_KEYSTORE=none`: no store at all (a system without a keyring).
//! * Not set: on Windows a [`FileKeyStore`] in [`default_dir`] of `FERRUM_CONFIG_DIR` (the
//!   tests' harness seeds its key-store vaults there: Windows is the system the Vault tests
//!   expect a key store on); elsewhere, or without `FERRUM_CONFIG_DIR`, no store (the tests
//!   expect the passphrase form there). There is no value that reaches the OS store.
//!
//! The items are files, so every process of one test (two windows on one vault, the test
//! harness that seeds the vault) shares them, and they go away with the test's temp directory.
//! They hold test keys only; no path or value is ever logged. While a file `fail-store`,
//! `fail-delete` or `fail-load` is in the directory, that call fails (the app tests'
//! `store_fault`).

use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ferrum_vault::keystore::{KeyStore, KeyStoreError, MemoryKeyStore};
use zeroize::Zeroizing;

/// The variable that chooses a scripted run's store (see the module docs).
pub const VAR: &str = "FERRUM_TEST_KEYSTORE";

/// The default store's directory under a test's config directory.
pub fn default_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("test-keystore")
}

/// One item: the file `path` (absent: no item).
struct FileItem {
    path: PathBuf,
}

impl FileItem {
    fn failed(&self, what: &str, e: std::io::Error) -> KeyStoreError {
        KeyStoreError::Failed(format!("the test key store could not {what} its item ({})", e.kind()))
    }

    /// The call `which` ("store", "delete" or "load") fails while the file `fail-<which>` is in
    /// the store's directory (the app tests' `store_fault`; both items of the store).
    fn fault(&self, which: &str) -> Result<(), KeyStoreError> {
        let dir = self.path.parent().unwrap_or(Path::new("."));
        if dir.join(format!("fail-{which}")).exists() {
            return Err(KeyStoreError::Failed(format!("the test key store was told to fail a {which}")));
        }
        Ok(())
    }
}

impl KeyStore for FileItem {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        self.fault("load")?;
        match std::fs::read(&self.path) {
            Ok(v) => Ok(Some(Zeroizing::new(v))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(self.failed("read", e)),
        }
    }

    /// Written beside and renamed over, so another process never reads half an item. The
    /// directory is made 0700 and the temporary file is new (`create_new`, never a file or a
    /// link that was there), 0600, on Unix.
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError> {
        self.fault("store")?;
        let dir = self.path.parent().unwrap_or(Path::new("."));
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(dir).map_err(|e| self.failed("write", e))?;
        let name = self.path.file_name().unwrap_or(OsStr::new("item")).to_string_lossy();
        let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
        // a leftover of a crashed process with the same id
        let _ = std::fs::remove_file(&tmp);
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let written = o.open(&tmp).and_then(|mut f| f.write_all(value).and_then(|_| f.sync_all()));
        if let Err(e) = written.and_then(|_| std::fs::rename(&tmp, &self.path)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(self.failed("write", e));
        }
        Ok(())
    }

    fn delete(&self) -> Result<bool, KeyStoreError> {
        self.fault("delete")?;
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(self.failed("delete", e)),
        }
    }

    fn name(&self) -> String {
        format!("the test key store's item \"{}\"", self.path.file_name().unwrap_or_default().to_string_lossy())
    }
}

/// A directory-backed store: the item is the file `current` in `dir`, with the item of before
/// the rename to Vault (`legacy`) behind it, as `MigratingKeyStore::os` has.
pub struct FileKeyStore {
    current: FileItem,
    legacy: FileItem,
}

impl FileKeyStore {
    pub fn new(dir: &Path) -> Self {
        FileKeyStore { current: FileItem { path: dir.join("current") }, legacy: FileItem { path: dir.join("legacy") } }
    }
}

impl KeyStore for FileKeyStore {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        self.current.load()
    }
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError> {
        self.current.store(value)
    }
    fn delete(&self) -> Result<bool, KeyStoreError> {
        self.current.delete()
    }
    fn legacy(&self) -> Option<&dyn KeyStore> {
        Some(&self.legacy)
    }
    fn name(&self) -> String {
        self.current.name()
    }
}

/// The store of a scripted debug run: `var` is `FERRUM_TEST_KEYSTORE`, `config_dir` is
/// `FERRUM_CONFIG_DIR`, `by_default` says whether a run without the variable has a store
/// (`cfg!(windows)`). Never the OS store, whatever the arguments.
pub fn choose(var: Option<&OsStr>, config_dir: Option<&Path>, by_default: bool) -> Arc<dyn KeyStore> {
    match choose_dir(var, config_dir, by_default) {
        Ok(dir) => Arc::new(FileKeyStore::new(&dir)),
        Err(why) => Arc::new(MemoryKeyStore::unavailable(why)),
    }
}

/// What [`choose`] chooses: the directory of a [`FileKeyStore`] (the app then offers the
/// passphrase switch: `super::store_offered`), or why there is no store.
pub fn choose_dir(var: Option<&OsStr>, config_dir: Option<&Path>, by_default: bool) -> Result<PathBuf, &'static str> {
    match var {
        Some(v) if v == "none" => Err("the test asked for no key store"),
        Some(v) if !v.is_empty() && Path::new(v).is_absolute() => Ok(PathBuf::from(v)),
        Some(v) if !v.is_empty() => Err("FERRUM_TEST_KEYSTORE is not an absolute path: no key store"),
        _ => match config_dir {
            Some(cfg) if by_default => Ok(default_dir(cfg)),
            Some(_) => Err("a scripted test run has no key store on this system"),
            None => Err("a scripted test run without FERRUM_CONFIG_DIR has no key store"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_stores_on_one_directory_share_their_items() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (FileKeyStore::new(d.path()), FileKeyStore::new(d.path()));
        assert_eq!(a.load().unwrap(), None);
        a.store(b"first").unwrap();
        assert_eq!(b.load().unwrap().as_deref().map(|v| &v[..]), Some(&b"first"[..]), "another process's store sees it");
        b.store(b"second").unwrap();
        assert_eq!(a.load().unwrap().as_deref().map(|v| &v[..]), Some(&b"second"[..]));
        assert_eq!(a.legacy().unwrap().load().unwrap(), None, "the legacy item is its own");
        b.legacy().unwrap().store(b"old").unwrap();
        assert_eq!(a.legacy().unwrap().load().unwrap().as_deref().map(|v| &v[..]), Some(&b"old"[..]));
        assert!(a.delete().unwrap());
        assert!(!b.delete().unwrap());
        assert_eq!(b.load().unwrap(), None);
        assert!(!a.name().contains("second") && !a.name().contains(&*d.path().to_string_lossy()), "the name holds no value and no path");
        let left: Vec<_> = std::fs::read_dir(d.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, vec![std::ffi::OsString::from("legacy")], "no temporary file is left");
    }

    /// The files `fail-store`, `fail-delete` and `fail-load` in the store's directory make
    /// that call fail, for both items, while they exist (the app
    /// tests' `store_fault`); the item is left as it was and the error names no path or value.
    #[test]
    fn a_fault_file_fails_its_call_while_it_exists() {
        let d = tempfile::tempdir().unwrap();
        let ks = FileKeyStore::new(d.path());
        ks.store(b"zq7canary-one").unwrap();
        ks.legacy().unwrap().store(b"zq7canary-old").unwrap();
        let failed = |r: Result<(), KeyStoreError>| match r {
            Err(KeyStoreError::Failed(m)) => {
                assert!(!m.contains("zq7canary") && !m.contains(&*d.path().to_string_lossy()), "{m}");
            }
            other => panic!("not a failure: {other:?}"),
        };
        let fault = |which: &str, on: bool| {
            let p = d.path().join(format!("fail-{which}"));
            if on { std::fs::write(p, b"").unwrap() } else { std::fs::remove_file(p).unwrap() }
        };

        fault("load", true);
        failed(ks.load().map(|_| ()));
        failed(ks.legacy().unwrap().load().map(|_| ()));
        ks.store(b"zq7canary-two").unwrap();
        fault("load", false);
        assert_eq!(ks.load().unwrap().as_deref().map(|v| &v[..]), Some(&b"zq7canary-two"[..]), "only load failed");

        fault("store", true);
        failed(ks.store(b"zq7canary-three"));
        failed(ks.legacy().unwrap().store(b"zq7canary-three"));
        assert_eq!(ks.load().unwrap().as_deref().map(|v| &v[..]), Some(&b"zq7canary-two"[..]), "the item is unchanged");
        fault("store", false);

        fault("delete", true);
        failed(ks.delete().map(|_| ()));
        failed(ks.legacy().unwrap().delete().map(|_| ()));
        assert!(ks.load().unwrap().is_some() && ks.legacy().unwrap().load().unwrap().is_some(), "both items are kept");
        fault("delete", false);
        assert!(ks.delete().unwrap());
        assert!(ks.legacy().unwrap().delete().unwrap());
        assert_eq!(ks.load().unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn an_item_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        FileKeyStore::new(d.path()).store(b"k").unwrap();
        let mode = std::fs::metadata(d.path().join("current")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let made = d.path().join("made").join("here");
        FileKeyStore::new(&made).store(b"k").unwrap();
        assert_eq!(std::fs::metadata(&made).unwrap().permissions().mode() & 0o777, 0o700, "the directory it makes");
    }

    /// Every combination gives a test store; by default (Windows) with a config directory it is
    /// the directory's file store, shared with the harness.
    #[test]
    fn the_choice_never_reaches_the_os_store() {
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join("cfg");
        let unavailable = |ks: Arc<dyn KeyStore>| matches!(ks.load(), Err(KeyStoreError::Unavailable(_)));
        assert!(unavailable(choose(Some(OsStr::new("none")), Some(&cfg), true)));
        assert!(unavailable(choose(None, Some(&cfg), false)), "not Windows: no store by default");
        assert!(unavailable(choose(None, None, true)), "no config directory: no store");
        let other = d.path().join("ks");
        choose(Some(other.as_os_str()), Some(&cfg), false).store(b"x").unwrap();
        assert!(other.join("current").is_file(), "the variable's directory");
        choose(None, Some(&cfg), true).store(b"y").unwrap();
        assert!(default_dir(&cfg).join("current").is_file(), "the config directory's default store");
        assert!(unavailable(choose(Some(OsStr::new("relative/ks")), Some(&cfg), true)), "a relative directory: no store");
        assert!(!std::path::Path::new("relative").exists());
        choose(Some(OsStr::new("")), Some(&cfg), true).store(b"z").unwrap();
        assert_eq!(std::fs::read(default_dir(&cfg).join("current")).unwrap(), b"z", "an empty value is the default");
    }
}
