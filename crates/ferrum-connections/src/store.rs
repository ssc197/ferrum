//! The files under `<config>/connections/`: the directory is
//! private (0700 / the profile's ACL), every file is written as a new private file (0600)
//! and renamed over the old one. `connections.json` and `folders.json` hold no secret;
//! `vault.bin` is [`crate::vault`]'s.

use std::fmt;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::model::{Connections, Folders, ModelError};

pub const DIR_NAME: &str = "connections";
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

/// `<config>/connections/`.
#[derive(Debug, Clone)]
pub struct ConnectionsDir {
    root: PathBuf,
}

impl ConnectionsDir {
    /// Make (or check) `<config_dir>/connections/` as a private directory.
    pub fn open(config_dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(config_dir)?;
        let root = config_dir.join(DIR_NAME);
        ferrum_platform::private::ensure_private_dir(&root)?;
        Ok(ConnectionsDir { root })
    }

    /// The directory (the vault lives here too: [`crate::vault::Vault::open`]).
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
        crate::vault::write_atomic(&self.root, file, &b)?;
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
        let cd = ConnectionsDir::open(&d.path().join("config")).unwrap();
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
        let cd = ConnectionsDir::open(d.path()).unwrap();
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
