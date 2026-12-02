//! The OS credential store behind a trait: the vault asks it for
//! the ONE item, the vault key, and never knows which store answers. [`OsKeyStore`] is the
//! real one (`ferrum_platform::keystore`: Windows Credential Manager, macOS Keychain; Linux
//! builds have no Secret Service client, see that module); [`MemoryKeyStore`] is the fake
//! the tests use.

use std::sync::Mutex;

use zeroize::{Zeroize, Zeroizing};

pub use ferrum_platform::keystore::Error as KeyStoreError;

/// The OS item: service `Ferrum Connections`, account `vault-key-v1`. The service name
/// predates the rename to Vault and is kept: changing it would orphan the key
pub const SERVICE: &str = "Ferrum Connections";
pub const ACCOUNT: &str = "vault-key-v1";

/// One item in a credential store. Every call may block (a D-Bus call, a Keychain prompt):
/// call it on the vault service thread.
pub trait KeyStore: Send + Sync {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError>;
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError>;
    fn delete(&self) -> Result<bool, KeyStoreError>;
}

/// The system's store (see the module docs).
#[derive(Debug, Clone)]
pub struct OsKeyStore {
    pub service: String,
    pub account: String,
}

impl Default for OsKeyStore {
    fn default() -> Self {
        OsKeyStore { service: SERVICE.into(), account: ACCOUNT.into() }
    }
}

impl KeyStore for OsKeyStore {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        ferrum_platform::keystore::read(&self.service, &self.account).map(|v| v.map(Zeroizing::new))
    }
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError> {
        ferrum_platform::keystore::write(&self.service, &self.account, value)
    }
    fn delete(&self) -> Result<bool, KeyStoreError> {
        ferrum_platform::keystore::delete(&self.service, &self.account)
    }
}

/// An in-memory store for tests: it can be unavailable (no Secret Service) or fail writes.
#[derive(Default)]
pub struct MemoryKeyStore {
    item: Mutex<Option<Vec<u8>>>,
    unavailable: Option<String>,
    fail_store: std::sync::atomic::AtomicBool,
}

impl MemoryKeyStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// A store that answers like a system without a keyring.
    pub fn unavailable(why: &str) -> Self {
        MemoryKeyStore { unavailable: Some(why.into()), ..Default::default() }
    }

    /// Make the next `store` calls fail (`true`) or work again.
    pub fn fail_store(&self, on: bool) {
        self.fail_store.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// The raw item (tests compare keys).
    pub fn raw(&self) -> Option<Vec<u8>> {
        self.item.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn check(&self) -> Result<(), KeyStoreError> {
        match &self.unavailable {
            Some(w) => Err(KeyStoreError::Unavailable(w.clone())),
            None => Ok(()),
        }
    }
}

impl std::fmt::Debug for MemoryKeyStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MemoryKeyStore {{ set: {}, unavailable: {:?} }}", self.raw().is_some(), self.unavailable)
    }
}

impl KeyStore for MemoryKeyStore {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        self.check()?;
        Ok(self.item.lock().unwrap_or_else(|e| e.into_inner()).clone().map(Zeroizing::new))
    }
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError> {
        self.check()?;
        if self.fail_store.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(KeyStoreError::Failed("refused by the test".into()));
        }
        let mut g = self.item.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = g.as_mut() {
            old.zeroize();
        }
        *g = Some(value.to_vec());
        Ok(())
    }
    fn delete(&self) -> Result<bool, KeyStoreError> {
        self.check()?;
        let mut g = self.item.lock().unwrap_or_else(|e| e.into_inner());
        let had = g.is_some();
        if let Some(old) = g.as_mut() {
            old.zeroize();
        }
        *g = None;
        Ok(had)
    }
}

/// How a new vault will be protected (fallback order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Setup {
    /// The store answers: its item holds the vault key.
    KeyStore,
    /// No usable store: the section shows "No system keyring was found. Protect the vault
    /// with a passphrase" and Set Passphrase....
    Passphrase { why: String },
}

/// Probe `ks` (one read) and say which form a new vault takes. A store that answers with
/// an error other than "unavailable" also leads to the passphrase form, with its reason.
pub fn setup(ks: &dyn KeyStore) -> Setup {
    match ks.load() {
        Ok(_) => Setup::KeyStore,
        Err(e) => Setup::Passphrase { why: e.to_string() },
    }
}
