//! The files under `<config>/vault/`: the directory is
//! private (0700 / the profile's ACL), every file is written as a new private file (0600)
//! and renamed over the old one. `connections.json` and `folders.json` hold no secret;
//! `vault.bin` is [`crate::vault_file`]'s. Before the rename to Vault the directory was
//! `<config>/connections/`: [`VaultDir::open`] moves it ([`choose_dir`]).

use std::fmt;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::keystore::{KeyStore, KeyStoreError, LEGACY_SERVICE, SERVICE};
use crate::model::{Connections, Folders, ModelError};
use crate::vault_file::{KeyCheck, KeyKind, VaultFile};

pub const DIR_NAME: &str = "vault";
/// The directory of the builds before the rename to Vault ([`choose_dir`]).
pub const LEGACY_DIR_NAME: &str = "connections";
pub const CONNECTIONS_FILE: &str = "connections.json";
pub const FOLDERS_FILE: &str = "folders.json";
const MAX_JSON: u64 = 16 * 1024 * 1024;

#[derive(Debug)]
pub enum StoreError {
    Io(io::Error),
    /// The file does not read as JSON of the expected shape; it is left as it is.
    Damaged { file: &'static str, why: String },
    Invalid(ModelError),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Io(e) => write!(f, "{e}"),
            StoreError::Damaged { file, why } => write!(f, "{file} could not be read: {why}"),
            StoreError::Invalid(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<io::Error> for StoreError {
    fn from(e: io::Error) -> Self {
        StoreError::Io(e)
    }
}

/// What is at a path, not following a link.
enum Entry {
    Absent,
    Dir,
    Link,
    Other,
    Unknown(io::Error),
}

fn entry(p: &Path) -> Entry {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.file_type().is_symlink() => Entry::Link,
        Ok(m) if m.is_dir() => Entry::Dir,
        Ok(_) => Entry::Other,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Entry::Absent,
        Err(e) => Entry::Unknown(e),
    }
}

/// Log `n` as a warning once per process (a `VaultDir::open` that fails is tried again at
/// every command).
fn warn_once(n: &str) {
    static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.iter().any(|s| s == n) {
        log::warn!("vault: {n}");
        seen.push(n.to_string());
    }
}

/// The directory [`VaultDir::open`] uses ([`choose_dir`]).
#[derive(Debug)]
pub struct Choice {
    pub root: PathBuf,
    /// `root` is the legacy directory (it was not moved).
    pub legacy: bool,
    /// The warning to log, naming the paths; None when all went as planned.
    pub notice: Option<String>,
}

/// Pick the vault directory in `config_dir`, moving the legacy one:
///
/// * `vault` absent, `connections` a directory: first the key ([`secure_the_key`]): when
///   `connections` holds a key-store vault (or a file whose header does not read) and the
///   item under [`LEGACY_SERVICE`] exists, the key must be safe under [`SERVICE`] before
///   the directory can be seen as moved. If it is not, or the answer is unknown (a file
///   that could not be read), the directory stays and is used for this run. Then ONE rename
///   in the same parent (no copy, no merge). It fails (a file held open on Windows,
///   permissions): the legacy directory this run, tried again next start. It fails because
///   `vault` exists now (another process moved it first): `vault`.
/// * `vault` a directory with no content but an empty `log/` and a lock file, beside a
///   legacy directory: those and `vault` are removed (`remove_file`, `remove_dir`), then the
///   move as above. Anything else in it: nothing removed.
/// * `connections` an empty directory beside a used `vault`: removed (`remove_dir`), silently.
/// * Both exist otherwise: `vault`; `connections` is left as it is, with a notice naming
///   both, and saying so when the vault file is in the old one.
/// * Either is a symbolic link, or `vault` is not a directory: nothing is moved; the path
///   is used as before the rename (then refused by [`VaultDir::open`], as it always was).
/// * Neither: `vault` (made by the caller).
///
/// Reads names, metadata, the legacy vault file and the two key items; nothing in either
/// directory is written, and nothing is left open, before the rename.
pub fn choose_dir(config_dir: &Path, ks: &dyn KeyStore) -> Choice {
    let new = config_dir.join(DIR_NAME);
    let old = config_dir.join(LEGACY_DIR_NAME);
    let (n, o) = (new.display().to_string(), old.display().to_string());
    let use_new = |notice: Option<String>| Choice { root: new.clone(), legacy: false, notice };
    let use_old = |notice: String| Choice { root: old.clone(), legacy: true, notice: Some(notice) };
    let both = || {
        if matches!(entry(&old), Entry::Absent) {
            return None;
        }
        if matches!(entry(&old), Entry::Dir) && is_empty_dir(&old) && std::fs::remove_dir(&old).is_ok() {
            log::info!("vault: removed the empty {o}");
            return None;
        }
        let file = old.join(crate::vault_file::VAULT_FILE);
        if std::fs::symlink_metadata(new.join(crate::vault_file::VAULT_FILE)).is_err() && std::fs::symlink_metadata(&file).is_ok() {
            return Some(format!(
                "Two vault folders exist, and the vault file is in the old one: {}. Ferrum uses {n}, which has no vault file. Move {n} away to use the vault in {o}.",
                file.display()
            ));
        }
        Some(format!("Two vault folders exist: {n} is used and {o} is left as it is. Move one of them away to stop this message."))
    };
    match entry(&new) {
        Entry::Absent => {}
        Entry::Link => return use_new(Some(format!("The vault folder {n} is a symbolic link, which Ferrum does not use. Nothing was moved."))),
        Entry::Other => return use_new(Some(format!("{n} is not a directory, so the vault cannot be opened. Nothing was moved; move that file away."))),
        Entry::Dir if matches!(entry(&old), Entry::Dir) && remove_leftovers(&new) => {
            log::info!("vault: removed the empty {n} to move {o} in its place");
        }
        _ => return use_new(both()),
    }
    match entry(&old) {
        Entry::Absent | Entry::Other => use_new(None),
        Entry::Link => use_old(format!("The vault folder {o} is a symbolic link, which Ferrum does not use. It was not moved to {n}.")),
        // Making `vault` beside a directory that may hold the vault would hide it.
        Entry::Unknown(e) => use_old(format!("The vault folder {o} could not be checked ({e}). It was not moved to {n}.")),
        Entry::Dir => {
            if let Err(why) = secure_the_key(&old, ks) {
                return use_old(match why {
                    NotMoved::Mismatch => crate::keystore::mismatch_notice(),
                    NotMoved::Because(why) => format!("The vault folder {o} was not moved to {n}: {why}. It is used as it is for now; the move is tried again at the next start."),
                });
            }
            match rename_dir(&old, &new) {
                Ok(()) => {
                    ferrum_platform::private::sync_dir(config_dir);
                    log::info!("vault: moved {o} to {n}");
                    use_new(None)
                }
                Err(e) => match entry(&new) {
                    Entry::Absent => use_old(format!("The vault folder {o} could not be moved to {n} ({e}). It is used as it is for now; the move is tried again at the next start.")),
                    // Another process moved it first.
                    _ => use_new(both()),
                },
            }
        }
    }
}

fn is_empty_dir(p: &Path) -> bool {
    std::fs::read_dir(p).is_ok_and(|mut d| d.next().is_none())
}

/// `dir` holds nothing but an empty `log/` and a lock file (what a run that never made a
/// vault leaves): remove those and `dir`. False, with nothing else removed, when anything
/// else is there or a removal fails.
fn remove_leftovers(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    let mut names = Vec::new();
    for e in rd {
        let Ok(e) = e else { return false };
        names.push(e.file_name());
    }
    let lock = std::ffi::OsStr::new(crate::vault_file::LOCK_FILE);
    let log = std::ffi::OsStr::new("log");
    for name in &names {
        let p = dir.join(name);
        let ok = if name == lock {
            matches!(entry(&p), Entry::Other)
        } else if name == log {
            matches!(entry(&p), Entry::Dir) && is_empty_dir(&p)
        } else {
            false
        };
        if !ok {
            return false;
        }
    }
    for name in &names {
        let p = dir.join(name);
        let r = if name == lock { std::fs::remove_file(&p) } else { std::fs::remove_dir(&p) };
        if r.is_err() {
            return false;
        }
    }
    std::fs::remove_dir(dir).is_ok()
}

/// Why [`secure_the_key`] keeps the legacy directory.
enum NotMoved {
    /// The vault opens only with the legacy item and the new item differs: the user is told
    /// which entry to remove ([`crate::keystore::mismatch_notice`]).
    Mismatch,
    Because(String),
}

/// Before the legacy directory `old` moves: make sure the key of its vault is under
/// [`SERVICE`]. A copy only: the legacy item is deleted later, once a key opened the vault
/// in the new folder. Err: the reason not to move (no key material in it).
fn secure_the_key(old: &Path, ks: &dyn KeyStore) -> Result<(), NotMoved> {
    let Some(legacy) = ks.legacy() else { return Ok(()) };
    if matches!(VaultFile::probe(old), Ok(None) | Ok(Some(KeyKind::Passphrase))) {
        return Ok(());
    }
    let unreadable = || NotMoved::Because("its vault file could not be read".into());
    let item = match legacy.load() {
        Ok(item) => item,
        // No key store under that name (a Linux build): there is no legacy item. A present
        // new item and a file that cannot be read still keep the folder.
        Err(KeyStoreError::Unavailable(_)) => {
            if let Ok(Some(cur)) = ks.load()
                && VaultFile::check_key_item(old, &cur) == KeyCheck::Unreadable
            {
                return Err(unreadable());
            }
            return Ok(());
        }
        Err(e) => return Err(NotMoved::Because(format!("the key under \"{LEGACY_SERVICE}\" could not be read ({e})"))),
    };
    let Some(item) = item else { return Ok(()) };
    match ks.load().map_err(|e| NotMoved::Because(format!("the key under \"{SERVICE}\" could not be read ({e})")))? {
        Some(cur) if cur[..] == item[..] => Ok(()),
        // Never overwritten here. It moves only on a definite answer: the new item opens
        // the vault, or the file was read and the legacy item does not open it either.
        Some(cur) => match VaultFile::check_key_item(old, &cur) {
            KeyCheck::Opens => Ok(()),
            KeyCheck::Unreadable => Err(unreadable()),
            KeyCheck::DoesNotOpen => match VaultFile::check_key_item(old, &item) {
                KeyCheck::DoesNotOpen => Ok(()),
                KeyCheck::Unreadable => Err(unreadable()),
                KeyCheck::Opens => Err(NotMoved::Mismatch),
            },
        },
        None => {
            ks.store(&item).map_err(|e| NotMoved::Because(format!("its key could not be copied to \"{SERVICE}\" ({e})")))?;
            match ks.load() {
                Ok(Some(back)) if back[..] == item[..] => Ok(()),
                Ok(_) => Err(NotMoved::Because(format!("its key copied to \"{SERVICE}\" did not read back the same"))),
                Err(e) => Err(NotMoved::Because(format!("its key copied to \"{SERVICE}\" could not be read back ({e})"))),
            }
        }
    }
}

/// Rename the directory `from` to `to` in one step, never replacing an existing `to`
/// where the system can say so (Linux `RENAME_NOREPLACE`, Windows `MoveFileExW` without
/// `MOVEFILE_REPLACE_EXISTING`). Elsewhere `rename(2)`, which replaces at most an EMPTY
/// directory and fails on any other. Never the copy fallbacks of
/// `ferrum_platform::fsx::rename_noreplace`: a directory is moved whole or not at all.
fn rename_dir(from: &Path, to: &Path) -> io::Result<()> {
    match ferrum_platform::fsx::rename_noreplace_native(from, to) {
        Err(e) if e.kind() == io::ErrorKind::Unsupported => std::fs::rename(from, to),
        r => r,
    }
}

/// `<config>/vault/` (or, for a run whose move failed, `<config>/connections/`).
#[derive(Debug, Clone)]
pub struct VaultDir {
    root: PathBuf,
    config: PathBuf,
    legacy: bool,
    notice: Option<String>,
}

impl VaultDir {
    /// Pick the directory ([`choose_dir`]: the legacy one is moved first, before anything
    /// in it is opened), log its warning, and make (or check) it as a private directory.
    /// Blocks on file IO: the vault service thread only.
    pub fn open(config_dir: &Path, ks: &dyn KeyStore) -> io::Result<Self> {
        std::fs::create_dir_all(config_dir)?;
        let c = choose_dir(config_dir, ks);
        Self::open_chosen(config_dir, c, ks)
    }

    /// The second half of [`VaultDir::open`] (public for tests of the race below): log the
    /// choice's warning, then make (or check) the directory. The legacy directory is only
    /// checked, never made: when another process moved it away between the failed rename
    /// and this check, the choice is made again (it then finds `vault`).
    pub fn open_chosen(config_dir: &Path, mut c: Choice, ks: &dyn KeyStore) -> io::Result<Self> {
        if c.legacy {
            match ferrum_platform::private::check_private_dir(&c.root) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => c = choose_dir(config_dir, ks),
                r => r?,
            }
        }
        if let Some(n) = &c.notice {
            warn_once(n);
        }
        if c.legacy {
            ferrum_platform::private::check_private_dir(&c.root)?;
        } else {
            ferrum_platform::private::ensure_private_dir(&c.root)?;
        }
        Ok(VaultDir { root: c.root, config: config_dir.to_path_buf(), legacy: c.legacy, notice: c.notice })
    }

    /// The warning [`VaultDir::open`] logged, if any.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// This run uses the legacy directory (its move failed, or it is a link).
    pub fn is_legacy(&self) -> bool {
        self.legacy
    }

    /// This run uses the legacy directory and `<config>/vault` exists now: another process
    /// moved it. The caller opens the directory again.
    pub fn moved_away(&self) -> bool {
        self.legacy && !matches!(entry(&self.config.join(DIR_NAME)), Entry::Absent)
    }

    /// This run uses `<config>/vault` and `<config>/connections/vault.bin` exists beside it
    /// (both folders exist): no new vault is made then.
    pub fn legacy_vault_beside(&self) -> Option<PathBuf> {
        let p = self.config.join(LEGACY_DIR_NAME).join(crate::vault_file::VAULT_FILE);
        (!self.legacy && std::fs::symlink_metadata(&p).is_ok()).then_some(p)
    }

    /// The directory (the vault lives here too: [`crate::vault_file::VaultFile::open`]).
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn read_json<T: serde::de::DeserializeOwned + Default>(&self, file: &'static str) -> Result<T, StoreError> {
        let f = match ferrum_platform::private::open_private_read(&self.root.join(file)) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
            Err(e) => return Err(e.into()),
        };
        let mut b = Vec::new();
        f.take(MAX_JSON + 1).read_to_end(&mut b)?;
        if b.len() as u64 > MAX_JSON {
            return Err(StoreError::Damaged { file, why: "larger than 16 MiB".into() });
        }
        serde_json::from_slice(&b).map_err(|e| StoreError::Damaged { file, why: e.to_string() })
    }

    fn write_json<T: serde::Serialize>(&self, file: &str, v: &T) -> Result<(), StoreError> {
        let mut b = serde_json::to_vec_pretty(v).map_err(|e| StoreError::Io(io::Error::other(e)))?;
        b.push(b'\n');
        crate::vault_file::write_atomic(&self.root, file, &b)?;
        Ok(())
    }

    /// `connections.json`; an empty model when there is none.
    pub fn load_connections(&self) -> Result<Connections, StoreError> {
        let c: Connections = self.read_json(CONNECTIONS_FILE)?;
        c.validate().map_err(StoreError::Invalid)?;
        Ok(c)
    }

    /// Validate and write `connections.json`.
    pub fn save_connections(&self, c: &Connections) -> Result<(), StoreError> {
        c.validate().map_err(StoreError::Invalid)?;
        self.write_json(CONNECTIONS_FILE, c)
    }

    pub fn load_folders(&self) -> Result<Folders, StoreError> {
        self.read_json(FOLDERS_FILE)
    }

    pub fn save_folders(&self, f: &Folders) -> Result<(), StoreError> {
        self.write_json(FOLDERS_FILE, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Auth, Environment, Instance, Reference, Template};

    fn template() -> Template {
        serde_json::from_value(serde_json::json!({
            "name": "stripe", "base_url": "https://api.stripe.com",
            "environments": [{"name": "test"}, {"name": "live", "protected": true}],
            "auth": {"scheme": "bearer"}
        }))
        .unwrap()
    }

    #[test]
    fn round_trip_and_private_files() {
        let d = tempfile::tempdir().unwrap();
        let cd = VaultDir::open(&d.path().join("config"), &crate::keystore::MemoryKeyStore::new()).unwrap();
        assert_eq!(cd.load_connections().unwrap(), Connections::default());
        let mut c = Connections::default();
        c.add_template(template()).unwrap();
        c.upsert_instance(Instance::new(&Reference::parse("stripe/live").unwrap())).unwrap();
        cd.save_connections(&c).unwrap();
        assert_eq!(cd.load_connections().unwrap(), c);
        let mut f = Folders::default();
        f.set_on("/w", "stripe", true);
        cd.save_folders(&f).unwrap();
        assert_eq!(cd.load_folders().unwrap(), f);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(cd.root()), 0o700);
            assert_eq!(mode(&cd.root().join(CONNECTIONS_FILE)), 0o600);
            assert_eq!(mode(&cd.root().join(FOLDERS_FILE)), 0o600);
        }
        // No temporary file is left.
        let mut names: Vec<_> = std::fs::read_dir(cd.root()).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, vec![CONNECTIONS_FILE, FOLDERS_FILE]);
    }

    #[test]
    fn invalid_model_is_not_written_and_damaged_file_is_reported() {
        let d = tempfile::tempdir().unwrap();
        let cd = VaultDir::open(d.path(), &crate::keystore::MemoryKeyStore::new()).unwrap();
        let mut c = Connections::default();
        let mut t = template();
        t.auth = Auth::None;
        t.environments.push(Environment::new("test"));
        c.templates.push(t);
        assert!(cd.save_connections(&c).is_err());
        assert!(!cd.root().join(CONNECTIONS_FILE).exists());
        std::fs::write(cd.root().join(CONNECTIONS_FILE), b"{not json").unwrap();
        assert!(matches!(cd.load_connections(), Err(StoreError::Damaged { .. })));
        assert_eq!(std::fs::read(cd.root().join(CONNECTIONS_FILE)).unwrap(), b"{not json");
    }
}
