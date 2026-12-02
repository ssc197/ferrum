//! The files under `<config>/vault/`: the directory is
//! private (0700 / the profile's ACL), every file is written as a new private file (0600)
//! and renamed over the old one. `connections.json` and `folders.json` hold no secret;
//! `vault.bin` is [`crate::vault_file`]'s. Before the rename to Vault the directory was
//! `<config>/connections/`: [`VaultDir::open`] moves it ([`choose_dir`]).

use std::fmt;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::model::{Connections, Folders, ModelError};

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
/// * `vault` absent, `connections` a directory: ONE rename of the directory in the same
///   parent (no copy, no merge). It fails (a file held open on Windows, permissions): the
///   legacy directory is used for this run and the next start tries again. It fails
///   because `vault` exists now (another process moved it first): `vault`.
/// * Both exist: `vault`; `connections` is left as it is, with a warning naming both.
/// * Either is a symbolic link: nothing is moved; the path is used as before the rename
///   (a linked vault directory is then refused by [`VaultDir::open`], as it always was).
/// * Neither: `vault` (made by the caller).
///
/// Reads only names and metadata: nothing inside either directory is opened.
pub fn choose_dir(config_dir: &Path) -> Choice {
    let new = config_dir.join(DIR_NAME);
    let old = config_dir.join(LEGACY_DIR_NAME);
    let use_new = |notice: Option<String>| Choice { root: new.clone(), legacy: false, notice };
    let use_old = |notice: String| Choice { root: old.clone(), legacy: true, notice: Some(notice) };
    let both = || {
        let (n, o) = (new.display(), old.display());
        if matches!(entry(&old), Entry::Absent) { None } else { Some(format!("{n} and {o} both exist: {n} is used and {o} is left as it is")) }
    };
    match entry(&new) {
        Entry::Absent => {}
        Entry::Link => return use_new(Some(format!("{} is a symbolic link: nothing is moved", new.display()))),
        _ => return use_new(both()),
    }
    match entry(&old) {
        Entry::Absent | Entry::Other => use_new(None),
        Entry::Link => use_old(format!("{} is a symbolic link: it is not moved to {} and is used as it is", old.display(), new.display())),
        // Making `vault` beside a directory that may hold the vault would hide it.
        Entry::Unknown(e) => use_old(format!("{} could not be checked ({e}): it is not moved to {}", old.display(), new.display())),
        Entry::Dir => match rename_dir(&old, &new) {
            Ok(()) => {
                ferrum_platform::private::sync_dir(config_dir);
                log::info!("vault: moved {} to {}", old.display(), new.display());
                use_new(None)
            }
            Err(e) => match entry(&new) {
                Entry::Absent => use_old(format!(
                    "{} could not be moved to {} ({e}); it is used for this run and the move is tried again on the next start",
                    old.display(),
                    new.display()
                )),
                // Another process moved it first.
                _ => use_new(both()),
            },
        },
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
    pub fn open(config_dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(config_dir)?;
        let c = choose_dir(config_dir);
        if let Some(n) = &c.notice {
            log::warn!("vault: {n}");
        }
        ferrum_platform::private::ensure_private_dir(&c.root)?;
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
        let cd = VaultDir::open(&d.path().join("config")).unwrap();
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
        let cd = VaultDir::open(d.path()).unwrap();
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
