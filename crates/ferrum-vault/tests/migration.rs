//! The move from the names of before the rename (directory
//! `connections`, key store service `Ferrum Connections`) to `vault` and `Ferrum Vault`.
//! In-memory key stores and temporary directories only: no test here reads, writes or
//! deletes the real OS store or the real config directory.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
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

/// Open as the service does: the directory, then the vault with the key store.
fn open(cfg: &Path, ks: &dyn KeyStore) -> (VaultDir, Result<VaultFile, VaultFileError>) {
    let d = VaultDir::open(cfg).expect("the vault directory");
    let v = VaultFile::open(d.root(), Unlock::KeyStore(ks));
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
    assert_eq!(p.cur.raw().as_deref(), Some(&key[..]), "the same key under the new service");
    assert_eq!(p.old.raw(), None, "the legacy item is deleted");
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
    let d = VaultDir::open(cfg).unwrap();
    let mut v = VaultFile::create(d.root(), NewKey::KeyStore(&*p.cur)).unwrap();
    v.apply(vec![set(VALUE)]).unwrap();
    drop(v);
    let stale = b"c3RhbGUtbGVnYWN5LWl0ZW0tMDEyMzQ1Njc4OWFiY2Q=".to_vec();
    p.old.store(&stale).unwrap();
    let cur = p.cur.raw().unwrap();
    let (_, v) = open(cfg, &p.ks);
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert_eq!(p.cur.raw().unwrap(), cur);
    assert_eq!(p.old.raw().unwrap(), stale, "the legacy item is left as it is");
}

/// 3. Neither item: a new vault's key goes under the new service only.
#[test]
fn neither_item_a_new_vault_goes_under_the_new_service_only() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    assert_eq!(setup(&p.ks), Setup::KeyStore);
    let d = VaultDir::open(t.path()).unwrap();
    VaultFile::create(d.root(), NewKey::KeyStore(&p.ks)).unwrap();
    assert!(p.cur.raw().is_some());
    assert_eq!(p.old.raw(), None);
    assert_eq!(d.root(), t.path().join(DIR_NAME));
    assert!(!t.path().join(LEGACY_DIR_NAME).exists());
}

/// 4. The write of the new item fails: the legacy item stays, the vault opens with it, and
///    the next start migrates.
#[test]
fn a_failed_write_of_the_new_item_keeps_the_legacy_one_and_the_vault_opens() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    legacy_layout(t.path(), &*p.old);
    let key = p.old.raw().unwrap();
    p.cur.fail_store(true);
    let (_, v) = open(t.path(), &p.ks);
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert_eq!(p.cur.raw(), None);
    assert_eq!(p.old.raw().unwrap(), key, "kept");
    p.cur.fail_store(false);
    let (_, v) = open(t.path(), &p.restart());
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert_eq!(p.cur.raw().unwrap(), key);
    assert_eq!(p.old.raw(), None);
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
    assert_eq!(p.cur.raw().unwrap(), key);
    assert_eq!(p.old.raw(), None);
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
    assert_eq!(p.old.raw(), None);
    // A legacy item that appears later (an old build's new vault elsewhere) is not touched.
    let other = b"b3RoZXItbGVnYWN5LWl0ZW0tMDEyMzQ1Njc4OWFiY2Q=".to_vec();
    p.old.store(&other).unwrap();
    v.rekey(NewKey::KeyStore(&p.ks)).unwrap();
    assert_ne!(p.cur.raw().unwrap(), key, "a new key");
    assert_eq!(p.old.raw().unwrap(), other);
    drop(v);
    let (_, v) = open(t.path(), &p.restart());
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert_eq!(p.old.raw().unwrap(), other);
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
    assert_eq!(map.get(SERVICE, &mine).unwrap(), key);
    assert_eq!(map.get(LEGACY_SERVICE, &mine), None);
    assert_eq!(map.get(LEGACY_SERVICE, ACCOUNT).unwrap(), b"the-real-default-item");
    assert_eq!(map.get(LEGACY_SERVICE, &theirs).unwrap(), b"another-directory-item");
    assert_eq!(map.get(SERVICE, ACCOUNT), None);
    assert_eq!(map.get(SERVICE, &theirs), None);
}

/// The key-store probe of a directory without a vault reads, and changes nothing: a legacy
/// item is moved only once it has opened the vault it belongs to.
#[test]
fn the_probe_moves_nothing() {
    let p = pair();
    p.old.store(b"b3JwaGFuLWxlZ2FjeS1pdGVtLTAxMjM0NTY3ODlhYmNk").unwrap();
    assert_eq!(setup(&p.ks), Setup::KeyStore);
    assert_eq!(p.cur.raw(), None);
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

/// The copy reads back different: the legacy item is kept and used; the next open finds a
/// neither.
#[test]
fn a_copy_that_reads_back_different_keeps_the_legacy_item() {
    let t = tempfile::tempdir().unwrap();
    let old = Arc::new(MemoryKeyStore::new());
    let cur = Arc::new(Garbling(MemoryKeyStore::new()));
    legacy_layout(t.path(), &*old);
    let key = old.raw().unwrap();
    let ks = MigratingKeyStore::new(cur.clone(), old.clone());
    let (_, v) = open(t.path(), &ks);
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert_eq!(old.raw().unwrap(), key, "kept");
    let garbled = cur.0.raw().unwrap();
    let (_, v) = open(t.path(), &MigratingKeyStore::new(cur.clone(), old.clone()));
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert_eq!(old.raw().unwrap(), key);
    assert_eq!(cur.0.raw().unwrap(), garbled, "not written over");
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
    assert!(matches!(v, Err(VaultFileError::WrongKey)), "{v:?}");
    assert_eq!((p.cur.raw(), p.old.raw()), (cur, old));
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
    let d = VaultDir::open(t.path()).unwrap();
    assert_eq!(d.root(), t.path().join(DIR_NAME));
    assert!(!d.is_legacy());
    assert!(!legacy.exists(), "the legacy directory is gone");
    assert_eq!(files(d.root()), before, "the same files, the same bytes");
    assert_eq!(std::fs::read(d.root().join("log").join("catalogs.jsonl")).unwrap(), b"{}\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(ino(d.root()), dir_ino, "moved, not copied");
        assert_eq!(ino(&d.root().join("vault.bin")), file_ino);
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(d.root()), 0o700, "owner only, kept by the rename");
        assert_eq!(mode(&d.root().join("vault.bin")), 0o600);
        assert_eq!(mode(&d.root().join("connections.json")), 0o600);
    }
    assert_eq!(d.notice(), None);
}

/// The rename keeps the directory's mode: shown with a mode `ensure_private_dir` would
/// not leave (it forces 0700), read before the vault directory is checked again.
#[cfg(unix)]
#[test]
fn the_move_keeps_the_owner_only_mode() {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    let legacy = t.path().join(LEGACY_DIR_NAME);
    private_dir(&legacy);
    std::fs::write(legacy.join("connections.json"), b"{}").unwrap();
    std::fs::set_permissions(&legacy, std::fs::Permissions::from_mode(0o700)).unwrap();
    let moved = ferrum_vault::store::choose_dir(t.path());
    assert_eq!(moved.root, t.path().join(DIR_NAME));
    assert_eq!(std::fs::metadata(&moved.root).unwrap().permissions().mode() & 0o777, 0o700);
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
    let d = VaultDir::open(t.path()).unwrap();
    assert_eq!(d.root(), new);
    assert_eq!(files(&legacy), before, "untouched");
    let n = d.notice().expect("one warning");
    assert!(n.contains(&new.display().to_string()) && n.contains(&legacy.display().to_string()), "{n}");
}

#[test]
fn neither_directory_the_new_one_is_made() {
    let t = tempfile::tempdir().unwrap();
    let d = VaultDir::open(&t.path().join("cfg")).unwrap();
    assert_eq!(d.root(), t.path().join("cfg").join(DIR_NAME));
    assert!(d.root().is_dir());
    assert!(!t.path().join("cfg").join(LEGACY_DIR_NAME).exists());
    assert_eq!(d.notice(), None);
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
    let (d, v) = open(&cfg, &p.ks);
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(d.root(), legacy);
    assert!(d.is_legacy());
    assert!(d.notice().expect("one warning").contains(&legacy.display().to_string()));
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert!(!cfg.join(DIR_NAME).exists());
    let (d, v) = open(&cfg, &p.restart());
    assert_eq!(d.root(), cfg.join(DIR_NAME));
    assert!(!legacy.exists());
    assert_eq!(value_of(&v.unwrap()), VALUE);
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
    let first = VaultDir::open(&cfg).unwrap();
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(first.is_legacy() && !first.moved_away());
    let second = VaultDir::open(&cfg).unwrap();
    assert_eq!(second.root(), cfg.join(DIR_NAME));
    assert!(first.moved_away());
    let p = pair();
    assert!(VaultFile::create(first.root(), NewKey::KeyStore(&p.ks)).is_err(), "no vault in a directory that is gone");
    assert!(!legacy.exists());
    assert_eq!(p.cur.raw(), None, "and no key written");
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
    let c = ferrum_vault::store::choose_dir(&cfg);
    assert_eq!(c.root, cfg.join(LEGACY_DIR_NAME), "used as before");
    assert!(c.notice.expect("logged").contains("symbolic link"));
    // As before the rename, a linked directory is refused.
    assert!(VaultDir::open(&cfg).is_err());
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
    let c = ferrum_vault::store::choose_dir(&cfg);
    assert_eq!(c.root, cfg.join(DIR_NAME));
    assert!(c.notice.is_some());
    assert!(VaultDir::open(&cfg).is_err(), "a linked directory is refused, as before");
    assert_eq!(files(&legacy), before);
    assert!(std::fs::symlink_metadata(cfg.join(DIR_NAME)).unwrap().file_type().is_symlink());
    assert!(names(&target).is_empty());
}

/// Two processes start at once: both may try the move; one wins and the other finds the
/// Threads stand in for the processes (the move is one rename either way).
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
        assert_eq!(p.old.raw(), None);
    }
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

/// The directory moved, the process ended before the vault was opened: the legacy item
/// alone. The next start opens and migrates.
#[test]
fn state_moved_directory_and_legacy_item() {
    let t = tempfile::tempdir().unwrap();
    let p = pair();
    legacy_layout(t.path(), &*p.old);
    drop(VaultDir::open(t.path()).unwrap());
    assert!(t.path().join(DIR_NAME).is_dir() && p.old.raw().is_some() && p.cur.raw().is_none());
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
    assert_eq!(p.cur.raw().unwrap(), key);
}

/// A rotation of an old build stopped after its store got the new key: the legacy item
/// holds the pending file's key. The next start moves the directory, finishes the rotation
/// with the legacy key and migrates that key.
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
    assert_eq!(value_of(&v.unwrap()), "sk-rotated-0123456789");
    assert!(!d.root().join(PENDING_REKEY_FILE).exists(), "the rotation is finished");
    assert_eq!(p.cur.raw().unwrap(), key);
    assert_eq!(p.old.raw(), None);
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
/// (its migration had failed): the new item holds the pending file's key, the legacy item
/// the old file's. The next open finishes the rotation and leaves the legacy item.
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
    assert_ne!(new_key, old_key);
    let (_, v) = open(t.path(), &p.restart());
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert!(!dir.join(PENDING_REKEY_FILE).exists());
    assert_eq!(p.cur.raw().unwrap(), new_key);
    assert_eq!(p.old.raw().unwrap(), old_key, "a different value: left as it is");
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
    // The old build: the legacy names only.
    let old_dir = legacy_layout(t.path(), &*p.old);
    let old_key = p.old.raw().unwrap();
    let before = files(&old_dir);
    let (d, v) = open(t.path(), &p.restart());
    assert_eq!(d.root(), t.path().join(DIR_NAME));
    assert_eq!(value_of(&v.unwrap()), VALUE);
    assert!(d.notice().is_some());
    assert_eq!(files(&old_dir), before);
    assert_eq!((p.cur.raw().unwrap(), p.old.raw().unwrap()), (key, old_key));
}

// ---------------------------------------------------------------------------------------
// Through the service (the thread that opens the directory and the vault)

mod through_the_service {
    use super::*;
    use ferrum_vault::engine::SystemClock;
    use ferrum_vault::service::{Command, Event, Outcome, Failure, Service, ServiceConfig, Snapshot, VaultState};
    use std::sync::mpsc::Receiver;
    use std::time::Duration;

    struct Run {
        s: Service,
        rx: Receiver<Event>,
        last: Option<Arc<Snapshot>>,
    }

    impl Run {
        fn start(cfg: &Path, ks: MigratingKeyStore) -> Run {
            let c = ServiceConfig {
                config_dir: cfg.to_path_buf(),
                keystore: Arc::new(ks),
                clock: Arc::new(SystemClock::new()),
                kdf: KdfParams { m_kib: 64, t: 1, p: 1 },
                os_roots: false,
                version: "test".into(),
            };
            let (s, rx) = Service::start(c, Arc::new(|| {}));
            Run { s, rx, last: None }
        }

        fn run(&mut self, c: Command) -> Result<Outcome, Failure> {
            let id = self.s.send(c);
            loop {
                match self.rx.recv_timeout(Duration::from_secs(10)).expect("an event within 10 s") {
                    Event::Snapshot(s) => self.last = Some(s),
                    Event::Finished { id: got, result } if got == id => return result,
                    _ => {}
                }
            }
        }

        fn snap(&self) -> &Snapshot {
            self.last.as_deref().expect("a snapshot")
        }
    }

    /// A legacy layout: the first command moves the directory; the first use of the vault
    /// opens it with the legacy item and moves the key.
    #[test]
    fn a_legacy_layout_opens_through_the_service() {
        let t = tempfile::tempdir().unwrap();
        let p = pair();
        legacy_layout(t.path(), &*p.old);
        let key = p.old.raw().unwrap();
        let mut r = Run::start(t.path(), p.restart());
        r.run(Command::Load).unwrap();
        assert_eq!(r.snap().dir.as_deref(), Some(&*t.path().join(DIR_NAME)));
        assert!(!t.path().join(LEGACY_DIR_NAME).exists());
        assert_eq!(r.snap().vault, VaultState::Locked);
        assert_eq!(p.old.raw().unwrap(), key, "not moved before the vault is opened");
        r.run(Command::Unlock { passphrase: SecretValue::from_str_copy("unused") }).unwrap();
        assert_eq!(r.snap().vault, VaultState::Open);
        assert_eq!(p.cur.raw().unwrap(), key);
        assert_eq!(p.old.raw(), None);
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
        // Another Ferrum starts and moves it.
        let other = VaultDir::open(&cfg).unwrap();
        assert_eq!(other.root(), cfg.join(DIR_NAME));
        r.run(Command::Unlock { passphrase: SecretValue::from_str_copy("unused") }).unwrap();
        assert_eq!(r.snap().dir.as_deref(), Some(&*cfg.join(DIR_NAME)));
        assert_eq!(r.snap().vault, VaultState::Open);
        assert!(!legacy.exists(), "not made again");
    }
}
