//! The OS credential store behind a trait: the vault asks it for
//! its key's item and never knows which store answers. Each key-store vault has its own item,
//! named by a random id in the vault's header ([`KeyStore::vault_item`], account
//! `vault-key-v2-<id>`); vaults of before carry no id and use the shared item `vault-key-v1`,
//! which their first open moves to an item of their own. [`OsKeyStore`] is the
//! real one (`ferrum_platform::keystore`: Windows Credential Manager, macOS Keychain; Linux
//! builds have no Secret Service client, see that module); [`MemoryKeyStore`] is the fake
//! the tests use.

use std::sync::{Arc, Mutex};

use zeroize::{Zeroize, Zeroizing};

pub use ferrum_platform::keystore::Error as KeyStoreError;
/// This build has an OS store at all (Windows, macOS; Linux only with `keystore-secret-service`).
pub use ferrum_platform::keystore::HAS_BACKEND;

/// The OS items: service `Ferrum Vault`; account `vault-key-v2-<32 hex>` for a vault with its own
/// item ([`item_account`]), `vault-key-v1` for the shared item of the vaults of before.
pub const SERVICE: &str = "Ferrum Vault";
/// The service of the builds before the rename to Vault, same account. Its item is only
/// read, and deleted once a verified copy is under [`SERVICE`] ([`MigratingKeyStore`]).
pub const LEGACY_SERVICE: &str = "Ferrum Connections";
pub const ACCOUNT: &str = "vault-key-v1";

/// The id of a vault's own item: 16 random bytes, in the vault file's header.
pub type ItemId = [u8; 16];

/// The account of the vault's own item `id`: `vault-key-v2-<32 lowercase hex>`.
pub fn item_account(id: &ItemId) -> String {
    let mut s = String::from("vault-key-v2-");
    for b in id {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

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

    /// The item's name for a log line (service and account; never a value).
    fn name(&self) -> String {
        "a keyring item".into()
    }

    /// The vault this key was stored for could not be written after `store`: put back what
    /// the store replaced, where it can ([`BothItems`]). Nothing by default.
    fn abandon(&self) {}

    /// The own item of the vault whose header carries `id`: service [`SERVICE`], account
    /// [`item_account`]. None: this store is one item only (a test's store, or [`BothItems`],
    /// which writes the names an older build reads): every vault uses that item, and a vault
    /// made with it carries no id.
    fn vault_item(&self, _id: &ItemId) -> Option<Arc<dyn KeyStore>> {
        None
    }

    /// Does [`KeyStore::vault_item`] answer (a store with own items)?
    fn has_vault_items(&self) -> bool {
        false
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
    fn name(&self) -> String {
        format!("\"{}\" (account \"{}\")", self.service, self.account)
    }
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        count_os_call();
        ferrum_platform::keystore::read(&self.service, &self.account).map(|v| v.map(Zeroizing::new))
    }
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError> {
        count_os_call();
        ferrum_platform::keystore::write(&self.service, &self.account, value)
    }
    fn delete(&self) -> Result<bool, KeyStoreError> {
        count_os_call();
        ferrum_platform::keystore::delete(&self.service, &self.account)
    }
}

/// Calls of any [`OsKeyStore`] in this process (debug builds only: a scripted test run of the
/// app reports it in dump-state, and it must stay 0 there).
#[cfg(debug_assertions)]
static OS_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(debug_assertions)]
fn count_os_call() {
    OS_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(not(debug_assertions))]
fn count_os_call() {}

/// How many times this process called the OS store (debug builds only).
#[cfg(debug_assertions)]
pub fn os_calls() -> usize {
    OS_CALLS.load(std::sync::atomic::Ordering::SeqCst)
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
    /// The vaults' own items, by account ([`KeyStore::vault_item`]); None: no own items.
    own: Option<OwnItems>,
}

/// Makes the item of an account under [`SERVICE`].
pub type OwnItems = Arc<dyn Fn(&str) -> Arc<dyn KeyStore> + Send + Sync>;

impl MigratingKeyStore {
    /// The shared item `current` with `legacy` behind it; no own items (every vault uses
    /// `current`).
    pub fn new(current: Arc<dyn KeyStore>, legacy: Arc<dyn KeyStore>) -> Self {
        MigratingKeyStore { current, legacy, own: None }
    }

    /// [`MigratingKeyStore::new`], and each vault's own item made by `own` from its account.
    pub fn with_own_items(current: Arc<dyn KeyStore>, legacy: Arc<dyn KeyStore>, own: OwnItems) -> Self {
        MigratingKeyStore { current, legacy, own: Some(own) }
    }

    /// The OS items: the shared `account` under [`SERVICE`], with [`LEGACY_SERVICE`] behind it,
    /// and each vault's own item under [`SERVICE`].
    pub fn os(account: &str) -> Self {
        MigratingKeyStore::with_own_items(
            Arc::new(OsKeyStore { service: SERVICE.into(), account: account.into() }),
            Arc::new(OsKeyStore { service: LEGACY_SERVICE.into(), account: account.into() }),
            Arc::new(|account: &str| Arc::new(OsKeyStore { service: SERVICE.into(), account: account.into() }) as Arc<dyn KeyStore>),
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
    /// The current item only. The legacy item is deleted on two paths: the open of a vault
    /// in `vault/` after a key opened it there, and a put-back that restores a legacy item
    /// which was empty before a creation ([`BothItems::abandon`]).
    fn delete(&self) -> Result<bool, KeyStoreError> {
        self.current.delete()
    }
    fn legacy(&self) -> Option<&dyn KeyStore> {
        Some(&*self.legacy)
    }
    fn name(&self) -> String {
        self.current.name()
    }
    fn vault_item(&self, id: &ItemId) -> Option<Arc<dyn KeyStore>> {
        self.own.as_ref().map(|f| f(&item_account(id)))
    }
    fn has_vault_items(&self) -> bool {
        self.own.is_some()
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
        "The vault opens with the older keyring entry \"{LEGACY_SERVICE}\". The entry \"{SERVICE}\" does not match this vault; it may be the only key of a vault folder that was moved aside, or of a file named vault.bin.damaged-(date) kept by Start Over. Leaving both entries in place is safe. They are kept in Credential Manager on Windows, Keychain Access on macOS: remove \"{SERVICE}\" only if no such folder or file is wanted, and Ferrum then finishes moving this vault to its new name at the next start."
    )
}

/// The store a new key-store vault is made with while the folder in use is still the one
/// of before the rename: the key goes under the legacy service too, so
/// an old build opens that vault. The legacy item is written first and read back; then the
/// current one. What each held before is remembered and put back:
/// * when the legacy write, its read-back or the current write fails (the store fails, so
///   `VaultFile::create` writes no file): the legacy item;
/// * when both were written and the vault file's write then fails ([`KeyStore::abandon`]):
///   both items.
///
/// A put-back that fails is logged with the item's name, never a value.
pub struct BothItems<'a> {
    ks: &'a dyn KeyStore,
    /// (the current item, the legacy item) before the last successful `store`, and the
    /// value that store wrote.
    before: Mutex<Option<Undo>>,
}

/// What [`BothItems::abandon`] needs: (the current item, the legacy item) before, and the
/// value written.
type Undo = (Item, Item, Zeroizing<Vec<u8>>);

/// What a key store item held: its value, or nothing.
type Item = Option<Zeroizing<Vec<u8>>>;

impl<'a> BothItems<'a> {
    pub fn new(ks: &'a dyn KeyStore) -> Self {
        BothItems { ks, before: Mutex::new(None) }
    }
}

/// Put `item` back to `value` (or empty it); a failure is logged with its name.
fn put_back(item: &dyn KeyStore, value: Option<&[u8]>) {
    let r = match value {
        Some(v) => item.store(v),
        None => item.delete().map(|_| ()),
    };
    if let Err(e) = r {
        log::warn!("vault: the keyring item {} could not be put back as it was ({e})", item.name());
    }
}

impl KeyStore for BothItems<'_> {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        self.ks.load()
    }
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError> {
        let Some(legacy) = self.ks.legacy() else { return self.ks.store(value) };
        let old_before = legacy.load()?;
        let cur_before = self.ks.load()?;
        legacy.store(value)?;
        match legacy.load() {
            Ok(Some(back)) if back[..] == value[..] => {}
            _ => {
                put_back(legacy, old_before.as_deref().map(|v| &v[..]));
                return Err(KeyStoreError::Failed(format!("the key could not be stored under \"{LEGACY_SERVICE}\"")));
            }
        }
        if let Err(e) = self.ks.store(value) {
            put_back(legacy, old_before.as_deref().map(|v| &v[..]));
            return Err(e);
        }
        *self.before.lock().unwrap_or_else(|e| e.into_inner()) = Some((cur_before, old_before, Zeroizing::new(value.to_vec())));
        Ok(())
    }
    fn delete(&self) -> Result<bool, KeyStoreError> {
        self.ks.delete()
    }
    /// The wrapped store's legacy item: a settle through this store reaches both names,
    /// as the wrapped one would.
    fn legacy(&self) -> Option<&dyn KeyStore> {
        self.ks.legacy()
    }
    fn name(&self) -> String {
        self.ks.name()
    }
    /// Each item is put back only if it still holds what this store wrote: one another
    /// process changed since is left as it is (logged with its name).
    fn abandon(&self) {
        let Some((cur, old, wrote)) = self.before.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        let undo = |item: &dyn KeyStore, before: Option<&[u8]>| match item.load() {
            Ok(Some(now)) if now[..] == wrote[..] => put_back(item, before),
            Err(e) => log::warn!("vault: the keyring item {} could not be read to put the new vault's key back ({e}); it is left as it is", item.name()),
            _ => log::warn!("vault: the keyring item {} changed since the new vault's key was written; it is left as it is", item.name()),
        };
        undo(self.ks, cur.as_deref().map(|v| &v[..]));
        if let Some(legacy) = self.ks.legacy() {
            undo(legacy, old.as_deref().map(|v| &v[..]));
        }
    }
}

/// An in-memory store for tests: it can be unavailable (no Secret Service) or fail writes.
#[derive(Default)]
pub struct MemoryKeyStore {
    item: Mutex<Option<Vec<u8>>>,
    /// `load` calls, answered or not.
    loads: std::sync::atomic::AtomicUsize,
    unavailable: Option<String>,
    fail_delete: std::sync::atomic::AtomicBool,
    fail_load: std::sync::atomic::AtomicBool,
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

    /// Make the next `delete` calls fail (`true`) or work again. The item is kept.
    pub fn fail_delete(&self, on: bool) {
        self.fail_delete.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// Make the next `load` calls fail (`true`) or work again (they are still counted).
    pub fn fail_load(&self, on: bool) {
        self.fail_load.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// How many times `load` was called (an agent's call must never add one). A legacy
    /// item is its own `MemoryKeyStore` behind a `MigratingKeyStore`, with its own count.
    pub fn loads(&self) -> usize {
        self.loads.load(std::sync::atomic::Ordering::SeqCst)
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
        self.loads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.check()?;
        if self.fail_load.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(KeyStoreError::Failed("refused by the test".into()));
        }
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
        if self.fail_delete.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(KeyStoreError::Failed("refused by the test".into()));
        }
        let mut g = self.item.lock().unwrap_or_else(|e| e.into_inner());
        let had = g.is_some();
        if let Some(old) = g.as_mut() {
            old.zeroize();
        }
        *g = None;
        Ok(had)
    }
}

/// An in-memory credential store of many items for tests, named by service and account and
/// shared by every store made from it: two profiles of one user on one machine.
#[derive(Clone, Default)]
pub struct MemoryKeyRing {
    items: Arc<Mutex<RingItems>>,
}

/// [`MemoryKeyRing`]'s items by (service, account).
type RingItems = std::collections::BTreeMap<(String, String), Arc<MemoryKeyStore>>;

impl MemoryKeyRing {
    pub fn new() -> Self {
        Self::default()
    }

    /// The item `service`/`account` (made empty on first use).
    pub fn item(&self, service: &str, account: &str) -> Arc<MemoryKeyStore> {
        let mut g = self.items.lock().unwrap_or_else(|e| e.into_inner());
        g.entry((service.to_string(), account.to_string())).or_default().clone()
    }

    /// The store of a profile whose shared account is `account`, made as
    /// [`MigratingKeyStore::os`] makes the OS one.
    pub fn store(&self, account: &str) -> MigratingKeyStore {
        let ring = self.clone();
        MigratingKeyStore::with_own_items(
            self.item(SERVICE, account),
            self.item(LEGACY_SERVICE, account),
            Arc::new(move |acc: &str| ring.item(SERVICE, acc) as Arc<dyn KeyStore>),
        )
    }

    /// The (service, account) of every item that holds a value, sorted. Names only.
    pub fn names(&self) -> Vec<(String, String)> {
        let g = self.items.lock().unwrap_or_else(|e| e.into_inner());
        g.iter().filter(|(_, v)| v.raw().is_some()).map(|(k, _)| k.clone()).collect()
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
