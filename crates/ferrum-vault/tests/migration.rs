//! The move from the names of before the rename (directory
//! `connections`, key store service `Ferrum Connections`) to `vault` and `Ferrum Vault`.
//! In-memory key stores and temporary directories only: no test here reads, writes or
//! deletes the real OS store or the real config directory. Items are compared with
//! `assert!(a == b, ..)`: a failure never prints a key.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Barrier, Mutex};

use ferrum_vault::keystore::{KeyStore, KeyStoreError, MemoryKeyStore, MigratingKeyStore, Setup, setup};
use ferrum_vault::secret::{SecretId, SecretValue};
use ferrum_vault::store::{DIR_NAME, LEGACY_DIR_NAME, VaultDir};
use ferrum_vault::vault_file::*;
use zeroize::Zeroizing;

const VALUE: &str = "sk-migration-0123456789";

fn id() -> SecretId {
    SecretId::parse("conn:catalogs/catalog/stage#secret_key").unwrap()
}

fn id2() -> SecretId {
    SecretId::parse("conn:catalogs/catalog/tst#secret_key").unwrap()
}

fn set(v: &str) -> Change {
    Change::Set { id: id(), value: SecretValue::from_str_copy(v), keep_previous: false, changed: "2026-12-02".into() }
}

/// The current and the legacy item, and the store over both that the app uses.
struct Pair {
    cur: Arc<MemoryKeyStore>,
    old: Arc<MemoryKeyStore>,
    ks: MigratingKeyStore,
}

fn pair() -> Pair {
    let (cur, old) = (Arc::new(MemoryKeyStore::new()), Arc::new(MemoryKeyStore::new()));
    let ks = MigratingKeyStore::new(cur.clone(), old.clone());
    Pair { cur, old, ks }
}

impl Pair {
    /// A new process: the same items, a store that has not looked at them yet.
    fn restart(&self) -> MigratingKeyStore {
        MigratingKeyStore::new(self.cur.clone(), self.old.clone())
    }
    fn cur_is(&self, v: &[u8]) -> bool {
        self.cur.raw().as_deref() == Some(v)
    }
    fn old_is(&self, v: &[u8]) -> bool {
        self.old.raw().as_deref() == Some(v)
    }
}

fn private_dir(p: &Path) {
    ferrum_platform::private::ensure_private_dir(p).unwrap();
}

/// What a build of before the rename left: `<cfg>/connections/` with `connections.json`
/// and a key-store vault whose key is in `old` (the legacy item). Returns the directory.
fn legacy_layout(cfg: &Path, old: &dyn KeyStore) -> PathBuf {
    std::fs::create_dir_all(cfg).unwrap();
    let dir = cfg.join(LEGACY_DIR_NAME);
    private_dir(&dir);
    let mut f = ferrum_platform::private::create_new_private(&dir.join("connections.json")).unwrap();
    std::io::Write::write_all(&mut f, b"{\"templates\": []}\n").unwrap();
    let mut v = VaultFile::create(&dir, NewKey::KeyStore(old)).unwrap();
    v.apply(vec![set(VALUE)]).unwrap();
    dir
}

fn value_of(v: &VaultFile) -> String {
    v.get(&id()).expect("the secret").expose().to_string()
}

/// Open as the service does: the directory (with its key step), then the vault, keeping
/// the legacy item while the directory in use is the legacy one.
fn open(cfg: &Path, ks: &dyn KeyStore) -> (VaultDir, Result<VaultFile, VaultFileError>) {
    let d = VaultDir::open(cfg, ks).expect("the vault directory");
    let v = VaultFile::open_with_legacy(d.root(), Unlock::KeyStore(ks), d.is_legacy());
    (d, v)
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    names(dir).into_iter().filter(|n| dir.join(n).is_file()).map(|n| (n.clone(), std::fs::read(dir.join(&n)).unwrap())).collect()
}

/// A store with no legacy item (the test harness's, or a plain `MemoryKeyStore`).
fn plain() -> MemoryKeyStore {
    MemoryKeyStore::new()
}

/// A model of the build at 7221067, which knows only `connections/` and `Ferrum
/// Connections` (`old`), saving one key: `VaultDir::open` made `connections/` if absent;
/// with no vault file there its probe asked the legacy service only and, the store
/// answering, `VaultFile::create` stored a fresh key under the legacy service
/// unconditionally; with a key-store vault there it opened it with the legacy item alone.
fn old_build_saves_a_key(cfg: &Path, old: &dyn KeyStore) {
    let dir = cfg.join(LEGACY_DIR_NAME);
    private_dir(&dir);
    let change = Change::Set { id: id2(), value: SecretValue::from_str_copy("sk-old-build-0123456789"), keep_previous: false, changed: "2026-12-02".into() };
    match VaultFile::probe(&dir).unwrap() {
        None => {
            if setup(old) == Setup::KeyStore {
                let mut v = VaultFile::create(&dir, NewKey::KeyStore(old)).unwrap();
                v.apply(vec![change]).unwrap();
            }
        }
        Some(KeyKind::KeyStore) => {
            if let Ok(mut v) = VaultFile::open(&dir, Unlock::KeyStore(old)) {
                v.apply(vec![change]).unwrap();
            }
        }
        Some(KeyKind::Passphrase) => {}
    }
}

/// The same build starting: it opens a key-store vault in `connections/` with the legacy
/// item alone. When that fails (the key "is not in the system keyring") the user is led to
/// Start Over..., which the model then does as 7221067's `start_over` did: `vault.bin`
/// moved aside as damaged, the pending rekey file removed (the "set" marks of
/// `connections.json` are cleared too; the layouts here have no instances). Returns the
/// open's result.
fn old_build_starts(cfg: &Path, old: &dyn KeyStore) -> Result<(), String> {
    let dir = cfg.join(LEGACY_DIR_NAME);
    private_dir(&dir);
    match VaultFile::probe(&dir) {
        Ok(Some(KeyKind::KeyStore)) => match VaultFile::open(&dir, Unlock::KeyStore(old)) {
            Ok(_) => Ok(()),
            Err(e) => {
                VaultFile::start_new(&dir, "2026-12-02").unwrap();
                Err(e.to_string())
            }
        },
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------------------------------
// The names

#[test]
fn the_names() {
    assert_eq!(ferrum_vault::keystore::SERVICE, "Ferrum Vault");
    assert_eq!(ferrum_vault::keystore::LEGACY_SERVICE, "Ferrum Connections");
    assert_eq!(ferrum_vault::keystore::ACCOUNT, "vault-key-v1");
    assert_eq!(DIR_NAME, "vault");
    assert_eq!(LEGACY_DIR_NAME, "connections");
    assert_eq!(ferrum_vault::store::CONNECTIONS_FILE, "connections.json");
    assert_eq!(VAULT_FILE, "vault.bin");
    assert_eq!(LOCK_FILE, "vault.lock");
    assert_eq!(PENDING_REKEY_FILE, "vault.bin.rekey");
}

/// The account is hashed over the config directory (the variable as given), never over the
/// vault directory inside it: the rename of the directory does not change it.
#[test]
fn the_account_does_not_depend_on_the_directory_name() {
    use ferrum_vault::service::key_account;
    let cfg = Path::new("/home/u/.config/ferrum-test-a");
    let a = key_account(Some(cfg));
    assert!(a.starts_with("vault-key-v1:") && a.len() == 13 + 16, "{a}");
    assert_ne!(key_account(Some(cfg)), key_account(Some(&cfg.join(LEGACY_DIR_NAME))));
    assert_ne!(key_account(Some(cfg)), key_account(Some(&cfg.join(DIR_NAME))));
}

// ---------------------------------------------------------------------------------------
// The key before the directory moves

/// The key is copied under the new service and read back BEFORE the directory moves; the
/// legacy item is not deleted by that step.
#[test]
fn the_key_is_copied_before_the_directory_moves() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    legacy_layout(t.path(), &*p.old);
    let key = p.old.raw().unwrap();
    let d = VaultDir::open(t.path(), &p.ks).unwrap();
    assert_eq!(d.root(), t.path().join(DIR_NAME));
    assert!(p.cur_is(&key), "the new item holds the vault's key");
    assert!(p.old_is(&key), "a copy only: the legacy item is still there");
}

/// The copy fails: the directory is not moved, the legacy directory is used for this run,
/// the user is told, and the next start moves both.
#[test]
fn a_failed_copy_keeps_the_legacy_directory() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let legacy = legacy_layout(t.path(), &*p.old);
    let key = p.old.raw().unwrap();
    p.cur.fail_store(true);
    let (d, v) = open(t.path(), &p.ks);
    assert_eq!(d.root(), legacy);
    assert!(d.notice().is_some());
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert!(p.cur.raw().is_none() && p.old_is(&key));
    p.cur.fail_store(false);
    let (d, v) = open(t.path(), &p.restart());
    assert_eq!(d.root(), t.path().join(DIR_NAME));
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert!(p.cur_is(&key) && p.old.raw().is_none());
}

/// A new item that exists is never overwritten by the copy: one that opens the vault lets
/// the directory move; one that does not keeps the directory where it is.
#[test]
fn an_existing_new_item_is_never_overwritten_by_the_copy() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let legacy = legacy_layout(t.path(), &*p.old);
    let other = b"bmV3LWl0ZW0tbm90LW9wZW5pbmctaXQtMDEyMzQ1Njc=".to_vec();
    p.cur.store(&other).unwrap();
    let (d, v) = open(t.path(), &p.ks);
    assert_eq!(d.root(), legacy, "the vault's key is only under the old name: not moved");
    assert!(d.notice().is_some());
    assert_eq!(value_of(&v.unwrap()), VALUE, "opened with the legacy item");
    assert!(p.cur_is(&other), "not overwritten");
    // With the right key under the new name the directory moves.
    let key = p.old.raw().unwrap();
    p.cur.store(&key).unwrap();
    let (d, _) = open(t.path(), &p.restart());
    assert_eq!(d.root(), t.path().join(DIR_NAME));
}

/// The copy reads back different: not moved; the next start finds a new item that does not
/// open the vault and still does not move, and the vault opens with the legacy item each
/// time, changing neither item.
#[test]
fn a_copy_that_reads_back_different_keeps_the_legacy_directory() {
    let t = tempfile::tempdir().unwrap();
    let old = Arc::new(MemoryKeyStore::new());
    let cur = Arc::new(Garbling(MemoryKeyStore::new()));
    let legacy = legacy_layout(t.path(), &*old);
    let key = old.raw().unwrap();
    let ks = MigratingKeyStore::new(cur.clone(), old.clone());
    let (d, v) = open(t.path(), &ks);
    assert_eq!(d.root(), legacy);
    let v = v.unwrap();
    assert_eq!(value_of(&v), VALUE);
    assert_eq!(v.legacy_key(), Some(LegacyKey::Mismatch));
    assert!(old.raw().as_deref() == Some(&key[..]), "kept");
    let garbled = cur.0.raw();
    let (d, v) = open(t.path(), &MigratingKeyStore::new(cur.clone(), old.clone()));
    assert_eq!(d.root(), legacy);
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert!(old.raw().as_deref() == Some(&key[..]));
    assert!(cur.0.raw() == garbled, "not written over");
}

/// A passphrase vault moves its directory; the key store is neither read nor written.
#[test]
fn a_passphrase_vault_moves_without_the_key_store() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join(LEGACY_DIR_NAME);
    private_dir(&dir);
    let pass = SecretValue::from_str_copy("correct horse battery staple");
    let mut v = VaultFile::create(&dir, NewKey::Passphrase(&pass, KdfParams { m_kib: 64, t: 1, p: 1 })).unwrap();
    v.apply(vec![set(VALUE)]).unwrap();
    drop(v);
    let (cur, old) = (Arc::new(Counting::default()), Arc::new(Counting::default()));
    let ks = MigratingKeyStore::new(cur.clone(), old.clone());
    let d = VaultDir::open(t.path(), &ks).unwrap();
    assert_eq!(d.root(), t.path().join(DIR_NAME));
    let v = VaultFile::open(d.root(), Unlock::Passphrase(&pass)).unwrap();
    assert_eq!(value_of(&v), VALUE);
    assert_eq!((cur.calls(), old.calls()), (0, 0), "no key store call");
}

// ---------------------------------------------------------------------------------------
// The key store item: the seven cases

/// 1. Only the legacy item: it opens the vault, is copied to the new service, read back,
///    and deleted.
#[test]
fn a_legacy_item_is_moved_to_the_new_service_and_deleted() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    legacy_layout(t.path(), &*p.old);
    let key = p.old.raw().unwrap();
    let (_, v) = open(t.path(), &p.ks);
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert!(p.cur_is(&key), "the same key under the new service");
    assert!(p.old.raw().is_none(), "the legacy item is deleted");
    let (_, v) = open(t.path(), &p.restart());
    assert_eq!(value_of(&v.unwrap()), VALUE);
}

/// 2. Both items, different values: the new one is used and the legacy one is not
///    touched.
#[test]
fn both_items_the_new_one_wins_and_the_legacy_is_untouched() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let cfg = t.path();
    let d = VaultDir::open(cfg, &plain()).unwrap();
    let mut v = VaultFile::create(d.root(), NewKey::KeyStore(&*p.cur)).unwrap();
    v.apply(vec![set(VALUE)]).unwrap();
    drop(v);
    let stale = b"c3RhbGUtbGVnYWN5LWl0ZW0tMDEyMzQ1Njc4OWFiY2Q=".to_vec();
    p.old.store(&stale).unwrap();
    let cur = p.cur.raw().unwrap();
    let (_, v) = open(cfg, &p.ks);
    let v = v.unwrap();
    assert_eq!(value_of(&v), VALUE);
    assert_eq!(v.legacy_key(), None);
    assert!(p.cur_is(&cur));
    assert!(p.old_is(&stale), "the legacy item is left as it is");
}

/// 3. Neither item: a new vault's key goes under the new service only.
#[test]
fn neither_item_a_new_vault_goes_under_the_new_service_only() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    assert_eq!(setup(&p.ks), Setup::KeyStore);
    let d = VaultDir::open(t.path(), &p.ks).unwrap();
    VaultFile::create(d.root(), NewKey::KeyStore(&p.ks)).unwrap();
    assert!(p.cur.raw().is_some());
    assert!(p.old.raw().is_none());
    assert_eq!(d.root(), t.path().join(DIR_NAME));
    assert!(!t.path().join(LEGACY_DIR_NAME).exists());
}

/// 4. The write of the new item fails when the vault opens (the directory already moved):
///    the legacy item stays, the vault opens with it, and the next open migrates.
#[test]
fn a_failed_write_of_the_new_item_keeps_the_legacy_one_and_the_vault_opens() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let legacy = legacy_layout(t.path(), &*p.old);
    std::fs::rename(&legacy, t.path().join(DIR_NAME)).unwrap();
    let key = p.old.raw().unwrap();
    p.cur.fail_store(true);
    let (_, v) = open(t.path(), &p.ks);
    let v = v.unwrap();
    assert_eq!(value_of(&v), VALUE);
    assert_eq!(v.legacy_key(), Some(LegacyKey::NotCopied));
    assert!(p.cur.raw().is_none());
    assert!(p.old_is(&key), "kept");
    p.cur.fail_store(false);
    let (_, v) = open(t.path(), &p.restart());
    assert_eq!(v.unwrap().legacy_key(), Some(LegacyKey::Moved));
    assert!(p.cur_is(&key) && p.old.raw().is_none());
}

/// 5. A crash between the copy and the delete: both items hold the same value. The next
///    open uses the new one and deletes the legacy one.
#[test]
fn a_crash_between_copy_and_delete_is_finished_by_the_next_open() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    legacy_layout(t.path(), &*p.old);
    let key = p.old.raw().unwrap();
    p.cur.store(&key).unwrap();
    let (_, v) = open(t.path(), &p.ks);
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert!(p.cur_is(&key) && p.old.raw().is_none());
}

/// 6. A key rotation after the migration writes the new item only.
#[test]
fn a_rotation_after_the_migration_touches_only_the_new_item() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    legacy_layout(t.path(), &*p.old);
    let key = p.old.raw().unwrap();
    let (_, v) = open(t.path(), &p.ks);
    let mut v = v.unwrap();
    assert!(p.old.raw().is_none());
    // A legacy item that appears later (an old build's new vault elsewhere) is not touched.
    let other = b"b3RoZXItbGVnYWN5LWl0ZW0tMDEyMzQ1Njc4OWFiY2Q=".to_vec();
    p.old.store(&other).unwrap();
    v.rekey(NewKey::KeyStore(&p.ks)).unwrap();
    assert!(!p.cur_is(&key), "a new key");
    assert!(p.old_is(&other));
    drop(v);
    let (_, v) = open(t.path(), &p.restart());
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert!(p.old_is(&other));
}

/// (service, account) → value.
type Items = HashMap<(String, String), Vec<u8>>;

/// A store keyed by (service, account), as the OS stores are.
#[derive(Clone, Default)]
struct Map(Arc<Mutex<Items>>);

struct Item {
    map: Map,
    service: String,
    account: String,
}

impl Map {
    fn item(&self, service: &str, account: &str) -> Arc<Item> {
        Arc::new(Item { map: self.clone(), service: service.into(), account: account.into() })
    }
    fn get(&self, service: &str, account: &str) -> Option<Vec<u8>> {
        self.0.lock().unwrap().get(&(service.to_string(), account.to_string())).cloned()
    }
}

impl KeyStore for Item {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        Ok(self.map.get(&self.service, &self.account).map(Zeroizing::new))
    }
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError> {
        self.map.0.lock().unwrap().insert((self.service.clone(), self.account.clone()), value.to_vec());
        Ok(())
    }
    fn delete(&self) -> Result<bool, KeyStoreError> {
        Ok(self.map.0.lock().unwrap().remove(&(self.service.clone(), self.account.clone())).is_some())
    }
}

/// 7. An overridden config directory: its own `vault-key-v1:<hash>` account is migrated,
///    the default account and another directory's are not touched.
#[test]
fn an_overridden_config_directory_migrates_its_own_account_only() {
    use ferrum_vault::keystore::{ACCOUNT, LEGACY_SERVICE, SERVICE};
    use ferrum_vault::service::key_account;
    let t = tempfile::tempdir().unwrap();
    let cfg = t.path().join("cfg-a");
    let (mine, theirs) = (key_account(Some(&cfg)), key_account(Some(&t.path().join("cfg-b"))));
    let map = Map::default();
    let ks = MigratingKeyStore::new(map.item(SERVICE, &mine), map.item(LEGACY_SERVICE, &mine));
    legacy_layout(&cfg, &*map.item(LEGACY_SERVICE, &mine));
    let key = map.get(LEGACY_SERVICE, &mine).unwrap();
    map.item(LEGACY_SERVICE, ACCOUNT).store(b"the-real-default-item").unwrap();
    map.item(LEGACY_SERVICE, &theirs).store(b"another-directory-item").unwrap();
    let (_, v) = open(&cfg, &ks);
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert!(map.get(SERVICE, &mine) == Some(key), "moved to its own account");
    assert!(map.get(LEGACY_SERVICE, &mine).is_none());
    assert!(map.get(LEGACY_SERVICE, ACCOUNT).as_deref() == Some(&b"the-real-default-item"[..]));
    assert!(map.get(LEGACY_SERVICE, &theirs).as_deref() == Some(&b"another-directory-item"[..]));
    assert!(map.get(SERVICE, ACCOUNT).is_none());
    assert!(map.get(SERVICE, &theirs).is_none());
}

/// The key-store probe of a directory without a vault reads, and changes nothing.
#[test]
fn the_probe_moves_nothing() {
    let p = pair();
    p.old.store(b"b3JwaGFuLWxlZ2FjeS1pdGVtLTAxMjM0NTY3ODlhYmNk").unwrap();
    assert_eq!(setup(&p.ks), Setup::KeyStore);
    assert!(p.cur.raw().is_none());
    assert!(p.old.raw().is_some());
}

/// A store whose item reads back other than written (a broken store, or another process
/// writing between the two calls).
struct Garbling(MemoryKeyStore);

impl KeyStore for Garbling {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        self.0.load()
    }
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError> {
        let mut v = value.to_vec();
        v.reverse();
        self.0.store(&v)
    }
    fn delete(&self) -> Result<bool, KeyStoreError> {
        self.0.delete()
    }
}

/// A store whose next read after a write fails once.
#[derive(Default)]
struct ReadBackFails {
    inner: MemoryKeyStore,
    armed: AtomicBool,
}

impl KeyStore for ReadBackFails {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        if self.armed.swap(false, Ordering::SeqCst) {
            return Err(KeyStoreError::Failed("read refused by the test".into()));
        }
        self.inner.load()
    }
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError> {
        self.inner.store(value)?;
        self.armed.store(true, Ordering::SeqCst);
        Ok(())
    }
    fn delete(&self) -> Result<bool, KeyStoreError> {
        self.inner.delete()
    }
}

/// A store whose delete can be refused.
#[derive(Default)]
struct NoDelete {
    inner: MemoryKeyStore,
    refuse: AtomicBool,
}

impl KeyStore for NoDelete {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        self.inner.load()
    }
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError> {
        self.inner.store(value)
    }
    fn delete(&self) -> Result<bool, KeyStoreError> {
        if self.refuse.load(Ordering::SeqCst) {
            return Err(KeyStoreError::Failed("delete refused by the test".into()));
        }
        self.inner.delete()
    }
}

/// A store that counts its calls (and its reads apart).
#[derive(Default)]
struct Counting {
    inner: MemoryKeyStore,
    n: AtomicUsize,
    reads: AtomicUsize,
}

impl Counting {
    fn calls(&self) -> usize {
        self.n.load(Ordering::SeqCst)
    }
    fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

impl KeyStore for Counting {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        self.n.fetch_add(1, Ordering::SeqCst);
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.load()
    }
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError> {
        self.n.fetch_add(1, Ordering::SeqCst);
        self.inner.store(value)
    }
    fn delete(&self) -> Result<bool, KeyStoreError> {
        self.n.fetch_add(1, Ordering::SeqCst);
        self.inner.delete()
    }
}

/// The read-back of the copy fails, before the move and at the open: the legacy item is
/// kept each time, and a later open finishes.
#[test]
fn a_read_back_error_keeps_the_legacy_item() {
    // Before the move: not moved.
    let t = tempfile::tempdir().unwrap();
    let old = Arc::new(MemoryKeyStore::new());
    let cur = Arc::new(ReadBackFails::default());
    let legacy = legacy_layout(t.path(), &*old);
    let key = old.raw().unwrap();
    let d = VaultDir::open(t.path(), &MigratingKeyStore::new(cur.clone(), old.clone())).unwrap();
    assert_eq!(d.root(), legacy);
    assert!(old.raw().as_deref() == Some(&key[..]), "kept");
    // At the open of a moved directory: kept, and the vault opens.
    let t = tempfile::tempdir().unwrap();
    let old = Arc::new(MemoryKeyStore::new());
    let cur = Arc::new(ReadBackFails::default());
    let legacy = legacy_layout(t.path(), &*old);
    std::fs::rename(&legacy, t.path().join(DIR_NAME)).unwrap();
    let ks = MigratingKeyStore::new(cur.clone(), old.clone());
    let v = VaultFile::open(&t.path().join(DIR_NAME), Unlock::KeyStore(&ks)).unwrap();
    assert_eq!(value_of(&v), VALUE);
    assert_eq!(v.legacy_key(), Some(LegacyKey::NotCopied));
    assert!(old.raw().is_some(), "kept");
    drop(v);
    let v = VaultFile::open(&t.path().join(DIR_NAME), Unlock::KeyStore(&MigratingKeyStore::new(cur.clone(), old.clone()))).unwrap();
    assert_eq!(value_of(&v), VALUE);
    assert!(old.raw().is_none(), "the copy opened the vault: the legacy item is deleted");
}

/// The delete of the legacy item fails: the vault works, and the next open deletes it.
#[test]
fn a_failed_delete_of_the_legacy_item_is_finished_by_the_next_open() {
    let t = tempfile::tempdir().unwrap();
    let cur = Arc::new(MemoryKeyStore::new());
    let old = Arc::new(NoDelete::default());
    legacy_layout(t.path(), &*old);
    let key = old.inner.raw().unwrap();
    old.refuse.store(true, Ordering::SeqCst);
    let (_, v) = open(t.path(), &MigratingKeyStore::new(cur.clone(), old.clone()));
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert!(cur.raw().as_deref() == Some(&key[..]) && old.inner.raw().is_some());
    old.refuse.store(false, Ordering::SeqCst);
    let (_, v) = open(t.path(), &MigratingKeyStore::new(cur.clone(), old.clone()));
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert!(old.inner.raw().is_none());
}

/// Neither item opens the vault: the error of the new item, nothing changed.
#[test]
fn no_item_that_opens_the_vault_is_an_error_and_changes_nothing() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let elsewhere = MemoryKeyStore::new();
    legacy_layout(t.path(), &elsewhere);
    p.cur.store(b"bmV3LWl0ZW0tbm90LW9wZW5pbmctaXQtMDEyMzQ1Njc=").unwrap();
    p.old.store(b"b2xkLWl0ZW0tbm90LW9wZW5pbmctaXQtMDEyMzQ1Njc=").unwrap();
    let (cur, old) = (p.cur.raw(), p.old.raw());
    let (d, v) = open(t.path(), &p.ks);
    let before = files(d.root());
    assert!(matches!(v, Err(VaultFileError::WrongKey)), "{:?}", v.err());
    assert!(p.cur.raw() == cur && p.old.raw() == old);
    assert_eq!(files(d.root()), before);
    // And with no item at all: NoKey.
    let q = pair();
    assert!(matches!(open(t.path(), &q.ks).1, Err(VaultFileError::NoKey)));
}

// ---------------------------------------------------------------------------------------
// The directory

#[cfg(unix)]
fn ino(p: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(p).unwrap().ino()
}

#[test]
fn a_legacy_directory_is_moved_whole_by_one_rename() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let legacy = legacy_layout(t.path(), &*p.old);
    std::fs::create_dir(legacy.join("log")).unwrap();
    std::fs::write(legacy.join("log").join("catalogs.jsonl"), b"{}\n").unwrap();
    let before = files(&legacy);
    #[cfg(unix)]
    let (dir_ino, file_ino) = (ino(&legacy), ino(&legacy.join("vault.bin")));
    let d = VaultDir::open(t.path(), &p.ks).unwrap();
    assert_eq!(d.root(), t.path().join(DIR_NAME));
    assert!(!d.is_legacy());
    assert!(!legacy.exists(), "the legacy directory is gone");
    assert_eq!(files(d.root()), before, "the same files, the same bytes");
    assert_eq!(std::fs::read(d.root().join("log").join("catalogs.jsonl")).unwrap(), b"{}\n");
    #[cfg(unix)]
    {
        assert_eq!(ino(d.root()), dir_ino, "moved, not copied");
        assert_eq!(ino(&d.root().join("vault.bin")), file_ino);
    }
    assert_eq!(d.notice(), None);
}

/// The rename keeps the modes: distinctive owner-only modes the vault directory check
/// would never set, read right after the move.
#[cfg(unix)]
#[test]
fn the_move_keeps_the_owner_only_mode() {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    let legacy = t.path().join(LEGACY_DIR_NAME);
    private_dir(&legacy);
    std::fs::write(legacy.join("connections.json"), b"{}").unwrap();
    std::fs::set_permissions(legacy.join("connections.json"), std::fs::Permissions::from_mode(0o400)).unwrap();
    std::fs::set_permissions(&legacy, std::fs::Permissions::from_mode(0o500)).unwrap();
    let moved = ferrum_vault::store::choose_dir(t.path(), &plain());
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let (dir_mode, file_mode) = (mode(&t.path().join(DIR_NAME)), mode(&t.path().join(DIR_NAME).join("connections.json")));
    std::fs::set_permissions(t.path().join(DIR_NAME), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(moved.root, t.path().join(DIR_NAME));
    assert_eq!(dir_mode, 0o500, "the directory's mode is the one it had");
    assert_eq!(file_mode, 0o400, "a file's mode is the one it had");
}

#[test]
fn both_directories_the_new_one_is_used_and_the_legacy_untouched() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let legacy = legacy_layout(t.path(), &*p.old);
    let new = t.path().join(DIR_NAME);
    private_dir(&new);
    std::fs::write(new.join("connections.json"), b"{}\n").unwrap();
    let before = files(&legacy);
    let d = VaultDir::open(t.path(), &p.ks).unwrap();
    assert_eq!(d.root(), new);
    assert_eq!(files(&legacy), before, "untouched");
    let n = d.notice().expect("one warning");
    assert!(n.contains(&new.display().to_string()) && n.contains(&legacy.display().to_string()), "{n}");
    assert!(n.starts_with(char::is_uppercase), "a sentence: {n}");
}

/// An empty `vault/` beside the legacy directory (a new build ran once on an empty config,
/// then an old build did the real work) is removed, and the legacy directory moves.
#[test]
fn an_empty_new_directory_beside_the_legacy_one_is_replaced_by_the_move() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let legacy = legacy_layout(t.path(), &*p.old);
    private_dir(&t.path().join(DIR_NAME));
    let before = files(&legacy);
    let (d, v) = open(t.path(), &p.ks);
    assert_eq!(d.root(), t.path().join(DIR_NAME));
    assert_eq!(d.notice(), None);
    assert!(!legacy.exists());
    assert_eq!(files(d.root()), before, "the legacy files");
    assert_eq!(value_of(&v.unwrap()), VALUE);
}

/// No new vault is made in `vault/` while `connections/vault.bin` is there.
#[test]
fn no_new_vault_beside_a_legacy_vault_file() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let legacy = legacy_layout(t.path(), &*p.old);
    let new = t.path().join(DIR_NAME);
    private_dir(&new);
    std::fs::write(new.join("connections.json"), b"{}\n").unwrap();
    let d = VaultDir::open(t.path(), &p.ks).unwrap();
    let beside = d.legacy_vault_beside().expect("the legacy vault file is seen");
    assert_eq!(beside, legacy.join(VAULT_FILE));
}

#[test]
fn neither_directory_the_new_one_is_made() {
    let t = tempfile::tempdir().unwrap();
    let d = VaultDir::open(&t.path().join("cfg"), &plain()).unwrap();
    assert_eq!(d.root(), t.path().join("cfg").join(DIR_NAME));
    assert!(d.root().is_dir());
    assert!(!t.path().join("cfg").join(LEGACY_DIR_NAME).exists());
    assert_eq!(d.notice(), None);
}

/// A file named `vault`: nothing is moved, the directory check fails as before, and the
/// notice says why.
#[test]
fn a_file_named_vault_is_not_replaced() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let legacy = legacy_layout(t.path(), &*p.old);
    std::fs::write(t.path().join(DIR_NAME), b"not a directory").unwrap();
    let c = ferrum_vault::store::choose_dir(t.path(), &p.ks);
    assert!(c.notice.as_deref().is_some_and(|n| n.contains("not a directory")), "{:?}", c.notice);
    assert!(VaultDir::open(t.path(), &p.ks).is_err());
    assert!(legacy.join(VAULT_FILE).exists());
    assert_eq!(std::fs::read(t.path().join(DIR_NAME)).unwrap(), b"not a directory");
}

/// The move fails (here: the config directory is not writable): the legacy directory is
/// used for this run, the vault opens, and the next start moves it.
#[cfg(unix)]
#[test]
fn a_failed_move_uses_the_legacy_directory_and_the_next_start_moves_it() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        return; // root writes anyway
    }
    let t = tempfile::tempdir().unwrap();
    let cfg = t.path().join("cfg");
    let p = pair();
    let legacy = legacy_layout(&cfg, &*p.old);
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o500)).unwrap();
    let key = p.old.raw().unwrap();
    let (d, v) = open(&cfg, &p.ks);
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(d.root(), legacy);
    assert!(d.is_legacy());
    assert!(d.notice().expect("one warning").contains(&legacy.display().to_string()));
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert!(!cfg.join(DIR_NAME).exists());
    assert!(p.cur_is(&key), "the key was copied before the rename was tried");
    assert!(p.old_is(&key), "the legacy item is kept while the folder is the legacy one");
    let (d, v) = open(&cfg, &p.restart());
    assert_eq!(d.root(), cfg.join(DIR_NAME));
    assert!(!legacy.exists());
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert!(p.cur_is(&key) && p.old.raw().is_none(), "deleted once the key opened the vault in the new folder");
}

/// A process that uses the legacy directory sees when another one moved it, and a vault is
/// never created in a directory that is gone.
#[cfg(unix)]
#[test]
fn a_process_on_the_legacy_directory_sees_the_move() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let cfg = t.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let legacy = cfg.join(LEGACY_DIR_NAME);
    private_dir(&legacy);
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o500)).unwrap();
    let first = VaultDir::open(&cfg, &plain()).unwrap();
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(first.is_legacy() && !first.moved_away());
    let second = VaultDir::open(&cfg, &plain()).unwrap();
    assert_eq!(second.root(), cfg.join(DIR_NAME));
    assert!(first.moved_away());
    let p = pair();
    assert!(VaultFile::create(first.root(), NewKey::KeyStore(&p.ks)).is_err(), "no vault in a directory that is gone");
    assert!(!legacy.exists());
    assert!(p.cur.raw().is_none(), "and no key written");
}

#[cfg(unix)]
#[test]
fn a_symlinked_legacy_directory_is_not_moved() {
    let t = tempfile::tempdir().unwrap();
    let cfg = t.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let target = t.path().join("elsewhere");
    private_dir(&target);
    std::fs::write(target.join("connections.json"), b"{}").unwrap();
    std::os::unix::fs::symlink(&target, cfg.join(LEGACY_DIR_NAME)).unwrap();
    let c = ferrum_vault::store::choose_dir(&cfg, &plain());
    assert_eq!(c.root, cfg.join(LEGACY_DIR_NAME), "used as before");
    assert!(c.notice.expect("logged").contains("symbolic link"));
    // As before the rename, a linked directory is refused.
    assert!(VaultDir::open(&cfg, &plain()).is_err());
    assert!(std::fs::symlink_metadata(cfg.join(LEGACY_DIR_NAME)).unwrap().file_type().is_symlink());
    assert!(!cfg.join(DIR_NAME).exists());
    assert_eq!(names(&target), vec!["connections.json"]);
}

#[cfg(unix)]
#[test]
fn a_symlinked_new_directory_is_not_replaced() {
    let t = tempfile::tempdir().unwrap();
    let cfg = t.path().join("cfg");
    let p = pair();
    let legacy = legacy_layout(&cfg, &*p.old);
    let target = t.path().join("elsewhere");
    private_dir(&target);
    std::os::unix::fs::symlink(&target, cfg.join(DIR_NAME)).unwrap();
    let before = files(&legacy);
    let c = ferrum_vault::store::choose_dir(&cfg, &p.ks);
    assert_eq!(c.root, cfg.join(DIR_NAME));
    assert!(c.notice.is_some());
    assert!(VaultDir::open(&cfg, &p.ks).is_err(), "a linked directory is refused, as before");
    assert_eq!(files(&legacy), before);
    assert!(std::fs::symlink_metadata(cfg.join(DIR_NAME)).unwrap().file_type().is_symlink());
    assert!(names(&target).is_empty());
}

/// A legacy store whose first read waits until the test lets it go: process B reads the
/// new item (absent), pauses, process A moves the key and deletes the legacy item, then B
/// reads the legacy item (absent).
struct Gate {
    inner: Arc<MemoryKeyStore>,
    reached: Mutex<Option<mpsc::Sender<()>>>,
    go: Mutex<Option<mpsc::Receiver<()>>>,
}

impl KeyStore for Gate {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        if let Some(tx) = self.reached.lock().unwrap().take() {
            tx.send(()).unwrap();
            self.go.lock().unwrap().take().expect("go").recv().unwrap();
        }
        self.inner.load()
    }
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError> {
        self.inner.store(value)
    }
    fn delete(&self) -> Result<bool, KeyStoreError> {
        self.inner.delete()
    }
}

/// Two processes start at once: both may try the move; one wins and the other finds the
/// new directory and the key. Threads stand in for the processes. Then the interleaving of
/// the two opens, made deterministic: B must not end with "the vault key is not in the
/// system keyring" because A moved the key between B's two reads.
#[test]
fn two_processes_starting_at_once_both_open_the_moved_directory() {
    for _ in 0..40 {
        let t = tempfile::tempdir().unwrap();
        let p = pair();
        let legacy = legacy_layout(t.path(), &*p.old);
        let before = files(&legacy);
        let go = Arc::new(Barrier::new(2));
        let cfg = t.path().to_path_buf();
        let runs: Vec<_> = (0..2)
            .map(|_| {
                let (go, cfg, cur, old) = (go.clone(), cfg.clone(), p.cur.clone(), p.old.clone());
                std::thread::spawn(move || {
                    let ks = MigratingKeyStore::new(cur, old);
                    go.wait();
                    let (d, v) = open(&cfg, &ks);
                    (d.root().to_path_buf(), v.map(|v| value_of(&v)).map_err(|e| e.to_string()))
                })
            })
            .collect();
        for r in runs {
            let (root, v) = r.join().unwrap();
            assert_eq!(root, cfg.join(DIR_NAME));
            assert_eq!(v.as_deref(), Ok(VALUE));
        }
        assert!(!legacy.exists());
        assert_eq!(files(&cfg.join(DIR_NAME)), before);
        assert!(p.cur.raw().is_some());
        assert!(p.old.raw().is_none());
    }

    // The interleaving, deterministic: the directory already moved, the key only under
    // the legacy name (as after a crash right after the move).
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let legacy = legacy_layout(t.path(), &*p.old);
    let dir = t.path().join(DIR_NAME);
    std::fs::rename(&legacy, &dir).unwrap();
    let (reached_tx, reached_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel();
    let gate = Arc::new(Gate { inner: p.old.clone(), reached: Mutex::new(Some(reached_tx)), go: Mutex::new(Some(go_rx)) });
    let b = {
        let (cur, dir) = (p.cur.clone(), dir.clone());
        std::thread::spawn(move || {
            let ks = MigratingKeyStore::new(cur, gate);
            VaultFile::open(&dir, Unlock::KeyStore(&ks)).map(|v| value_of(&v)).map_err(|e| e.to_string())
        })
    };
    reached_rx.recv().unwrap(); // B read the new item (absent) and waits at the legacy one
    let a = VaultFile::open(&dir, Unlock::KeyStore(&p.restart())).unwrap();
    assert_eq!(value_of(&a), VALUE);
    assert!(p.cur.raw().is_some() && p.old.raw().is_none(), "A moved the key");
    go_tx.send(()).unwrap();
    assert_eq!(b.join().unwrap().as_deref(), Ok(VALUE), "B reads the new item again");
}

// ---------------------------------------------------------------------------------------
// The state table: each state a crash or a failure can leave, opened by
// the next start.

/// Copy the vault directory's `vault.bin` aside, then make the crash state of a rotation:
/// the new file as the pending file, the old file back in place.
fn crash_after_store(dir: &Path, rotate: impl FnOnce()) {
    let old_file = std::fs::read(dir.join(VAULT_FILE)).unwrap();
    rotate();
    std::fs::rename(dir.join(VAULT_FILE), dir.join(PENDING_REKEY_FILE)).unwrap();
    std::fs::write(dir.join(VAULT_FILE), &old_file).unwrap();
}

/// The directory moved by an older process, the key still only under the legacy name (the
/// state an older version could leave): the next open migrates.
#[test]
fn state_moved_directory_and_legacy_item() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let legacy = legacy_layout(t.path(), &*p.old);
    std::fs::rename(&legacy, t.path().join(DIR_NAME)).unwrap();
    let (_, v) = open(t.path(), &p.restart());
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert!(p.cur.raw().is_some() && p.old.raw().is_none());
}

/// The directory did not move (it failed) and the key was migrated: an old build would
/// see the vault and no item. The next new start moves the directory and opens it.
#[test]
fn state_legacy_directory_and_new_item() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let legacy = legacy_layout(t.path(), &*p.old);
    let key = p.old.raw().unwrap();
    p.cur.store(&key).unwrap();
    p.old.delete().unwrap();
    // An old build: the legacy item only. It reports the missing key and writes nothing.
    let before = files(&legacy);
    assert!(matches!(VaultFile::open(&legacy, Unlock::KeyStore(&*p.old)), Err(VaultFileError::NoKey)));
    assert_eq!(files(&legacy), before);
    let (d, v) = open(t.path(), &p.restart());
    assert_eq!(d.root(), t.path().join(DIR_NAME));
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert!(p.cur_is(&key));
}

/// A rotation of an old build stopped after its store got the new key: the legacy item
/// holds the pending file's key. The next start copies it, moves the directory, finishes
/// the rotation and deletes the legacy item.
#[test]
fn state_pending_rotation_under_the_legacy_item() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let legacy = legacy_layout(t.path(), &*p.old);
    crash_after_store(&legacy, || {
        let mut v = VaultFile::open(&legacy, Unlock::KeyStore(&*p.old)).unwrap();
        v.apply(vec![set("sk-rotated-0123456789")]).unwrap();
        v.rekey(NewKey::KeyStore(&*p.old)).unwrap();
    });
    let key = p.old.raw().unwrap();
    let (d, v) = open(t.path(), &p.ks);
    assert_eq!(d.root(), t.path().join(DIR_NAME));
    assert_eq!(value_of(&v.unwrap()), "sk-rotated-0123456789");
    assert!(!d.root().join(PENDING_REKEY_FILE).exists(), "the rotation is finished");
    assert!(p.cur_is(&key) && p.old.raw().is_none());
}

/// A rotation stopped before its key reached the store: the pending file opens with no
/// item and is removed; the legacy key opens the vault and is migrated.
#[test]
fn state_pending_rotation_before_the_store() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let legacy = legacy_layout(t.path(), &*p.old);
    let nowhere = MemoryKeyStore::new();
    crash_after_store(&legacy, || {
        let mut v = VaultFile::open(&legacy, Unlock::KeyStore(&*p.old)).unwrap();
        v.rekey(NewKey::KeyStore(&nowhere)).unwrap();
    });
    let (d, v) = open(t.path(), &p.ks);
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert!(!d.root().join(PENDING_REKEY_FILE).exists());
    assert!(p.cur.raw().is_some() && p.old.raw().is_none());
}

/// A new build's rotation stopped after the store while the legacy item was still there
/// (its copy had failed): the new item holds the pending file's key, the legacy item the
/// old file's. The next start moves the directory (the new item opens the pending file),
/// finishes the rotation and leaves the legacy item.
#[test]
fn state_pending_rotation_under_the_new_item_with_the_legacy_item_kept() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    legacy_layout(t.path(), &*p.old);
    let old_key = p.old.raw().unwrap();
    p.cur.fail_store(true);
    let (d, v) = open(t.path(), &p.ks);
    let mut v = v.unwrap();
    p.cur.fail_store(false);
    let dir = d.root().to_path_buf();
    crash_after_store(&dir, || v.rekey(NewKey::KeyStore(&p.ks)).unwrap());
    drop(v);
    let new_key = p.cur.raw().unwrap();
    assert!(new_key != old_key);
    let (d, v) = open(t.path(), &p.restart());
    assert_eq!(d.root(), t.path().join(DIR_NAME));
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert!(!d.root().join(PENDING_REKEY_FILE).exists());
    assert!(p.cur_is(&new_key));
    assert!(p.old_is(&old_key), "a different value: left as it is");
}

/// An old build ran after the move and the migration: it found no `connections/` and no
/// legacy item, made a new `connections/` and a new vault under a new legacy item. The new
/// build uses `vault/` with its own item; the old build's directory and item are left.
#[test]
fn state_an_old_build_started_fresh_after_the_migration() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    legacy_layout(t.path(), &*p.old);
    let (_, v) = open(t.path(), &p.ks);
    drop(v.unwrap());
    let key = p.cur.raw().unwrap();
    old_build_saves_a_key(t.path(), &*p.old);
    let old_dir = t.path().join(LEGACY_DIR_NAME);
    let old_key = p.old.raw().unwrap();
    let before = files(&old_dir);
    let (d, v) = open(t.path(), &p.restart());
    assert_eq!(d.root(), t.path().join(DIR_NAME));
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert!(d.notice().is_some());
    assert_eq!(files(&old_dir), before);
    assert!(p.cur_is(&key) && p.old_is(&old_key));
}

/// The first start of the new build, then an old build that saves a
/// key, then the new build again. At every point a crash can stop the first start (after
/// the copy, after the rename, after the open, after the delete), the second start opens
/// the original vault with the original key.
#[test]
fn an_old_build_between_two_starts_never_orphans_the_key() {
    #[derive(Debug, Clone, Copy)]
    enum Stop {
        Nothing,
        AfterCopy,
        RenameFailed,
        AfterRename,
        AfterOpen,
        Done,
    }
    for stop in [Stop::Nothing, Stop::AfterCopy, Stop::RenameFailed, Stop::AfterRename, Stop::AfterOpen, Stop::Done] {
        let t = tempfile::tempdir().unwrap();
        let p = pair();
        let legacy = legacy_layout(t.path(), &*p.old);
        let key = p.old.raw().unwrap();
        match stop {
            Stop::Nothing => {}
            Stop::AfterCopy => p.cur.store(&key).unwrap(),
            // The first start's rename failed (as on Windows with a file held open) and
            // its load completed on `connections/`.
            Stop::RenameFailed => {
                p.cur.store(&key).unwrap();
                let v = VaultFile::open_with_legacy(&legacy, Unlock::KeyStore(&p.restart()), true).unwrap();
                drop(v);
                assert!(p.old_is(&key), "{stop:?}: the legacy item is kept in the legacy folder");
            }
            Stop::AfterRename | Stop::AfterOpen => {
                p.cur.store(&key).unwrap();
                std::fs::rename(&legacy, t.path().join(DIR_NAME)).unwrap();
            }
            Stop::Done => {
                // The real first start, through the service: load, then quit.
                let mut r = through_the_service::Run::start(t.path(), p.restart());
                r.run(ferrum_vault::service::Command::Load).unwrap();
                drop(r);
                assert!(p.cur_is(&key), "{stop:?}: the load alone put the key under the new name");
            }
        }
        // The old build starts (and if it cannot open the vault, the user starts over),
        // then saves a key.
        let started = old_build_starts(t.path(), &*p.old);
        assert!(started.is_ok(), "{stop:?}: the old build reported {started:?}");
        old_build_saves_a_key(t.path(), &*p.old);
        let (d, v) = open(t.path(), &p.restart());
        assert_eq!(d.root(), t.path().join(DIR_NAME), "{stop:?}");
        assert_eq!(value_of(&v.unwrap_or_else(|e| panic!("{stop:?}: {e}"))), VALUE, "{stop:?}");
        assert!(p.cur_is(&key), "{stop:?}: the original key, under the new name");
    }
}

// ---------------------------------------------------------------------------------------
// Through the service (the thread that opens the directory and the vault)

mod through_the_service {
    use super::*;
    use ferrum_vault::engine::SystemClock;
    use ferrum_vault::fake_http::{Fault, FakeServer, Script};
    use ferrum_vault::model::{Instance, Reference, Template};
    use ferrum_vault::service::{Command, Event, Failure, Outcome, Service, ServiceConfig, Snapshot, VaultState};
    use std::sync::mpsc::Receiver;
    use std::time::Duration;

    pub(super) struct Run {
        s: Service,
        rx: Receiver<Event>,
        last: Option<Arc<Snapshot>>,
        early: Vec<(u64, Result<Outcome, Failure>)>,
    }

    impl Run {
        pub(super) fn start(cfg: &Path, ks: MigratingKeyStore) -> Run {
            Run::with(cfg, Arc::new(ks))
        }

        fn with(cfg: &Path, ks: Arc<dyn KeyStore>) -> Run {
            let c = ServiceConfig {
                config_dir: cfg.to_path_buf(),
                keystore: ks,
                clock: Arc::new(SystemClock::new()),
                wall: std::sync::Arc::new(std::time::SystemTime::now), // (the new ServiceConfig member wall)
                kdf: KdfParams { m_kib: 64, t: 1, p: 1 },
                protection_switch: false, // (the new ServiceConfig member; no switch here)
                os_roots: false,
                version: "test".into(),
            };
            let (s, rx) = Service::start(c, Arc::new(|| {}));
            Run { s, rx, last: None, early: Vec::new() }
        }

        pub(super) fn run(&mut self, c: Command) -> Result<Outcome, Failure> {
            let id = self.s.send(c);
            self.wait(id)
        }

        fn wait(&mut self, id: u64) -> Result<Outcome, Failure> {
            if let Some(i) = self.early.iter().position(|(got, _)| *got == id) {
                return self.early.remove(i).1;
            }
            loop {
                match self.rx.recv_timeout(Duration::from_secs(20)).expect("an event within 20 s") {
                    Event::Snapshot(s) => self.last = Some(s),
                    Event::Finished { id: got, result } if got == id => return result,
                    Event::Finished { id: got, result } => self.early.push((got, result)),
                    _ => {}
                }
            }
        }

        fn snap(&self) -> &Snapshot {
            self.last.as_deref().expect("a snapshot")
        }
    }

    /// A legacy layout: the load alone moves the directory and the key (copy, rename,
    /// open, delete); the vault stays locked.
    #[test]
    fn a_legacy_layout_is_settled_by_the_load() {
        let t = tempfile::tempdir().unwrap();
        let p = pair();
        legacy_layout(t.path(), &*p.old);
        let key = p.old.raw().unwrap();
        let mut r = Run::start(t.path(), p.restart());
        r.run(Command::Load).unwrap();
        assert_eq!(r.snap().dir.as_deref(), Some(&*t.path().join(DIR_NAME)));
        assert!(!t.path().join(LEGACY_DIR_NAME).exists());
        assert_eq!(r.snap().vault, VaultState::Locked);
        assert!(p.cur_is(&key), "the key is under the new name after the load");
        assert!(p.old.raw().is_none(), "and the legacy item, verified, is deleted");
        assert!(r.snap().notices.is_empty(), "{:?}", r.snap().notices);
        r.run(Command::Unlock { passphrase: SecretValue::from_str_copy("unused") }).unwrap();
        assert_eq!(r.snap().vault, VaultState::Open);
    }

    /// The vault opens only with the key under the old name, and the new entry does not
    /// match: the user is told once, in a sentence that holds no key.
    #[test]
    fn a_key_only_under_the_old_name_is_told_once() {
        let t = tempfile::tempdir().unwrap();
        let p = pair();
        legacy_layout(t.path(), &*p.old);
        let other = b"bmV3LWl0ZW0tbm90LW9wZW5pbmctaXQtMDEyMzQ1Njc=".to_vec();
        p.cur.store(&other).unwrap();
        let key = p.old.raw().unwrap();
        let mut r = Run::start(t.path(), p.restart());
        r.run(Command::Load).unwrap();
        r.run(Command::Unlock { passphrase: SecretValue::from_str_copy("unused") }).unwrap();
        r.run(Command::Lock).unwrap();
        r.run(Command::Unlock { passphrase: SecretValue::from_str_copy("unused") }).unwrap();
        let notices = &r.snap().notices;
        assert_eq!(notices.len(), 1, "one notice per run: {notices:?}");
        let n = &notices[0];
        assert!(n.contains("opens with the older keyring entry") && n.starts_with(char::is_uppercase), "{n}");
        assert!(n.contains("\"Ferrum Vault\" does not match this vault"), "it names the entry: {n}");
        assert!(n.contains("only key of a vault folder that was moved aside, or of a file named vault.bin.damaged-(date)"), "and whose key it may be: {n}");
        assert!(n.contains("Leaving both entries in place is safe"), "{n}");
        assert!(n.contains("Credential Manager on Windows, Keychain Access on macOS") && n.contains("only if no such folder or file is wanted"), "where, and when not: {n}");
        for n in notices {
            for v in [&key, &other] {
                assert!(!n.contains(std::str::from_utf8(v).unwrap()), "a notice holds a key");
            }
        }
        assert!(p.cur_is(&other) && p.old_is(&key), "neither item changed");
    }

    /// A run on the legacy directory (its move failed) follows when another Ferrum moves
    /// it, and writes to the new place.
    #[cfg(unix)]
    #[test]
    fn a_run_on_the_legacy_directory_follows_the_move() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let cfg = t.path().join("cfg");
        let p = pair();
        let legacy = legacy_layout(&cfg, &*p.old);
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o500)).unwrap();
        let mut r = Run::start(&cfg, p.restart());
        let loaded = r.run(Command::Load);
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o700)).unwrap();
        loaded.unwrap();
        assert_eq!(r.snap().dir.as_deref(), Some(&*legacy));
        assert!(r.snap().notices.iter().any(|n| n.contains(&legacy.display().to_string())), "the failed move is told");
        // Another Ferrum starts and moves it.
        let other = VaultDir::open(&cfg, &p.restart()).unwrap();
        assert_eq!(other.root(), cfg.join(DIR_NAME));
        r.run(Command::Unlock { passphrase: SecretValue::from_str_copy("unused") }).unwrap();
        assert_eq!(r.snap().dir.as_deref(), Some(&*cfg.join(DIR_NAME)));
        assert_eq!(r.snap().vault, VaultState::Open);
        assert!(!legacy.exists(), "not made again");
    }

    fn catalogs(origin: &str) -> Template {
        serde_json::from_value(serde_json::json!({
            "name": "catalogs",
            "base_url": format!("{origin}/p/{{project}}/{{env}}"),
            "has_projects": true,
            "environments": [{"name": "stage"}, {"name": "tst"}, {"name": "prod", "protected": true}],
            "auth": {"scheme": "basic", "username": "public_key", "password": "secret_key"},
            "test": {"method": "GET", "path": "/echo", "expect": "200-299"}
        }))
        .unwrap()
    }

    fn save(r: &str, pk: &str, sk: &str) -> Command {
        Command::SaveInstance {
            based_on: None, // The new member (the digest of the entry the form opened on)
            instance: Instance::new(&Reference::parse(r).unwrap()),
            secrets: vec![("public_key".into(), SecretValue::from_str_copy(pk)), ("secret_key".into(), SecretValue::from_str_copy(sk))],
            keep_previous: false,
            seen: None, test_first: false,
        }
    }

    /// A run on `connections/` (its move failed) with a test in flight;
    /// another Ferrum moves the directory; the test's call is logged, then a template save
    /// and a key save. Nothing makes `connections/` again and the new item is unchanged.
    #[cfg(unix)]
    #[test]
    fn a_run_on_a_moved_directory_never_makes_it_again() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let (mut script, keys) = Script::catalogs("project,env,public_key,secret_key\nCatalog,stage,pk-mig-0001,sk-mig-0001\n");
        script.faults.insert("catalog".into(), Fault { delay_ms: 1500, ..Fault::default() });
        let server = FakeServer::start(script).unwrap();
        let k = &keys[0];
        let t = tempfile::tempdir().unwrap();
        let cfg = t.path().join("cfg");
        let p = pair();
        // A vault with one instance, laid out by a build before the rename.
        {
            let seed = Arc::new(MemoryKeyStore::new());
            let mut r = Run::with(&cfg, seed.clone());
            r.run(Command::Load).unwrap();
            r.run(Command::SaveTemplate { based_on: None, template: catalogs(&server.origin()), ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
            r.run(save("catalogs/catalog/stage", &k.public_key, &k.secret_key)).unwrap();
            drop(r);
            std::fs::rename(cfg.join(DIR_NAME), cfg.join(LEGACY_DIR_NAME)).unwrap();
            p.old.store(&seed.raw().unwrap()).unwrap();
        }
        let legacy = cfg.join(LEGACY_DIR_NAME);
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o500)).unwrap();
        let mut r = Run::start(&cfg, p.restart());
        let loaded = r.run(Command::Load);
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o700)).unwrap();
        loaded.unwrap();
        assert_eq!(r.snap().dir.as_deref(), Some(&*legacy));
        let cur = p.cur.raw().expect("the key copied at load");
        // A test in flight (the server waits 1.5 s), then the move by another Ferrum.
        let test = r.s.send(Command::Test { refs: vec![Reference::parse("catalogs/catalog/stage").unwrap()] });
        std::thread::sleep(Duration::from_millis(300));
        let other = VaultDir::open(&cfg, &p.restart()).unwrap();
        assert_eq!(other.root(), cfg.join(DIR_NAME));
        assert!(!legacy.exists());
        // While the test runs: a template save and a key save (a new vault would be made).
        let mut t2 = catalogs(&server.origin());
        t2.name = "second".into();
        let _ = r.run(Command::SaveTemplate { based_on: None, template: t2, ca_seen: None, seen: None, replaces: None }); // The new based_on member
        let _ = r.run(save("catalogs/other/stage", "pk-other-0001", "sk-other-0001"));
        let _ = r.wait(test);
        let _ = r.run(save("catalogs/third/stage", "pk-third-0001", "sk-third-0001"));
        assert!(!legacy.exists(), "connections/ was made again");
        assert!(p.cur_is(&cur), "the new item is unchanged");
        let v = VaultFile::open(&cfg.join(DIR_NAME), Unlock::KeyStore(&p.restart())).unwrap();
        assert!(v.get(&SecretId::parse("conn:catalogs/catalog/stage#secret_key").unwrap()).is_some(), "the moved vault still opens");
    }

    /// A store pair whose reads are counted.
    fn counted(cur: &Arc<Counting>, old: &Arc<Counting>) -> MigratingKeyStore {
        MigratingKeyStore::new(cur.clone(), old.clone())
    }

    /// The eager open at load happens only while a key is being moved. Settled: one
    /// legacy read and no open. Permanent states (a legacy item that differs, in either
    /// folder): no open. During a migration: one open, which finishes it.
    #[test]
    fn the_load_opens_the_vault_only_while_a_key_is_moved() {
        let other = b"b3RoZXItbGVnYWN5LWl0ZW0tMDEyMzQ1Njc4OWFiY2Q=".to_vec();
        // Settled: vault/ and its key under the new name only.
        let t = tempfile::tempdir().unwrap();
        let (cur, old) = (Arc::new(Counting::default()), Arc::new(Counting::default()));
        legacy_layout(t.path(), &cur.inner);
        std::fs::rename(t.path().join(LEGACY_DIR_NAME), t.path().join(DIR_NAME)).unwrap();
        let mut r = Run::start(t.path(), counted(&cur, &old));
        r.run(Command::Load).unwrap();
        drop(r);
        assert_eq!((old.reads(), cur.reads()), (1, 0), "settled: one legacy read, no open");
        // Permanent: vault/ with its key, and a different legacy item (an old build's).
        old.inner.store(&other).unwrap();
        let (c0, o0) = (cur.reads(), old.reads());
        let mut r = Run::start(t.path(), counted(&cur, &old));
        r.run(Command::Load).unwrap();
        drop(r);
        assert_eq!((old.reads() - o0, cur.reads() - c0), (1, 1), "a differing pair: both read once, no open");
        assert!(old.inner.raw().as_deref() == Some(&other[..]), "left as it is");
        // Permanent: connections/ with a different new item that does not open it.
        let t = tempfile::tempdir().unwrap();
        let (cur, old) = (Arc::new(Counting::default()), Arc::new(Counting::default()));
        legacy_layout(t.path(), &old.inner);
        cur.inner.store(b"bmV3LWl0ZW0tbm90LW9wZW5pbmctaXQtMDEyMzQ1Njc=").unwrap();
        let mut r = Run::start(t.path(), counted(&cur, &old));
        r.run(Command::Load).unwrap();
        drop(r);
        assert!(t.path().join(LEGACY_DIR_NAME).is_dir());
        assert_eq!((old.reads(), cur.reads()), (1, 1), "the key step's reads, no open");
        // During a migration (vault/ moved, key only under the old name): one open.
        let t = tempfile::tempdir().unwrap();
        let (cur, old) = (Arc::new(Counting::default()), Arc::new(Counting::default()));
        legacy_layout(t.path(), &old.inner);
        let key = old.inner.raw().unwrap();
        std::fs::rename(t.path().join(LEGACY_DIR_NAME), t.path().join(DIR_NAME)).unwrap();
        let mut r = Run::start(t.path(), counted(&cur, &old));
        r.run(Command::Load).unwrap();
        drop(r);
        assert!(cur.inner.raw().as_deref() == Some(&key[..]) && old.inner.raw().is_none(), "the open moved the key");
    }

    /// The rename fails and the load completes on `connections/`: the legacy item is
    /// kept, so an old build started next opens the vault and reports nothing missing.
    #[cfg(unix)]
    #[test]
    fn after_a_failed_rename_an_old_build_still_opens_the_vault() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let cfg = t.path().join("cfg");
        let p = pair();
        let legacy = legacy_layout(&cfg, &*p.old);
        let key = p.old.raw().unwrap();
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o500)).unwrap();
        let mut r = Run::start(&cfg, p.restart());
        let loaded = r.run(Command::Load);
        let unlocked = r.run(Command::Unlock { passphrase: SecretValue::from_str_copy("unused") });
        drop(r);
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o700)).unwrap();
        loaded.unwrap();
        unlocked.unwrap();
        assert!(legacy.join(VAULT_FILE).exists());
        assert!(p.cur_is(&key) && p.old_is(&key), "copied, and the legacy item kept");
        assert_eq!(old_build_starts(&cfg, &*p.old), Ok(()), "the old build opens it");
        assert!(legacy.join(VAULT_FILE).exists(), "and did not start over");
    }

    /// `may_create`, folder moved away: a run on `connections/` with a test in flight;
    /// another Ferrum moves the folder; an old build then makes an empty `connections/`
    /// again. A key save must not make a new vault there (its key would replace the moved
    /// vault's under the new name).
    #[cfg(unix)]
    #[test]
    fn no_new_vault_in_a_folder_that_was_moved_away() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let (mut script, keys) = Script::catalogs("project,env,public_key,secret_key\nCatalog,stage,pk-mig-0001,sk-mig-0001\n");
        script.faults.insert("catalog".into(), Fault { delay_ms: 1500, ..Fault::default() });
        let server = FakeServer::start(script).unwrap();
        let k = &keys[0];
        let t = tempfile::tempdir().unwrap();
        let cfg = t.path().join("cfg");
        let p = pair();
        {
            let seed = Arc::new(MemoryKeyStore::new());
            let mut r = Run::with(&cfg, seed.clone());
            r.run(Command::Load).unwrap();
            r.run(Command::SaveTemplate { based_on: None, template: catalogs(&server.origin()), ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
            r.run(save("catalogs/catalog/stage", &k.public_key, &k.secret_key)).unwrap();
            drop(r);
            std::fs::rename(cfg.join(DIR_NAME), cfg.join(LEGACY_DIR_NAME)).unwrap();
            p.old.store(&seed.raw().unwrap()).unwrap();
        }
        let legacy = cfg.join(LEGACY_DIR_NAME);
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o500)).unwrap();
        let mut r = Run::start(&cfg, p.restart());
        let loaded = r.run(Command::Load);
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o700)).unwrap();
        loaded.unwrap();
        let cur = p.cur.raw().expect("the key copied at load");
        let test = r.s.send(Command::Test { refs: vec![Reference::parse("catalogs/catalog/stage").unwrap()] });
        std::thread::sleep(Duration::from_millis(300));
        VaultDir::open(&cfg, &p.restart()).unwrap();
        // An old build makes `connections/` again and saves its templates there.
        private_dir(&legacy);
        std::fs::copy(cfg.join(DIR_NAME).join("connections.json"), legacy.join("connections.json")).unwrap();
        let saved = r.run(save("catalogs/other/stage", "pk-other-0001", "sk-other-0001"));
        let _ = r.wait(test);
        assert!(saved.is_err(), "refused");
        assert!(!legacy.join(VAULT_FILE).exists(), "no vault made in the old folder");
        assert!(p.cur_is(&cur), "the new item is unchanged");
    }

    /// `may_create`, a legacy vault file beside: both folders, `vault/` in use without a
    /// vault file, `connections/vault.bin` there. A key save is refused, naming both.
    #[test]
    fn no_new_vault_beside_the_legacy_vault_file_through_the_service() {
        let t = tempfile::tempdir().unwrap();
        let p = pair();
        let legacy = legacy_layout(t.path(), &*p.old);
        let new = t.path().join(DIR_NAME);
        private_dir(&new);
        std::fs::write(new.join("connections.json"), b"{}\n").unwrap();
        let mut r = Run::start(t.path(), p.restart());
        r.run(Command::Load).unwrap();
        r.run(Command::SaveTemplate { based_on: None, template: catalogs("http://127.0.0.1:9"), ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
        let e = r.run(save("catalogs/catalog/stage", "pk-0001-abcdef", "sk-0001-abcdef")).expect_err("refused");
        assert!(e.message.contains(&legacy.display().to_string()) && e.message.contains(&new.display().to_string()), "{}", e.message);
        assert!(!new.join(VAULT_FILE).exists());
        assert!(p.cur.raw().is_none());
    }

    /// `may_create`, `vault` is a link: a run on `connections/` later finds `vault` as a
    /// link to a folder holding a vault file. A key save is refused (no new vault is made
    /// here), and the message does not tell the user to restart: Ferrum refuses a linked
    /// folder, so a restart would not use it. Without the guard the save would make a
    /// vault in `connections/`.
    #[cfg(unix)]
    #[test]
    fn no_new_vault_beside_a_linked_vault_folder_holding_a_vault_file() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let cfg = t.path().join("cfg");
        let legacy = cfg.join(LEGACY_DIR_NAME);
        std::fs::create_dir_all(&cfg).unwrap();
        private_dir(&legacy);
        let p = pair();
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o500)).unwrap();
        let mut r = Run::start(&cfg, p.restart());
        let loaded = r.run(Command::Load);
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o700)).unwrap();
        loaded.unwrap();
        assert_eq!(r.snap().dir.as_deref(), Some(&*legacy));
        r.run(Command::SaveTemplate { based_on: None, template: catalogs("http://127.0.0.1:9"), ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
        let target = t.path().join("elsewhere");
        private_dir(&target);
        VaultFile::create(&target, NewKey::KeyStore(&MemoryKeyStore::new())).unwrap();
        std::os::unix::fs::symlink(&target, cfg.join(DIR_NAME)).unwrap();
        let e = r.run(save("catalogs/catalog/stage", "pk-0001-abcdef", "sk-0001-abcdef")).expect_err("refused");
        assert!(e.message.contains("does not make a new vault here"), "{}", e.message);
        assert!(e.message.contains("link") && !e.message.contains("Restart Ferrum to use"), "{}", e.message);
        assert!(!legacy.join(VAULT_FILE).exists(), "no vault made in the legacy folder");
        assert!(p.cur.raw().is_none() && p.old.raw().is_none(), "no key written");
    }

    /// The "folder in use is now ..." notice names the folder the run is in once it has
    /// followed a move: the same folder the snapshot reports, and never the folder the run
    /// left. (The notice is raised in `Service::dir`, after the reopen, from the folder the
    /// open chose; the test cannot make the open choose another folder than `vault/` here,
    /// so it pins the notice to the snapshot's folder rather than to a fixed name.)
    #[cfg(unix)]
    #[test]
    fn the_folder_notice_names_the_folder_the_run_ended_in() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let cfg = t.path().join("cfg");
        let legacy = cfg.join(LEGACY_DIR_NAME);
        std::fs::create_dir_all(&cfg).unwrap();
        private_dir(&legacy);
        let p = pair();
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o500)).unwrap();
        let mut r = Run::start(&cfg, p.restart());
        let loaded = r.run(Command::Load);
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o700)).unwrap();
        loaded.unwrap();
        VaultDir::open(&cfg, &p.restart()).unwrap();
        r.run(Command::SaveTemplate { based_on: None, template: catalogs("http://127.0.0.1:9"), ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
        let snap = r.snap();
        let in_use = snap.dir.clone().expect("a folder in use");
        assert_ne!(in_use, legacy, "the run followed the move");
        let named: Vec<&String> = snap.notices.iter().filter(|n| n.contains("The vault folder in use is now")).collect();
        assert_eq!(named.len(), 1, "{:?}", snap.notices);
        assert!(named[0].contains(&in_use.display().to_string()), "{} vs {}", named[0], in_use.display());
        assert!(!named[0].contains(&legacy.display().to_string()), "{}", named[0]);
        assert_eq!(*named[0], format!("The vault folder in use is now {}, which holds no vault file.", in_use.display()));
    }

    /// A key-store vault made while the folder in use is `connections/` (its rename
    /// failed) gets its key under both names, so an old build opens it; a later start whose
    /// rename works ends with `vault/` and the new item only.
    #[cfg(unix)]
    #[test]
    fn a_vault_made_in_the_legacy_folder_has_its_key_under_both_names() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let cfg = t.path().join("cfg");
        let legacy = cfg.join(LEGACY_DIR_NAME);
        std::fs::create_dir_all(&cfg).unwrap();
        private_dir(&legacy);
        let p = pair();
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o500)).unwrap();
        let mut r = Run::start(&cfg, p.restart());
        let loaded = r.run(Command::Load);
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o700)).unwrap();
        loaded.unwrap();
        assert_eq!(r.snap().dir.as_deref(), Some(&*legacy));
        r.run(Command::SaveTemplate { based_on: None, template: catalogs("http://127.0.0.1:9"), ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
        r.run(save("catalogs/catalog/stage", "pk-0001-abcdef", "sk-0001-abcdef")).unwrap();
        drop(r);
        let key = p.cur.raw().expect("the new item");
        assert!(p.old_is(&key), "the same key under the old name");
        assert_eq!(old_build_starts(&cfg, &*p.old), Ok(()), "an old build opens it");
        let mut r = Run::start(&cfg, p.restart());
        r.run(Command::Load).unwrap();
        drop(r);
        assert!(cfg.join(DIR_NAME).join(VAULT_FILE).exists() && !legacy.exists(), "moved");
        assert!(p.cur_is(&key) && p.old.raw().is_none(), "converged to the new item only");
    }

    /// The legacy store refuses the write: the creation fails and leaves nothing: no
    /// vault file, no new item.
    #[cfg(unix)]
    #[test]
    fn a_failing_legacy_store_fails_the_creation_cleanly() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let cfg = t.path().join("cfg");
        let legacy = cfg.join(LEGACY_DIR_NAME);
        std::fs::create_dir_all(&cfg).unwrap();
        private_dir(&legacy);
        let p = pair();
        p.old.fail_store(true);
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o500)).unwrap();
        let mut r = Run::start(&cfg, p.restart());
        let loaded = r.run(Command::Load);
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o700)).unwrap();
        loaded.unwrap();
        r.run(Command::SaveTemplate { based_on: None, template: catalogs("http://127.0.0.1:9"), ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
        assert!(r.run(save("catalogs/catalog/stage", "pk-0001-abcdef", "sk-0001-abcdef")).is_err(), "refused");
        drop(r);
        assert!(!legacy.join(VAULT_FILE).exists(), "no vault file");
        assert!(p.cur.raw().is_none() && p.old.raw().is_none(), "no item");
    }

    /// Start Over, then a key save, in the legacy folder: the new vault's key is under
    /// both names; an old build opens it.
    #[cfg(unix)]
    #[test]
    fn start_over_in_the_legacy_folder_keeps_both_names() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let cfg = t.path().join("cfg");
        let p = pair();
        let legacy = legacy_layout(&cfg, &*p.old);
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o500)).unwrap();
        let mut r = Run::start(&cfg, p.restart());
        let loaded = r.run(Command::Load);
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o700)).unwrap();
        loaded.unwrap();
        r.run(Command::Unlock { passphrase: SecretValue::from_str_copy("unused") }).unwrap();
        r.run(Command::StartOver).unwrap();
        r.run(Command::SaveTemplate { based_on: None, template: catalogs("http://127.0.0.1:9"), ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
        r.run(save("catalogs/catalog/stage", "pk-0001-abcdef", "sk-0001-abcdef")).unwrap();
        drop(r);
        let key = p.cur.raw().unwrap();
        assert!(p.old_is(&key), "the new key under both names");
        assert!(legacy.join(VAULT_FILE).exists());
        assert_eq!(old_build_starts(&cfg, &*p.old), Ok(()));
    }

    /// Two lasting broken states (no new item and a legacy item that does not open the
    /// vault; equal items that do not open it): the load tries to open once per run, not
    /// at every load.
    #[test]
    fn a_failed_open_at_load_is_not_tried_again_in_the_run() {
        for equal in [false, true] {
            let t = tempfile::tempdir().unwrap();
            let elsewhere = MemoryKeyStore::new();
            legacy_layout(t.path(), &elsewhere);
            std::fs::rename(t.path().join(LEGACY_DIR_NAME), t.path().join(DIR_NAME)).unwrap();
            let (cur, old) = (Arc::new(Counting::default()), Arc::new(Counting::default()));
            let stray = b"b2xkLWl0ZW0tbm90LW9wZW5pbmctaXQtMDEyMzQ1Njc=";
            old.inner.store(stray).unwrap();
            if equal {
                cur.inner.store(stray).unwrap();
            }
            let mut r = Run::start(t.path(), counted(&cur, &old));
            r.run(Command::Load).unwrap();
            let after_first = (cur.reads(), old.reads());
            assert!(after_first.0 >= 2, "equal={equal}: the first load tried to open: {after_first:?}");
            r.run(Command::Load).unwrap();
            assert_eq!((cur.reads(), old.reads()), after_first, "equal={equal}: no second attempt in the run");
        }
    }

    /// The refusal to make a vault while both folders exist says that a restart
    /// finishes the move when `vault/` holds only what the move clears (here a lock that
    /// was held at the load).
    #[test]
    fn the_refusal_says_a_restart_finishes_the_move() {
        let t = tempfile::tempdir().unwrap();
        let p = pair();
        legacy_layout(t.path(), &*p.old);
        let new = t.path().join(DIR_NAME);
        private_dir(&new);
        let lock = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(new.join(LOCK_FILE)).unwrap();
        lock.lock().unwrap();
        let mut r = Run::start(t.path(), p.restart());
        r.run(Command::Load).unwrap();
        assert_eq!(r.snap().dir.as_deref(), Some(&*new), "a held lock: nothing cleared");
        drop(lock);
        let e = r.run(Command::SetPassphrase { new: SecretValue::from_str_copy("correct horse battery staple") }).expect_err("refused");
        assert!(e.message.contains("Restart Ferrum"), "{}", e.message);
    }

    /// A refused key step beside a `vault/` that holds only leftovers. The
    /// run stays on `connections/`: `vault/` is not taken for a move at every command (the
    /// vault stays open, the folder is chosen once, no more key store reads). A real move
    /// by another process afterwards is still followed.
    #[test]
    fn a_refused_key_step_beside_leftovers_is_not_taken_for_a_move() {
        let t = tempfile::tempdir().unwrap();
        let (cur, old) = (Arc::new(Counting::default()), Arc::new(Counting::default()));
        let legacy = legacy_layout(t.path(), &old.inner);
        let new = t.path().join(DIR_NAME);
        private_dir(&new);
        private_dir(&new.join("log"));
        cur.inner.fail_store(true);
        let mut r = Run::start(t.path(), counted(&cur, &old));
        r.run(Command::Load).unwrap();
        assert_eq!(r.snap().dir.as_deref(), Some(&*legacy), "the key step refused");
        r.run(Command::Unlock { passphrase: SecretValue::from_str_copy("unused") }).unwrap();
        assert_eq!(r.snap().vault, VaultState::Open);
        let reads = (cur.reads(), old.reads());
        for n in 0..3 {
            let mut tp = catalogs("http://127.0.0.1:9");
            tp.name = format!("t{n}");
            r.run(Command::SaveTemplate { based_on: None, template: tp, ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
        }
        assert_eq!(r.snap().vault, VaultState::Open, "still open");
        assert_eq!(r.snap().dir.as_deref(), Some(&*legacy));
        assert_eq!((cur.reads(), old.reads()), reads, "no choice again, no key store read");
        assert!(new.join("log").is_dir(), "vault/ untouched");
        // Another Ferrum clears `vault/` and moves the folder: followed.
        std::fs::remove_dir(new.join("log")).unwrap();
        std::fs::remove_dir(&new).unwrap();
        std::fs::rename(&legacy, &new).unwrap();
        // I-A: an old build then makes an empty `connections/` again. The move is
        // still followed (`vault/` now holds more than leftovers).
        private_dir(&legacy);
        let items = (cur.inner.raw(), old.inner.raw());
        let mut tp = catalogs("http://127.0.0.1:9");
        tp.name = "after".into();
        r.run(Command::SaveTemplate { based_on: None, template: tp, ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
        assert_eq!(r.snap().dir.as_deref(), Some(&*new), "the move is followed");
        assert!((cur.inner.raw(), old.inner.raw()) == items, "both items unchanged");
    }

    /// I-A: a run on `connections/` whose `vault/` existed at the choice, with a
    /// test in flight (so it does not follow a move); another Ferrum moves the folder, opens
    /// the vault and deletes the legacy item; an old build makes `connections/` again with
    /// its templates. A key save in the stale run must not make a vault there: the moved
    /// vault's key would be replaced under both names.
    #[cfg(unix)]
    #[test]
    fn a_stale_run_on_the_old_folder_makes_no_vault_beside_a_moved_one() {
        let (mut script, keys) = Script::catalogs("project,env,public_key,secret_key\nCatalog,stage,pk-mig-0001,sk-mig-0001\n");
        script.faults.insert("catalog".into(), Fault { delay_ms: 1500, ..Fault::default() });
        let server = FakeServer::start(script).unwrap();
        let k = &keys[0];
        let t = tempfile::tempdir().unwrap();
        let cfg = t.path().join("cfg");
        let p = pair();
        {
            let seed = Arc::new(MemoryKeyStore::new());
            let mut r = Run::with(&cfg, seed.clone());
            r.run(Command::Load).unwrap();
            r.run(Command::SaveTemplate { based_on: None, template: catalogs(&server.origin()), ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
            r.run(save("catalogs/catalog/stage", &k.public_key, &k.secret_key)).unwrap();
            drop(r);
            std::fs::rename(cfg.join(DIR_NAME), cfg.join(LEGACY_DIR_NAME)).unwrap();
            p.old.store(&seed.raw().unwrap()).unwrap();
        }
        let (legacy, new) = (cfg.join(LEGACY_DIR_NAME), cfg.join(DIR_NAME));
        private_dir(&new);
        private_dir(&new.join("log"));
        // Ferrum A: its key step refuses, so it runs on `connections/` beside the leftovers.
        p.cur.fail_store(true);
        let mut r = Run::start(&cfg, p.restart());
        r.run(Command::Load).unwrap();
        assert_eq!(r.snap().dir.as_deref(), Some(&*legacy));
        let test = r.s.send(Command::Test { refs: vec![Reference::parse("catalogs/catalog/stage").unwrap()] });
        std::thread::sleep(Duration::from_millis(300));
        // Ferrum B: moves the folder, opens the vault, deletes the legacy item.
        p.cur.fail_store(false);
        let b = VaultDir::open(&cfg, &p.restart()).unwrap();
        assert_eq!(b.root(), new);
        drop(VaultFile::open_with_legacy(&new, Unlock::KeyStore(&p.restart()), false).unwrap());
        assert!(p.old.raw().is_none(), "B deleted the legacy item");
        // An old build: `connections/` again, with its templates.
        private_dir(&legacy);
        std::fs::copy(new.join("connections.json"), legacy.join("connections.json")).unwrap();
        let items = (p.cur.raw(), p.old.raw());
        let saved = r.run(save("catalogs/other/stage", "pk-other-0001", "sk-other-0001"));
        let _ = r.wait(test);
        let e = saved.expect_err("refused");
        assert!(!legacy.join(VAULT_FILE).exists(), "no vault made in the old folder");
        assert!((p.cur.raw(), p.old.raw()) == items, "both items unchanged");
        assert!(e.message.contains(&new.display().to_string()), "{}", e.message);
    }

    /// A run follows a move to a folder that holds no vault file: the user is
    /// told which folder is now in use and that it holds no vault.
    #[cfg(unix)]
    #[test]
    fn following_a_move_to_a_folder_without_a_vault_is_told() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let cfg = t.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        private_dir(&cfg.join(LEGACY_DIR_NAME));
        let p = pair();
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o500)).unwrap();
        let mut r = Run::start(&cfg, p.restart());
        let loaded = r.run(Command::Load);
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o700)).unwrap();
        loaded.unwrap();
        VaultDir::open(&cfg, &p.restart()).unwrap();
        r.run(Command::SaveTemplate { based_on: None, template: catalogs("http://127.0.0.1:9"), ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
        let new = cfg.join(DIR_NAME);
        assert_eq!(r.snap().dir.as_deref(), Some(&*new));
        let told = r.snap().notices.iter().any(|n| n.contains(&new.display().to_string()) && n.contains("holds no vault file"));
        assert!(told, "{:?}", r.snap().notices);
    }
}

// ---------------------------------------------------------------------------------------

/// A different new item and a vault file that cannot be read: no answer, so no rename;
/// the next start (file readable again) decides.
#[cfg(unix)]
#[test]
fn an_unreadable_vault_file_with_a_different_new_item_is_not_moved() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let legacy = legacy_layout(t.path(), &*p.old);
    let other = b"bmV3LWl0ZW0tbm90LW9wZW5pbmctaXQtMDEyMzQ1Njc=".to_vec();
    p.cur.store(&other).unwrap();
    let key = p.old.raw().unwrap();
    let file = legacy.join(VAULT_FILE);
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    let d = VaultDir::open(t.path(), &p.ks);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
    let d = d.unwrap();
    assert_eq!(d.root(), legacy, "not moved while the vault file cannot be read");
    assert!(d.notice().is_some_and(|n| n.contains("could not be read")), "{:?}", d.notice());
    assert!(p.cur_is(&other) && p.old_is(&key));
}

/// A vault file that was read and that neither item decrypts: a definite answer, no
/// key to protect, so the folder moves (and both items are left as they are).
#[test]
fn a_vault_file_neither_item_opens_is_moved() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let elsewhere = MemoryKeyStore::new();
    legacy_layout(t.path(), &elsewhere);
    let (x, y) = (b"bmV3LWl0ZW0tbm90LW9wZW5pbmctaXQtMDEyMzQ1Njc=".to_vec(), b"b2xkLWl0ZW0tbm90LW9wZW5pbmctaXQtMDEyMzQ1Njc=".to_vec());
    p.cur.store(&x).unwrap();
    p.old.store(&y).unwrap();
    let d = VaultDir::open(t.path(), &p.ks).unwrap();
    assert_eq!(d.root(), t.path().join(DIR_NAME));
    assert!(p.cur_is(&x) && p.old_is(&y));
}

/// Another process moves the folder between this one's failed rename and its check of
/// the folder: the check does not make `connections/` again, and `vault/` is used.
#[cfg(unix)]
#[test]
fn a_move_between_the_failed_rename_and_the_check_is_followed() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let cfg = t.path().join("cfg");
    let p = pair();
    let legacy = legacy_layout(&cfg, &*p.old);
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o500)).unwrap();
    let c = ferrum_vault::store::choose_dir(&cfg, &p.ks);
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(c.legacy, "the rename failed");
    std::fs::rename(&legacy, cfg.join(DIR_NAME)).unwrap(); // the other process
    let d = VaultDir::open_chosen(&cfg, c, &p.ks).unwrap();
    assert!(!legacy.exists(), "connections/ was made again");
    assert_eq!(d.root(), cfg.join(DIR_NAME));
}

/// An empty `connections/` beside a used `vault/` (an old build that only loaded) is
/// removed, and nothing is said.
#[test]
fn an_empty_legacy_folder_beside_a_used_one_is_removed_silently() {
    let t = tempfile::tempdir().unwrap();
    let new = t.path().join(DIR_NAME);
    private_dir(&new);
    std::fs::write(new.join("connections.json"), b"{}\n").unwrap();
    private_dir(&t.path().join(LEGACY_DIR_NAME));
    let d = VaultDir::open(t.path(), &plain()).unwrap();
    assert_eq!(d.root(), new);
    assert_eq!(d.notice(), None);
    assert!(!t.path().join(LEGACY_DIR_NAME).exists());
}

/// A `vault/` holding only an empty `log/` and a stray lock file counts as empty: those
/// are removed and the legacy folder moves.
#[test]
fn a_new_folder_with_only_an_empty_log_and_a_lock_is_replaced_by_the_move() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let legacy = legacy_layout(t.path(), &*p.old);
    let new = t.path().join(DIR_NAME);
    private_dir(&new);
    private_dir(&new.join("log"));
    std::fs::write(new.join(LOCK_FILE), b"").unwrap();
    let before = files(&legacy);
    let (d, v) = open(t.path(), &p.ks);
    assert_eq!(d.root(), new);
    assert_eq!(d.notice(), None);
    assert!(!legacy.exists());
    assert_eq!(files(&new), before);
    assert_eq!(value_of(&v.unwrap()), VALUE);
}

/// Anything else in `vault/` (here a non-empty log) leaves both folders as they are,
/// and the notice says the vault file is in the old folder, with its path.
#[test]
fn the_notice_says_which_folder_holds_the_vault_file() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let legacy = legacy_layout(t.path(), &*p.old);
    let new = t.path().join(DIR_NAME);
    private_dir(&new);
    private_dir(&new.join("log"));
    std::fs::write(new.join("log").join("catalogs.jsonl"), b"{}\n").unwrap();
    std::fs::write(new.join(LOCK_FILE), b"").unwrap();
    let d = VaultDir::open(t.path(), &p.ks).unwrap();
    assert_eq!(d.root(), new);
    assert!(new.join("log").join("catalogs.jsonl").exists() && new.join(LOCK_FILE).exists(), "left as it is");
    let n = d.notice().expect("a notice");
    assert!(n.contains(&legacy.join(VAULT_FILE).display().to_string()), "{n}");
}

/// On a system without a key store (Linux builds), a legacy folder whose vault header
/// does not read is moved like any other; with a new item present and a file that cannot
/// be read it still is not.
#[test]
fn an_unavailable_legacy_store_counts_as_no_legacy_item() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join(LEGACY_DIR_NAME);
    private_dir(&dir);
    std::fs::write(dir.join(VAULT_FILE), b"not a vault").unwrap();
    let ks = MigratingKeyStore::new(Arc::new(MemoryKeyStore::unavailable("no keyring")), Arc::new(MemoryKeyStore::unavailable("no keyring")));
    let d = VaultDir::open(t.path(), &ks).unwrap();
    assert_eq!(d.root(), t.path().join(DIR_NAME));
}

#[cfg(unix)]
#[test]
fn an_unavailable_legacy_store_with_a_new_item_and_an_unreadable_file_is_not_moved() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let elsewhere = MemoryKeyStore::new();
    let legacy = legacy_layout(t.path(), &elsewhere);
    let cur = Arc::new(MemoryKeyStore::new());
    cur.store(b"bmV3LWl0ZW0tbm90LW9wZW5pbmctaXQtMDEyMzQ1Njc=").unwrap();
    let ks = MigratingKeyStore::new(cur, Arc::new(MemoryKeyStore::unavailable("no keyring")));
    let file = legacy.join(VAULT_FILE);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    let d = VaultDir::open(t.path(), &ks);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(d.unwrap().root(), legacy);
}

// ---------------------------------------------------------------------------------------

/// The two-folders notice says which folder this build uses and which an older build
/// uses, and to keep the keyring entries with whichever folder is moved away.
#[test]
fn the_two_folders_notice_says_who_uses_which() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let legacy = legacy_layout(t.path(), &*p.old);
    let new = t.path().join(DIR_NAME);
    private_dir(&new);
    std::fs::write(new.join("connections.json"), b"{}\n").unwrap();
    let n = VaultDir::open(t.path(), &p.ks).unwrap().notice().expect("a notice").to_string();
    assert!(n.contains(&format!("this build uses {}", new.display())), "{n}");
    assert!(n.contains(&format!("an older build of Ferrum uses {}", legacy.display())), "{n}");
    assert!(n.contains("keep the system keyring entries"), "{n}");
}

/// `MigratingKeyStore::delete` never deletes the legacy item (only the open in
/// `vault/` does, after a key opened the vault there).
#[test]
fn delete_keeps_the_legacy_item() {
    let p = pair();
    p.cur.store(b"same").unwrap();
    p.old.store(b"same").unwrap();
    assert!(p.ks.delete().unwrap());
    assert!(p.cur.raw().is_none() && p.old_is(b"same"));
}

/// A `vault` that cannot be checked is not taken for a move.
#[cfg(unix)]
#[test]
fn only_a_directory_at_vault_is_a_move() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let cfg = t.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    private_dir(&cfg.join(LEGACY_DIR_NAME));
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o500)).unwrap();
    let first = VaultDir::open(&cfg, &plain()).unwrap();
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(first.is_legacy());
    std::fs::write(cfg.join(DIR_NAME), b"a file").unwrap();
    assert!(!first.moved_away(), "a file named vault is not a move");
    std::fs::remove_file(cfg.join(DIR_NAME)).unwrap();
    std::os::unix::fs::symlink(t.path(), cfg.join(DIR_NAME)).unwrap();
    assert!(!first.moved_away(), "a link named vault is not a move");
}

/// A truncated and an oversized vault file are read and opened by neither item: a
/// definite answer, so the folder moves; both items stay.
#[test]
fn a_truncated_or_oversized_vault_file_is_a_definite_answer() {
    for oversized in [false, true] {
        let t = tempfile::tempdir().unwrap();
        let p = pair();
        let legacy = legacy_layout(t.path(), &*p.old);
        let f = std::fs::OpenOptions::new().write(true).open(legacy.join(VAULT_FILE)).unwrap();
        f.set_len(if oversized { 65 * 1024 * 1024 } else { 10 }).unwrap();
        drop(f);
        let other = b"bmV3LWl0ZW0tbm90LW9wZW5pbmctaXQtMDEyMzQ1Njc=".to_vec();
        p.cur.store(&other).unwrap();
        let key = p.old.raw().unwrap();
        let d = VaultDir::open(t.path(), &p.ks).unwrap();
        assert_eq!(d.root(), t.path().join(DIR_NAME), "oversized={oversized}");
        assert!(p.cur_is(&other) && p.old_is(&key), "oversized={oversized}");
    }
}

/// A link named `log` or `vault.lock` in `vault/`: not a leftover; nothing is removed.
#[cfg(unix)]
#[test]
fn links_in_the_new_folder_are_not_leftovers() {
    for name in ["log", LOCK_FILE] {
        let t = tempfile::tempdir().unwrap();
        let p = pair();
        let legacy = legacy_layout(t.path(), &*p.old);
        let new = t.path().join(DIR_NAME);
        private_dir(&new);
        let target = t.path().join("target");
        private_dir(&target);
        std::os::unix::fs::symlink(&target, new.join(name)).unwrap();
        let d = VaultDir::open(t.path(), &p.ks).unwrap();
        assert_eq!(d.root(), new, "{name}");
        assert!(std::fs::symlink_metadata(new.join(name)).unwrap().file_type().is_symlink(), "{name}: left");
        assert!(legacy.join(VAULT_FILE).exists() && target.is_dir());
    }
}

/// A lock file that is not empty is not a leftover.
#[test]
fn a_lock_file_with_content_is_not_a_leftover() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    legacy_layout(t.path(), &*p.old);
    let new = t.path().join(DIR_NAME);
    private_dir(&new);
    std::fs::write(new.join(LOCK_FILE), b"x").unwrap();
    let d = VaultDir::open(t.path(), &p.ks).unwrap();
    assert_eq!(d.root(), new);
    assert!(new.join(LOCK_FILE).exists());
}

/// A lock on `vault/vault.lock` held by another Ferrum: nothing in `vault/` is removed.
#[test]
fn a_held_lock_leaves_the_new_folder_alone() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let legacy = legacy_layout(t.path(), &*p.old);
    let new = t.path().join(DIR_NAME);
    private_dir(&new);
    private_dir(&new.join("log"));
    let lock = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(new.join(LOCK_FILE)).unwrap();
    lock.lock().unwrap();
    let d = VaultDir::open(t.path(), &p.ks).unwrap();
    assert_eq!(d.root(), new);
    assert!(new.join(LOCK_FILE).exists() && new.join("log").is_dir(), "left as it is");
    assert!(d.notice().is_some_and(|n| n.contains("Restart Ferrum")), "the restart hint: {:?}", d.notice());
    assert!(legacy.join(VAULT_FILE).exists());
    drop(lock);
}

/// The key step runs before `vault/` is cleared: when it refuses, `vault/` is left.
#[test]
fn a_refused_key_step_leaves_the_new_folder() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let legacy = legacy_layout(t.path(), &*p.old);
    let new = t.path().join(DIR_NAME);
    private_dir(&new);
    private_dir(&new.join("log"));
    p.cur.fail_store(true);
    let d = VaultDir::open(t.path(), &p.ks).unwrap();
    assert_eq!(d.root(), legacy, "not moved");
    assert!(new.join("log").is_dir(), "vault/ not cleared");
}

/// The old-build model's Start Over runs: in the state only an older version could leave
/// (`connections/` with its key under the new name only), the old build reports the key
/// missing and starts over; the file it set aside still opens with the new item.
#[test]
fn the_old_build_model_starts_over_when_the_key_is_missing() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    let legacy = legacy_layout(t.path(), &*p.old);
    let key = p.old.raw().unwrap();
    p.cur.store(&key).unwrap();
    p.old.delete().unwrap();
    let started = old_build_starts(t.path(), &*p.old);
    assert!(started.is_err(), "the key is reported missing");
    assert!(!legacy.join(VAULT_FILE).exists(), "Start Over moved the vault file aside");
    let aside = names(&legacy).into_iter().find(|n| n.starts_with("vault.bin.damaged-")).expect("the file set aside");
    let check = tempfile::tempdir().unwrap();
    std::fs::copy(legacy.join(aside), check.path().join(VAULT_FILE)).unwrap();
    let v = VaultFile::open(check.path(), Unlock::KeyStore(&*p.cur)).unwrap();
    assert_eq!(value_of(&v), VALUE);
}

// ---------------------------------------------------------------------------------------

/// A store whose next read after a write gives another value, once.
#[derive(Default)]
struct ReadBackDiffers {
    inner: MemoryKeyStore,
    armed: AtomicBool,
}

impl KeyStore for ReadBackDiffers {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        if self.armed.swap(false, Ordering::SeqCst) {
            return Ok(Some(Zeroizing::new(b"another-value".to_vec())));
        }
        self.inner.load()
    }
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError> {
        self.inner.store(value)?;
        self.armed.store(true, Ordering::SeqCst);
        Ok(())
    }
    fn delete(&self) -> Result<bool, KeyStoreError> {
        self.inner.delete()
    }
}

fn legacy_dir(t: &tempfile::TempDir) -> PathBuf {
    let dir = t.path().join(LEGACY_DIR_NAME);
    private_dir(&dir);
    dir
}

/// The legacy item held a value and the new item's write fails: the legacy item holds
/// that value again, and no vault file is made.
#[test]
fn both_names_put_back_the_legacy_item_when_the_new_write_fails() {
    use ferrum_vault::keystore::BothItems;
    let t = tempfile::tempdir().unwrap();
    let dir = legacy_dir(&t);
    let p = pair();
    p.old.store(b"previous-legacy-value").unwrap();
    p.cur.fail_store(true);
    assert!(VaultFile::create(&dir, NewKey::KeyStore(&BothItems::new(&p.ks))).is_err());
    assert!(p.old_is(b"previous-legacy-value"), "put back");
    assert!(p.cur.raw().is_none() && !dir.join(VAULT_FILE).exists());
}

/// The legacy item held a value and its read-back differs: put back, no vault file.
#[test]
fn both_names_put_back_the_legacy_item_when_the_read_back_differs() {
    use ferrum_vault::keystore::BothItems;
    let t = tempfile::tempdir().unwrap();
    let dir = legacy_dir(&t);
    let cur = Arc::new(MemoryKeyStore::new());
    let old = Arc::new(ReadBackDiffers::default());
    old.inner.store(b"previous-legacy-value").unwrap();
    let ks = MigratingKeyStore::new(cur.clone(), old.clone());
    assert!(VaultFile::create(&dir, NewKey::KeyStore(&BothItems::new(&ks))).is_err());
    assert!(old.inner.raw().as_deref() == Some(&b"previous-legacy-value"[..]), "put back");
    assert!(cur.raw().is_none() && !dir.join(VAULT_FILE).exists());
}

/// The legacy item was empty and the new item's write fails: empty again.
#[test]
fn both_names_leave_an_empty_legacy_item_empty_when_the_new_write_fails() {
    use ferrum_vault::keystore::BothItems;
    let t = tempfile::tempdir().unwrap();
    let dir = legacy_dir(&t);
    let p = pair();
    p.cur.fail_store(true);
    assert!(VaultFile::create(&dir, NewKey::KeyStore(&BothItems::new(&p.ks))).is_err());
    assert!(p.old.raw().is_none(), "empty again");
    assert!(!dir.join(VAULT_FILE).exists());
}

/// m-2: both items were written and then the vault file's write fails: both hold what they
/// held before.
#[cfg(unix)]
#[test]
fn both_names_put_back_both_items_when_the_file_write_fails() {
    use ferrum_vault::keystore::BothItems;
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let dir = legacy_dir(&t);
    std::fs::write(dir.join(LOCK_FILE), b"").unwrap();
    let p = pair();
    p.cur.store(b"previous-new-value").unwrap();
    p.old.store(b"previous-legacy-value").unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let made = VaultFile::create(&dir, NewKey::KeyStore(&BothItems::new(&p.ks)));
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(made.is_err(), "the file could not be written");
    assert!(p.cur_is(b"previous-new-value") && p.old_is(b"previous-legacy-value"), "both put back");
    assert!(!dir.join(VAULT_FILE).exists());
}

/// m-5: `connections` is a file or a link beside a used `vault/`: not "two vault folders".
#[test]
fn a_file_named_connections_is_not_a_second_vault_folder() {
    let t = tempfile::tempdir().unwrap();
    let new = t.path().join(DIR_NAME);
    private_dir(&new);
    std::fs::write(new.join("connections.json"), b"{}\n").unwrap();
    std::fs::write(t.path().join(LEGACY_DIR_NAME), b"a file").unwrap();
    let d = VaultDir::open(t.path(), &plain()).unwrap();
    assert!(!d.notice().is_some_and(|n| n.contains("Two vault folders")), "{:?}", d.notice());
    #[cfg(unix)]
    {
        std::fs::remove_file(t.path().join(LEGACY_DIR_NAME)).unwrap();
        std::os::unix::fs::symlink(t.path(), t.path().join(LEGACY_DIR_NAME)).unwrap();
        let d = VaultDir::open(t.path(), &plain()).unwrap();
        assert!(!d.notice().is_some_and(|n| n.contains("Two vault folders")), "{:?}", d.notice());
    }
}

// ---------------------------------------------------------------------------------------

/// I-A: a run on the legacy folder sees a vault file in `vault/` (the mirror of
/// `legacy_vault_beside`).
#[cfg(unix)]
#[test]
fn a_run_on_the_old_folder_sees_a_vault_file_in_the_new_one() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let cfg = t.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    private_dir(&cfg.join(LEGACY_DIR_NAME));
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o500)).unwrap();
    let d = VaultDir::open(&cfg, &plain()).unwrap();
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(d.is_legacy() && d.new_vault_beside().is_none());
    private_dir(&cfg.join(DIR_NAME));
    std::fs::write(cfg.join(DIR_NAME).join(VAULT_FILE), b"x").unwrap();
    assert_eq!(d.new_vault_beside(), Some(cfg.join(DIR_NAME).join(VAULT_FILE)));
}

/// `abandon` puts back only an item that still holds what this creation wrote; one
/// another process changed in between is left.
#[test]
fn abandon_leaves_an_item_changed_since_the_write() {
    use ferrum_vault::keystore::BothItems;
    let p = pair();
    p.cur.store(b"before-new").unwrap();
    p.old.store(b"before-legacy").unwrap();
    let both = BothItems::new(&p.ks);
    both.store(b"this-creation").unwrap();
    p.cur.store(b"another-process").unwrap();
    both.abandon();
    assert!(p.cur_is(b"another-process"), "changed since: left");
    assert!(p.old_is(b"before-legacy"), "unchanged since: put back");
}
