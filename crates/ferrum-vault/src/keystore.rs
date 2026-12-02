//! The OS credential store behind a trait: the vault asks it for
//! the ONE item, the vault key, and never knows which store answers. [`OsKeyStore`] is the
//! real one (`ferrum_platform::keystore`: Windows Credential Manager, macOS Keychain; Linux
//! builds have no Secret Service client, see that module); [`MemoryKeyStore`] is the fake
//! the tests use.

use std::sync::{Arc, Mutex};

use zeroize::{Zeroize, Zeroizing};

pub use ferrum_platform::keystore::Error as KeyStoreError;

/// The OS item: service `Ferrum Vault`, account `vault-key-v1`.
pub const SERVICE: &str = "Ferrum Vault";
/// The service of the builds before the rename to Vault, same account. Its item is only
/// read, and deleted once a verified copy is under [`SERVICE`]
pub const LEGACY_SERVICE: &str = "Ferrum Connections";
pub const ACCOUNT: &str = "vault-key-v1";

/// One item in a credential store. Every call may block (a D-Bus call, a Keychain prompt):
/// call it on the vault service thread.
pub trait KeyStore: Send + Sync {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError>;
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError>;
    fn delete(&self) -> Result<bool, KeyStoreError>;

    /// The item of before the rename, which [`crate::vault_file::VaultFile::open`] tries
    /// when this one is missing or does not open the vault ([`MigratingKeyStore`]). None:
    /// there is no such item.
    fn legacy(&self) -> Option<&dyn KeyStore> {
        None
    }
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

/// The vault key's item with the item of before the rename behind it.
/// `load`, `store` and `delete` are the current item's: a new vault and a key rotation
/// write only [`SERVICE`]. The legacy item is read by `store::choose_dir`, which copies it
/// to [`SERVICE`] (never over an existing item) before the folder of before the rename
/// moves, and by [`crate::vault_file::VaultFile::open`], which deletes it only after a key
/// opened the vault: see [`move_legacy`] and [`drop_legacy_copy`]. A probe ([`setup`])
/// reads the current item only and moves nothing.
pub struct MigratingKeyStore {
    current: Arc<dyn KeyStore>,
    legacy: Arc<dyn KeyStore>,
}

impl MigratingKeyStore {
    pub fn new(current: Arc<dyn KeyStore>, legacy: Arc<dyn KeyStore>) -> Self {
        MigratingKeyStore { current, legacy }
    }

    /// The OS items of `account`: [`SERVICE`], with [`LEGACY_SERVICE`] behind it.
    pub fn os(account: &str) -> Self {
        MigratingKeyStore::new(
            Arc::new(OsKeyStore { service: SERVICE.into(), account: account.into() }),
            Arc::new(OsKeyStore { service: LEGACY_SERVICE.into(), account: account.into() }),
        )
    }
}

impl std::fmt::Debug for MigratingKeyStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MigratingKeyStore")
    }
}

impl KeyStore for MigratingKeyStore {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        self.current.load()
    }
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError> {
        self.current.store(value)
    }
    /// The current item, and the legacy one when it holds the same key (the copy of an
    /// unfinished move); a legacy item with another value is not this key and is left.
    fn delete(&self) -> Result<bool, KeyStoreError> {
        let value = self.current.load()?;
        let had = self.current.delete()?;
        if let Some(v) = value {
            drop_legacy_copy(&*self.legacy, &v);
        }
        Ok(had)
    }
    fn legacy(&self) -> Option<&dyn KeyStore> {
        Some(&*self.legacy)
    }
}

/// The legacy item's `value` opened the vault and `current` has no item: copy it, read
/// it back, compare, and only then delete the legacy item. A failure at any step leaves
/// the legacy item as it is (the vault is open with its key for this run either way) and
/// the next open tries again. Logs name the items, never a value. Without `delete` (the
/// folder in use is the old one) the legacy item is kept after the check. True: the key is
/// under the current item (a failed delete of the legacy copy is finished by a later open).
pub(crate) fn move_legacy(current: &dyn KeyStore, legacy: &dyn KeyStore, value: &[u8], delete: bool) -> bool {
    if let Err(e) = current.store(value) {
        log::warn!("vault: the key could not be copied to the keyring item \"{SERVICE}\" ({e}); the item \"{LEGACY_SERVICE}\" is kept and used");
        return false;
    }
    match current.load() {
        Ok(Some(back)) if back[..] == value[..] => {}
        Ok(_) => {
            log::warn!("vault: the key copied to the keyring item \"{SERVICE}\" did not read back the same; the item \"{LEGACY_SERVICE}\" is kept and used");
            return false;
        }
        Err(e) => {
            log::warn!("vault: the key copied to the keyring item \"{SERVICE}\" could not be read back ({e}); the item \"{LEGACY_SERVICE}\" is kept and used");
            return false;
        }
    }
    if !delete {
        log::info!("vault: the key was copied to the keyring item \"{SERVICE}\"; \"{LEGACY_SERVICE}\" is kept while the old folder is in use");
        return true;
    }
    match legacy.delete() {
        Ok(_) => log::info!("vault: the key moved from the keyring item \"{LEGACY_SERVICE}\" to \"{SERVICE}\""),
        Err(e) => log::warn!("vault: the keyring item \"{LEGACY_SERVICE}\" could not be deleted ({e}); the next start deletes it"),
    }
    true
}

/// The current item's `value` opened the vault: a legacy item with the same value is the
/// copy an interrupted [`move_legacy`] left, and is deleted. One with another value (an
/// old build's own vault, a failed move followed by a rotation) is left as it is.
pub(crate) fn drop_legacy_copy(legacy: &dyn KeyStore, value: &[u8]) {
    match legacy.load() {
        Ok(Some(old)) if old[..] == value[..] => match legacy.delete() {
            Ok(_) => log::info!("vault: deleted the keyring item \"{LEGACY_SERVICE}\", a copy of \"{SERVICE}\""),
            Err(e) => log::warn!("vault: the keyring item \"{LEGACY_SERVICE}\" could not be deleted ({e}); the next start deletes it"),
        },
        Ok(Some(_)) => log::info!("vault: the keyring item \"{LEGACY_SERVICE}\" holds another key and is left as it is"),
        Ok(None) | Err(_) => {}
    }
}

/// The one message for a vault whose key opens only under the old name while the entry
/// under the new name does not match: what to remove, and what happens
/// meanwhile. No key material.
pub fn mismatch_notice() -> String {
    format!(
        "The vault opens with its key stored under the old name \"{LEGACY_SERVICE}\", and the newer entry \"{SERVICE}\" in the system keyring does not match it. Remove the \"{SERVICE}\" entry (Credential Manager on Windows, Keychain Access on macOS) and Ferrum finishes moving the vault to its new name at the next start; meanwhile the vault opens with the older entry."
    )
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
