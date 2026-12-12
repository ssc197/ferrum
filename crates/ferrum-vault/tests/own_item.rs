//! Each key-store vault has its own store item (`vault-key-v2-<id>`, the id in the vault's
//! header), so a vault made in another folder (a second profile, `FERRUM_CONFIG_DIR`, a copy of
//! the folder moved elsewhere) never replaces the key of the first. A vault of before (no id,
//! the shared item `vault-key-v1`) keeps opening and moves to an item of its own at its first
//! open, a stop at any step leaving a vault that opens; the shared item is deleted only when it
//! is this vault's key. The switches of 5.6 and 5.7 touch only the vault's own items.
//! In-memory stores (`MemoryKeyRing`) and temporary folders only. Values are compared with
//! `assert!(a == b, ..)`: a failure never prints a key.

use std::path::Path;
use std::sync::Arc;

use ferrum_vault::engine::FakeClock;
use ferrum_vault::keystore::{ACCOUNT, KeyStore, LEGACY_SERVICE, MemoryKeyRing, SERVICE};
use ferrum_vault::secret::{SecretId, SecretValue};
use ferrum_vault::vault_file::*;
use ferrum_vault::vault_file::test_hooks;

const SECRET: &str = "sk-zq7canary-own-item-0123456789";
const OTHER: &str = "sk-zq7canary-other-vault-0123456789";

fn sv(s: &str) -> SecretValue {
    SecretValue::from_str_copy(s)
}

fn id() -> SecretId {
    SecretId::parse("mcp:github").unwrap()
}

fn put(v: &mut VaultFile, value: &str) {
    v.apply(vec![Change::Set { id: id(), value: sv(value), keep_previous: false, changed: "2026-12-12".into() }]).unwrap();
}

fn holds(v: &VaultFile, value: &str) -> bool {
    v.get(&id()).is_some_and(|s| s.expose() == value)
}

fn store_vault(dir: &Path, ks: &dyn KeyStore, value: &str) -> VaultFile {
    let mut v = VaultFile::create(dir, NewKey::KeyStore(ks)).unwrap();
    put(&mut v, value);
    v
}

fn open(dir: &Path, ks: &dyn KeyStore) -> Result<VaultFile, VaultFileError> {
    VaultFile::open(dir, Unlock::KeyStore(ks))
}

/// The accounts under `Ferrum Vault` that hold a value.
fn accounts(ring: &MemoryKeyRing) -> Vec<String> {
    ring.names().into_iter().filter(|(s, _)| s == SERVICE).map(|(_, a)| a).collect()
}

/// The bug: two vault folders of one user, both key-store, one store. Making the second vault
/// must not replace the first one's key.
#[test]
fn a_second_vault_never_breaks_the_first() {
    let ring = MemoryKeyRing::new();
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let ks = ring.store(ACCOUNT);
    drop(store_vault(a.path(), &ks, SECRET));
    // another profile on the same machine: the same shared account, its own folder
    let other = ring.store(ACCOUNT);
    drop(store_vault(b.path(), &other, OTHER));
    let va = open(a.path(), &ks).expect("the first vault still opens");
    assert!(holds(&va, SECRET));
    let vb = open(b.path(), &other).expect("the second vault opens");
    assert!(holds(&vb, OTHER));
    let acc = accounts(&ring);
    assert_eq!(acc.len(), 2, "one item per vault: {acc:?}");
    assert!(acc.iter().all(|a| a.starts_with("vault-key-v2-")), "{acc:?}");
    assert!(ring.item(SERVICE, ACCOUNT).raw().is_none(), "the shared item is not used by a new vault");
}

fn fast() -> KdfParams {
    KdfParams { m_kib: 64, t: 1, p: 1 }
}

fn files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

/// A vault of before: no id in its header, its key in the shared item `vault-key-v1` (made
/// through that one item, as a build of before made it).
fn vault_of_before(ring: &MemoryKeyRing, dir: &Path, value: &str) {
    let shared = ring.item(SERVICE, ACCOUNT);
    drop(store_vault(dir, &*shared, value));
    assert_eq!(VaultFile::probe_item(dir).unwrap(), None, "made without an id");
}

/// The own items (accounts `vault-key-v2-*`) that hold a value.
fn own_accounts(ring: &MemoryKeyRing) -> Vec<String> {
    accounts(ring).into_iter().filter(|a| a.starts_with("vault-key-v2-")).collect()
}

/// After a move: the header names the own item, which alone holds the key; the shared item is
/// gone; no pending file; the vault opens and holds `value`.
fn moved_and_opens(ring: &MemoryKeyRing, dir: &Path, value: &str) {
    let ks = ring.store(ACCOUNT);
    let v = open(dir, &ks).expect("opens");
    assert!(holds(&v, value));
    let acc = VaultFile::probe_item(dir).unwrap().expect("the header names the own item");
    assert_eq!(v.key_item().as_deref(), Some(acc.as_str()));
    assert_eq!(own_accounts(ring), vec![acc.clone()], "exactly one own item, none left behind");
    assert!(ring.item(SERVICE, ACCOUNT).raw().is_none(), "the shared item is deleted");
    assert!(!files(dir).iter().any(|f| f == PENDING_REKEY_FILE), "{:?}", files(dir));
}

#[test]
fn a_vault_of_before_keeps_opening_and_moves_to_its_own_item() {
    let ring = MemoryKeyRing::new();
    let d = tempfile::tempdir().unwrap();
    vault_of_before(&ring, d.path(), SECRET);
    let key = ring.item(SERVICE, ACCOUNT).raw().unwrap();
    let ks = ring.store(ACCOUNT);
    let mut v = open(d.path(), &ks).expect("a vault of before opens");
    assert!(holds(&v, SECRET));
    let acc = v.key_item().expect("moved at its first open");
    assert!(acc.starts_with("vault-key-v2-") && acc.len() == "vault-key-v2-".len() + 32, "{acc}");
    assert!(ring.item(SERVICE, &acc).raw() == Some(key), "the same key, under the vault's own item");
    // The handle goes on writing under the new header.
    put(&mut v, OTHER);
    drop(v);
    moved_and_opens(&ring, d.path(), OTHER);
}

/// A crash at each step of the move: the vault opens at the next start, and that open finishes
/// the move with the same item (none left behind).
#[test]
fn a_stop_at_each_step_of_the_move_leaves_a_vault_that_opens() {
    for stop in [test_hooks::Stop::MoveOnPending, test_hooks::Stop::MoveOnStored, test_hooks::Stop::MoveOnVerified, test_hooks::Stop::MoveOnCommitted] {
        let ring = MemoryKeyRing::new();
        let d = tempfile::tempdir().unwrap();
        vault_of_before(&ring, d.path(), SECRET);
        test_hooks::stop_at(Some(stop));
        let v = open(d.path(), &ring.store(ACCOUNT)).unwrap_or_else(|e| panic!("{stop:?}: the open itself stands: {e:?}"));
        assert!(holds(&v, SECRET), "{stop:?}");
        drop(v);
        test_hooks::stop_at(None);
        // What is left opens with the item its header names (checked without writing anything).
        let named = match VaultFile::probe_item(d.path()).unwrap() {
            Some(acc) => ring.item(SERVICE, &acc),
            None => ring.item(SERVICE, ACCOUNT),
        };
        assert_eq!(VaultFile::check_key_item(d.path(), &named.raw().unwrap()), KeyCheck::Opens, "{stop:?}: the item the header names opens it");
        moved_and_opens(&ring, d.path(), SECRET);
    }
}

/// A failed commit changes nothing (the own item is deleted again) and the next open moves it.
#[test]
fn a_failed_move_changes_nothing_and_the_next_open_moves_it() {
    let ring = MemoryKeyRing::new();
    let d = tempfile::tempdir().unwrap();
    vault_of_before(&ring, d.path(), SECRET);
    let key = ring.item(SERVICE, ACCOUNT).raw();
    test_hooks::fail_commit(true);
    let v = open(d.path(), &ring.store(ACCOUNT)).expect("opens");
    test_hooks::fail_commit(false);
    assert!(holds(&v, SECRET) && v.key_item().is_none());
    drop(v);
    assert_eq!(VaultFile::probe_item(d.path()).unwrap(), None);
    assert!(ring.item(SERVICE, ACCOUNT).raw() == key, "the shared item kept");
    assert!(own_accounts(&ring).is_empty(), "the own item written by the failed move is deleted");
    assert!(!files(d.path()).iter().any(|f| f == PENDING_REKEY_FILE));
    moved_and_opens(&ring, d.path(), SECRET);
}

/// The shared item is deleted only while it is this vault's key: after a stop between the commit
/// and the delete, an older build made its own vault and put its key there; the next open of
/// the moved vault leaves it, and that vault opens (and moves in its turn).
#[test]
fn a_shared_item_of_another_vault_is_never_deleted() {
    let ring = MemoryKeyRing::new();
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    vault_of_before(&ring, a.path(), SECRET);
    test_hooks::stop_at(Some(test_hooks::Stop::MoveOnCommitted));
    drop(open(a.path(), &ring.store(ACCOUNT)).unwrap());
    test_hooks::stop_at(None);
    // an older build, another folder: its new vault's key replaces the shared item
    vault_of_before(&ring, b.path(), OTHER);
    let theirs = ring.item(SERVICE, ACCOUNT).raw();
    let va = open(a.path(), &ring.store(ACCOUNT)).expect("the moved vault opens from its own item");
    assert!(holds(&va, SECRET));
    assert!(ring.item(SERVICE, ACCOUNT).raw() == theirs, "the other vault's key is left");
    drop(va);
    // the record was cleared: a later open reads the shared item no more
    let shared = ring.item(SERVICE, ACCOUNT);
    let loads = shared.loads();
    drop(open(a.path(), &ring.store(ACCOUNT)).unwrap());
    assert_eq!(shared.loads(), loads, "no read of the shared item once its record is cleared");
    // the other vault opens, and moves to its own item
    let vb = open(b.path(), &ring.store(ACCOUNT)).expect("the other vault opens");
    assert!(holds(&vb, OTHER) && vb.key_item().is_some());
    assert_eq!(own_accounts(&ring).len(), 2);
    assert!(ring.item(SERVICE, ACCOUNT).raw().is_none(), "deleted by its own vault's move");
    assert!(open(a.path(), &ring.store(ACCOUNT)).is_ok_and(|v| holds(&v, SECRET)));
}

/// A vault of before whose shared item holds another vault's key does not open, and nothing is
/// written or deleted.
#[test]
fn a_shared_item_that_does_not_open_the_vault_is_left() {
    let ring = MemoryKeyRing::new();
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    vault_of_before(&ring, a.path(), SECRET);
    vault_of_before(&ring, b.path(), OTHER);
    let theirs = ring.item(SERVICE, ACCOUNT).raw();
    assert!(matches!(open(a.path(), &ring.store(ACCOUNT)), Err(VaultFileError::WrongKey)));
    assert!(ring.item(SERVICE, ACCOUNT).raw() == theirs);
    assert!(own_accounts(&ring).is_empty());
    assert_eq!(VaultFile::probe_item(a.path()).unwrap(), None);
}

/// The item of before the rename (`Ferrum Connections`) still moves: to the shared item, then
/// to the vault's own one; neither old name is left.
#[test]
fn a_key_under_the_name_of_before_the_rename_moves_to_the_own_item() {
    let ring = MemoryKeyRing::new();
    let d = tempfile::tempdir().unwrap();
    let legacy = ring.item(LEGACY_SERVICE, ACCOUNT);
    drop(store_vault(d.path(), &*legacy, SECRET));
    let v = open(d.path(), &ring.store(ACCOUNT)).expect("opens with the item of before the rename");
    assert!(holds(&v, SECRET) && v.key_item().is_some());
    drop(v);
    assert!(legacy.raw().is_none(), "the item of before the rename is deleted");
    moved_and_opens(&ring, d.path(), SECRET);
}

/// In the folder of before the rename (an older build opens the vault there) nothing moves.
#[test]
fn nothing_moves_while_the_folder_of_before_the_rename_is_in_use() {
    let ring = MemoryKeyRing::new();
    let d = tempfile::tempdir().unwrap();
    vault_of_before(&ring, d.path(), SECRET);
    let v = VaultFile::open_with_legacy(d.path(), Unlock::KeyStore(&ring.store(ACCOUNT)), true).unwrap();
    assert!(holds(&v, SECRET) && v.key_item().is_none());
    assert!(own_accounts(&ring).is_empty());
    assert!(ring.item(SERVICE, ACCOUNT).raw().is_some());
}

/// A store whose drawn names are taken (an item is there under each): a new vault never writes
/// over one; it draws again, and gives up without writing anything when every draw is taken.
struct Taken {
    ring: MemoryKeyRing,
    inner: ferrum_vault::keystore::MigratingKeyStore,
    /// How many draws find their item taken.
    taken: std::sync::atomic::AtomicUsize,
}

impl KeyStore for Taken {
    fn load(&self) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, ferrum_vault::keystore::KeyStoreError> {
        self.inner.load()
    }
    fn store(&self, value: &[u8]) -> Result<(), ferrum_vault::keystore::KeyStoreError> {
        self.inner.store(value)
    }
    fn delete(&self) -> Result<bool, ferrum_vault::keystore::KeyStoreError> {
        self.inner.delete()
    }
    fn legacy(&self) -> Option<&dyn KeyStore> {
        self.inner.legacy()
    }
    fn has_vault_items(&self) -> bool {
        true
    }
    fn vault_item(&self, id: &ferrum_vault::keystore::ItemId) -> Option<Arc<dyn KeyStore>> {
        let it = self.ring.item(SERVICE, &ferrum_vault::keystore::item_account(id));
        if it.raw().is_none() && self.taken.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            self.taken.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            it.store(b"another-vaults-item").unwrap();
        }
        Some(it)
    }
}

#[test]
fn a_new_vault_never_writes_over_an_item_that_is_there() {
    let ring = MemoryKeyRing::new();
    let d = tempfile::tempdir().unwrap();
    let ks = Taken { ring: ring.clone(), inner: ring.store(ACCOUNT), taken: 1.into() };
    let v = store_vault(d.path(), &ks, SECRET);
    let mine = v.key_item().unwrap();
    drop(v);
    let others: Vec<_> = own_accounts(&ring).into_iter().filter(|a| *a != mine).collect();
    assert_eq!(others.len(), 1);
    assert!(ring.item(SERVICE, &others[0]).raw().as_deref() == Some(&b"another-vaults-item"[..]), "left as it was");
    assert!(open(d.path(), &ks).is_ok_and(|v| holds(&v, SECRET)));

    let ring = MemoryKeyRing::new();
    let d = tempfile::tempdir().unwrap();
    let ks = Taken { ring: ring.clone(), inner: ring.store(ACCOUNT), taken: 100.into() };
    assert!(matches!(VaultFile::create(d.path(), NewKey::KeyStore(&ks)), Err(VaultFileError::Refused(_))));
    assert!(files(d.path()).iter().all(|f| f != VAULT_FILE), "no vault written");
    for a in own_accounts(&ring) {
        assert!(ring.item(SERVICE, &a).raw().as_deref() == Some(&b"another-vaults-item"[..]), "never written over");
    }
    assert!(ring.item(SERVICE, ACCOUNT).raw().is_none());
}

/// Two vaults on one store: Windows Hello on from the store and off back to it touch only the
/// switching vault's own item, which "off" reuses.
#[test]
fn windows_hello_to_and_from_the_store_with_two_vaults() {
    use ferrum_vault::recovery::RecoveryKey;
    use ferrum_vault::user_key::FakeUserKey;
    let ring = MemoryKeyRing::new();
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let ks = ring.store(ACCOUNT);
    let clock = FakeClock::new();
    let mut va = store_vault(a.path(), &ks, SECRET);
    let vb = store_vault(b.path(), &ks, OTHER);
    let (mine, theirs) = (va.key_item().unwrap(), vb.key_item().unwrap());
    drop(vb);
    let their_key = ring.item(SERVICE, &theirs).raw();
    let (uk, rk) = (FakeUserKey::new(), RecoveryKey::generate().unwrap());
    assert_eq!(va.require_user_key(&uk, &rk, None, &ks, &clock).unwrap(), Switched::Done(Leftover::Removed));
    assert!(ring.item(SERVICE, &mine).raw().is_none(), "the switching vault's item is deleted");
    assert!(ring.item(SERVICE, &theirs).raw() == their_key, "the other vault's item is untouched");
    assert!(open(b.path(), &ks).is_ok_and(|v| holds(&v, OTHER)));
    assert_eq!(va.stop_requiring_user_key(&Presence::UserKey(&uk), Leave::KeyStore { ks: &ks, both_names: false }, &uk, &clock).unwrap(), Switched::Done(Leftover::None));
    assert_eq!(va.key_item().as_deref(), Some(mine.as_str()), "back in its own item");
    drop(va);
    assert!(ring.item(SERVICE, &theirs).raw() == their_key);
    assert!(open(a.path(), &ks).is_ok_and(|v| holds(&v, SECRET)));
    assert!(open(b.path(), &ks).is_ok_and(|v| holds(&v, OTHER)));
    assert_eq!(own_accounts(&ring).len(), 2);
    assert!(ring.item(SERVICE, ACCOUNT).raw().is_none());
}

/// Windows Hello off to the store, stopped after the store write: the vault opens with Windows
/// Hello, and that Unlock's settle deletes the new key from the vault's own item only.
#[test]
fn a_stop_after_the_store_write_of_hello_off_is_settled_in_the_own_item() {
    use ferrum_vault::recovery::RecoveryKey;
    use ferrum_vault::user_key::FakeUserKey;
    let ring = MemoryKeyRing::new();
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let ks = ring.store(ACCOUNT);
    let clock = FakeClock::new();
    let mut va = store_vault(a.path(), &ks, SECRET);
    let theirs = store_vault(b.path(), &ks, OTHER).key_item().unwrap();
    let their_key = ring.item(SERVICE, &theirs).raw();
    let mine = va.key_item().unwrap();
    let (uk, rk) = (FakeUserKey::new(), RecoveryKey::generate().unwrap());
    va.require_user_key(&uk, &rk, None, &ks, &clock).unwrap();
    test_hooks::stop_at(Some(test_hooks::Stop::OffStored));
    let r = va.stop_requiring_user_key(&Presence::UserKey(&uk), Leave::KeyStore { ks: &ks, both_names: false }, &uk, &clock);
    test_hooks::stop_at(None);
    assert!(matches!(&r, Err(VaultFileError::Refused(s)) if s == "stopped by the test"), "{r:?}");
    drop(va);
    assert!(ring.item(SERVICE, &mine).raw().is_some(), "the new key reached the vault's own item");
    let mut v = VaultFile::open(a.path(), Unlock::UserKey(&uk)).expect("Windows Hello opens it");
    assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::Removed);
    assert!(ring.item(SERVICE, &mine).raw().is_none(), "removed by the settle");
    assert!(ring.item(SERVICE, &theirs).raw() == their_key, "the other vault's item is untouched");
    assert!(open(b.path(), &ks).is_ok_and(|v| holds(&v, OTHER)));
}

/// Two vaults on one store: the passphrase on and off, and a delete that fails until Try Again
/// (a settle), touch only the switching vault's own item.
#[test]
fn the_passphrase_to_and_from_the_store_with_two_vaults() {
    let ring = MemoryKeyRing::new();
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let ks = ring.store(ACCOUNT);
    let clock = FakeClock::new();
    let pass = sv("zq7canary horse battery staple");
    let mut va = store_vault(a.path(), &ks, SECRET);
    let theirs = store_vault(b.path(), &ks, OTHER).key_item().unwrap();
    let their_key = ring.item(SERVICE, &theirs).raw();
    let mine = va.key_item().unwrap();
    ring.item(SERVICE, &mine).fail_delete(true);
    assert!(matches!(va.require_passphrase(&pass, fast(), &ks, &clock).unwrap(), Switched::Done(Leftover::Kept(_))));
    ring.item(SERVICE, &mine).fail_delete(false);
    assert!(ring.item(SERVICE, &mine).raw().is_some(), "the delete failed");
    drop(va);
    // the next Unlock (or Try Again) finds the old key in the vault's own item
    let mut va = VaultFile::open(a.path(), Unlock::Passphrase(&pass)).unwrap();
    assert_eq!(va.settle_leftover(&ks).unwrap(), Leftover::Removed);
    assert!(ring.item(SERVICE, &mine).raw().is_none());
    assert!(ring.item(SERVICE, &theirs).raw() == their_key);
    // off: back to the vault's own item
    assert_eq!(va.stop_requiring_passphrase(&pass, &ks, false, &clock).unwrap(), Switched::Done(Leftover::None));
    assert_eq!(va.key_item().as_deref(), Some(mine.as_str()));
    drop(va);
    assert!(ring.item(SERVICE, &theirs).raw() == their_key);
    assert!(open(a.path(), &ks).is_ok_and(|v| holds(&v, SECRET)));
    assert!(open(b.path(), &ks).is_ok_and(|v| holds(&v, OTHER)));
    assert!(ring.item(SERVICE, ACCOUNT).raw().is_none());
}

/// A passphrase vault that never had an own item: "off" draws one, records it before anything
/// is stored there, and never uses the shared item.
#[test]
fn off_from_a_passphrase_vault_of_its_own_uses_a_new_item() {
    let ring = MemoryKeyRing::new();
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let ks = ring.store(ACCOUNT);
    let clock = FakeClock::new();
    let pass = sv("zq7canary horse battery staple");
    let theirs = store_vault(b.path(), &ks, OTHER).key_item().unwrap();
    let their_key = ring.item(SERVICE, &theirs).raw();
    let mut va = VaultFile::create(a.path(), NewKey::Passphrase(&pass, fast())).unwrap();
    put(&mut va, SECRET);
    // a stop after the store write: the passphrase's settle finds the new key's item
    test_hooks::stop_at(Some(test_hooks::Stop::OffStored));
    assert!(va.stop_requiring_passphrase(&pass, &ks, false, &clock).is_err());
    test_hooks::stop_at(None);
    drop(va);
    let fresh: Vec<_> = own_accounts(&ring).into_iter().filter(|a| *a != theirs).collect();
    assert_eq!(fresh.len(), 1, "one new item");
    let mut va = VaultFile::open(a.path(), Unlock::Passphrase(&pass)).unwrap();
    assert_eq!(va.settle_leftover(&ks).unwrap(), Leftover::Removed);
    assert!(ring.item(SERVICE, &fresh[0]).raw().is_none());
    assert_eq!(va.stop_requiring_passphrase(&pass, &ks, false, &clock).unwrap(), Switched::Done(Leftover::None));
    assert_eq!(va.key_item().as_deref(), Some(fresh[0].as_str()), "the recorded item is reused");
    drop(va);
    assert!(ring.item(SERVICE, &theirs).raw() == their_key);
    assert!(ring.item(SERVICE, ACCOUNT).raw().is_none());
    assert!(open(a.path(), &ks).is_ok_and(|v| holds(&v, SECRET)));
}

/// Start Over in one folder, then a new vault: the vault moved aside keeps its item (its only
/// key), and the other folder's vault keeps opening.
#[test]
fn start_over_never_replaces_the_key_of_the_vault_moved_aside() {
    let ring = MemoryKeyRing::new();
    let d = tempfile::tempdir().unwrap();
    let ks = ring.store(ACCOUNT);
    let old = store_vault(d.path(), &ks, SECRET).key_item().unwrap();
    let old_key = ring.item(SERVICE, &old).raw();
    let aside = VaultFile::start_new(d.path(), "2026-12-12").unwrap();
    drop(store_vault(d.path(), &ks, OTHER));
    assert!(ring.item(SERVICE, &old).raw() == old_key, "the moved-aside vault's key is kept");
    // put back by hand, it opens with that key
    let back = tempfile::tempdir().unwrap();
    std::fs::copy(&aside, back.path().join(VAULT_FILE)).unwrap();
    assert!(open(back.path(), &ks).is_ok_and(|v| holds(&v, SECRET)));
}

/// Another window's handle on a vault of before, written after the move elsewhere: it writes
/// the moved header (never the one without an id), so the vault keeps opening.
#[test]
fn a_handle_open_across_the_move_writes_the_moved_header() {
    let ring = MemoryKeyRing::new();
    let d = tempfile::tempdir().unwrap();
    vault_of_before(&ring, d.path(), SECRET);
    // a window that opened it through a store without own items (no move)
    let mut early = open(d.path(), &*ring.item(SERVICE, ACCOUNT)).unwrap();
    // another window moves it
    drop(open(d.path(), &ring.store(ACCOUNT)).unwrap());
    assert!(ring.item(SERVICE, ACCOUNT).raw().is_none());
    put(&mut early, OTHER);
    drop(early);
    moved_and_opens(&ring, d.path(), OTHER);
}

/// A key rotation of a vault with its own item stays in that item.
#[test]
fn a_rotation_stays_in_the_vaults_own_item() {
    let ring = MemoryKeyRing::new();
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let ks = ring.store(ACCOUNT);
    let mut va = store_vault(a.path(), &ks, SECRET);
    let theirs = store_vault(b.path(), &ks, OTHER).key_item().unwrap();
    let their_key = ring.item(SERVICE, &theirs).raw();
    let mine = va.key_item().unwrap();
    let before = ring.item(SERVICE, &mine).raw();
    va.rekey(NewKey::KeyStore(&ks)).unwrap();
    assert_eq!(va.key_item().as_deref(), Some(mine.as_str()));
    assert!(ring.item(SERVICE, &mine).raw() != before, "a new key");
    drop(va);
    assert!(ring.item(SERVICE, &theirs).raw() == their_key);
    assert!(open(a.path(), &ks).is_ok_and(|v| holds(&v, SECRET)));
    assert_eq!(own_accounts(&ring).len(), 2);
}

/// A store through which another window moves the vault (and deletes the shared item) right
/// after this open read the file and before it reads the shared item.
struct MovedMeanwhile {
    inner: ferrum_vault::keystore::MigratingKeyStore,
    ring: MemoryKeyRing,
    dir: std::path::PathBuf,
    moved: std::sync::atomic::AtomicBool,
}

impl KeyStore for MovedMeanwhile {
    fn load(&self) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, ferrum_vault::keystore::KeyStoreError> {
        if !self.moved.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let other = open(&self.dir, &self.ring.store(ACCOUNT)).expect("the other window opens and moves it");
            assert!(other.key_item().is_some());
        }
        self.inner.load()
    }
    fn store(&self, value: &[u8]) -> Result<(), ferrum_vault::keystore::KeyStoreError> {
        self.inner.store(value)
    }
    fn delete(&self) -> Result<bool, ferrum_vault::keystore::KeyStoreError> {
        self.inner.delete()
    }
    fn legacy(&self) -> Option<&dyn KeyStore> {
        self.inner.legacy()
    }
    fn has_vault_items(&self) -> bool {
        self.inner.has_vault_items()
    }
    fn vault_item(&self, id: &ferrum_vault::keystore::ItemId) -> Option<Arc<dyn KeyStore>> {
        self.inner.vault_item(id)
    }
}

/// Two windows open a vault of before at once: the one that read the file before the other
/// moved it (and deleted the shared item) still opens it, from the vault's own item.
#[test]
fn an_open_that_meets_a_move_by_another_window_still_opens() {
    let ring = MemoryKeyRing::new();
    let d = tempfile::tempdir().unwrap();
    vault_of_before(&ring, d.path(), SECRET);
    let ks = MovedMeanwhile { inner: ring.store(ACCOUNT), ring: ring.clone(), dir: d.path().to_path_buf(), moved: false.into() };
    let v = open(d.path(), &ks).expect("opens although the shared item went meanwhile");
    assert!(holds(&v, SECRET));
    assert!(v.key_item().is_some(), "the handle has the moved header");
    drop(v);
    moved_and_opens(&ring, d.path(), SECRET);
}

/// An interrupted move whose item cannot be read at the next open: the move waits (the
/// item may hold the key) and never draws a second item, so no copy of the key is left behind.
#[test]
fn an_interrupted_move_whose_item_cannot_be_read_leaves_no_second_item() {
    let ring = MemoryKeyRing::new();
    let d = tempfile::tempdir().unwrap();
    vault_of_before(&ring, d.path(), SECRET);
    test_hooks::stop_at(Some(test_hooks::Stop::MoveOnStored));
    drop(open(d.path(), &ring.store(ACCOUNT)).unwrap());
    test_hooks::stop_at(None);
    let first = own_accounts(&ring);
    assert_eq!(first.len(), 1, "the interrupted move's item holds the key");
    ring.item(SERVICE, &first[0]).fail_load(true);
    let v = open(d.path(), &ring.store(ACCOUNT)).expect("opens from the shared item");
    assert!(holds(&v, SECRET));
    drop(v);
    ring.item(SERVICE, &first[0]).fail_load(false);
    assert_eq!(own_accounts(&ring), first, "no second item drawn while the first could not be read");
    moved_and_opens(&ring, d.path(), SECRET);
    assert_eq!(own_accounts(&ring), first, "the interrupted move's item is the one used");
}

/// The passphrase turned on while an interrupted move's item still holds the key: that item
/// is recorded and its key deleted with the others, so no item keeps the old key.
#[test]
fn on_after_an_interrupted_move_deletes_the_key_from_the_moves_item() {
    let ring = MemoryKeyRing::new();
    let d = tempfile::tempdir().unwrap();
    let clock = FakeClock::new();
    let pass = sv("zq7canary horse battery staple");
    vault_of_before(&ring, d.path(), SECRET);
    test_hooks::stop_at(Some(test_hooks::Stop::MoveOnStored));
    drop(open(d.path(), &ring.store(ACCOUNT)).unwrap());
    test_hooks::stop_at(None);
    let first = own_accounts(&ring);
    assert_eq!(first.len(), 1);
    // the next open cannot finish the move (its item does not answer): the vault stays as it was
    ring.item(SERVICE, &first[0]).fail_load(true);
    let mut v = open(d.path(), &ring.store(ACCOUNT)).unwrap();
    ring.item(SERVICE, &first[0]).fail_load(false);
    assert!(v.key_item().is_none(), "not moved");
    let r = v.require_passphrase(&pass, fast(), &ring.store(ACCOUNT), &clock).unwrap();
    assert_eq!(r, Switched::Done(Leftover::Removed));
    drop(v);
    assert!(accounts(&ring).is_empty(), "no item keeps the old key: {:?}", accounts(&ring));
    assert!(VaultFile::open(d.path(), Unlock::Passphrase(&pass)).is_ok_and(|v| holds(&v, SECRET)));
}
