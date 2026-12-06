//! (`store_leftover`, a set of at most two fingerprints) and its settling, the members of
//! the plaintext this build does not know, stale temporary files, and the re-check before a
//! legacy key is moved. In-memory key stores and temporary directories only: no test here
//! reads, writes or deletes the real OS store or the real config directory. Items are
//! compared with `assert!(a == b, ..)`: a failure never prints a key.

use std::path::Path;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use ferrum_vault::keystore::{KeyStore, KeyStoreError, MemoryKeyStore, MigratingKeyStore};
use ferrum_vault::seal::Sealed;
use ferrum_vault::secret::{SecretId, SecretValue}; // SecretSource no longer used (the race test returns the error)
use ferrum_vault::vault_file::*;
use zeroize::Zeroizing;

const PASS: &str = "zq7canary horse battery staple";
const PASS2: &str = "zq7canary second passphrase 26";
const SECRET: &str = "sk-zq7canary-1-0123456789";
/// Store items as the store holds them (base64 of 32 bytes: 44 characters).
const ITEM_A: &[u8] = b"QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE=";
const ITEM_B: &[u8] = b"QkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkI=";
const ITEM_C: &[u8] = b"Q0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0M=";
const FOREIGN: &[u8] = b"Rk9SRUlHTkZPUkVJR05GT1JFSUdORk9SRUlHTkZPUkU=";

fn sv(s: &str) -> SecretValue {
    SecretValue::from_str_copy(s)
}

fn id() -> SecretId {
    SecretId::parse("mcp:github").unwrap()
}

fn fast() -> KdfParams {
    KdfParams { m_kib: 64, t: 1, p: 1 }
}

fn files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

/// A passphrase vault with one secret (the form a marked vault has after "on").
fn passphrase_vault(dir: &Path) -> VaultFile {
    let mut v = VaultFile::create(dir, NewKey::Passphrase(&sv(PASS), fast())).unwrap();
    v.apply(vec![Change::Set { id: id(), value: sv(SECRET), keep_previous: false, changed: "2026-12-06".into() }]).unwrap();
    v
}

fn holds(ks: &MemoryKeyStore, item: &[u8]) -> bool {
    ks.raw().as_deref() == Some(item)
}

fn vault_bytes(dir: &Path) -> Vec<u8> {
    std::fs::read(dir.join(VAULT_FILE)).unwrap()
}

fn hex_sha256(b: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, b).as_ref().iter().map(|x| format!("{x:02x}")).collect()
}

// ---------------------------------------------------------------------------------------
// The mark

#[test]
fn settle_without_a_mark_reads_no_store() {
    let d = tempfile::tempdir().unwrap();
    let mut v = passphrase_vault(d.path());
    let ks = MemoryKeyStore::new();
    ks.store(ITEM_A).unwrap();
    let before = vault_bytes(d.path());
    assert!(!v.has_leftover());
    assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::None);
    assert_eq!(ks.loads(), 0, "no store read");
    assert!(holds(&ks, ITEM_A));
    assert!(vault_bytes(d.path()) == before, "nothing written");
}

#[test]
fn settle_deletes_marked_items_under_both_names() {
    let d = tempfile::tempdir().unwrap();
    let mut v = passphrase_vault(d.path());
    let (cur, old) = (Arc::new(MemoryKeyStore::new()), Arc::new(MemoryKeyStore::new()));
    cur.store(ITEM_A).unwrap();
    old.store(ITEM_A).unwrap();
    test_hooks::set_mark(&mut v, &[ITEM_A]).unwrap();
    assert!(v.has_leftover());
    let ks = MigratingKeyStore::new(cur.clone(), old.clone());
    assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::Removed);
    assert!(cur.raw().is_none() && old.raw().is_none(), "both deleted");
    assert!(!v.has_leftover());
    // The cleared mark is on disk: a new handle sees none.
    drop(v);
    let v = VaultFile::open(d.path(), Unlock::Passphrase(&sv(PASS))).unwrap();
    assert!(!v.has_leftover());
    assert_eq!(v.get(&id()).unwrap().expose(), SECRET);
}

#[test]
fn settle_leaves_a_foreign_item_and_says_foreign() {
    let d = tempfile::tempdir().unwrap();
    let mut v = passphrase_vault(d.path());
    let ks = MemoryKeyStore::new();
    test_hooks::set_mark(&mut v, &[ITEM_A]).unwrap();
    ks.store(FOREIGN).unwrap();
    assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::Foreign);
    assert!(holds(&ks, FOREIGN), "kept byte for byte");
    assert!(!v.has_leftover(), "the mark is cleared");
}

#[test]
fn settle_with_two_fingerprints_clears_only_the_one_that_is_gone() {
    let d = tempfile::tempdir().unwrap();
    let mut v = passphrase_vault(d.path());
    let ks = MemoryKeyStore::new();
    test_hooks::set_mark(&mut v, &[ITEM_A, ITEM_B]).unwrap();
    assert_eq!(test_hooks::mark_len(&v), 2);
    ks.store(ITEM_A).unwrap();
    ks.fail_delete(true);
    assert!(matches!(v.settle_leftover(&ks).unwrap(), Leftover::Kept(_)));
    assert!(holds(&ks, ITEM_A));
    // A's item is still there: its fingerprint stays. No item matches B's: cleared.
    assert!(v.has_leftover());
    assert_eq!(test_hooks::mark_len(&v), 1);
    assert!(test_hooks::is_marked(&v, ITEM_A) && !test_hooks::is_marked(&v, ITEM_B));
    ks.fail_delete(false);
    assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::Removed);
    assert!(ks.raw().is_none());
    assert!(!v.has_leftover());
}

#[test]
fn a_failed_delete_keeps_the_mark() {
    let d = tempfile::tempdir().unwrap();
    let mut v = passphrase_vault(d.path());
    let ks = MemoryKeyStore::new();
    test_hooks::set_mark(&mut v, &[ITEM_A]).unwrap();
    ks.store(ITEM_A).unwrap();
    ks.fail_delete(true);
    let Leftover::Kept(why) = v.settle_leftover(&ks).unwrap() else { panic!("not kept") };
    assert!(!why.contains(std::str::from_utf8(ITEM_A).unwrap()) && !why.contains(&hex_sha256(ITEM_A)), "no value, no fingerprint");
    assert!(v.has_leftover());
    assert!(holds(&ks, ITEM_A));
    drop(v);
    // A later settle (the next Unlock) finishes it.
    let mut v = VaultFile::open(d.path(), Unlock::Passphrase(&sv(PASS))).unwrap();
    assert!(v.has_leftover(), "the mark is on disk");
    ks.fail_delete(false);
    assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::Removed);
    assert!(ks.raw().is_none());
    assert!(!v.has_leftover());
}

/// A store whose delete answers Ok and keeps the item.
#[derive(Default)]
struct DeleteLies(MemoryKeyStore);

impl KeyStore for DeleteLies {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        self.0.load()
    }
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError> {
        self.0.store(value)
    }
    fn delete(&self) -> Result<bool, KeyStoreError> {
        Ok(true)
    }
}

#[test]
fn a_delete_that_reads_back_present_is_kept() {
    let d = tempfile::tempdir().unwrap();
    let mut v = passphrase_vault(d.path());
    let ks = DeleteLies::default();
    ks.store(ITEM_A).unwrap();
    test_hooks::set_mark(&mut v, &[ITEM_A]).unwrap();
    assert!(matches!(v.settle_leftover(&ks).unwrap(), Leftover::Kept(_)));
    assert!(v.has_leftover());
    assert!(holds(&ks.0, ITEM_A));
}

#[test]
fn a_store_that_cannot_be_read_keeps_the_mark() {
    let d = tempfile::tempdir().unwrap();
    let mut v = passphrase_vault(d.path());
    let ks = MemoryKeyStore::new();
    test_hooks::set_mark(&mut v, &[ITEM_A, ITEM_B]).unwrap();
    let before = vault_bytes(d.path());
    ks.fail_load(true);
    assert!(matches!(v.settle_leftover(&ks).unwrap(), Leftover::Kept(_)));
    assert_eq!(test_hooks::mark_len(&v), 2, "nothing cleared");
    assert!(vault_bytes(d.path()) == before, "nothing written");
    // The same with the legacy item unreadable and the current one fine.
    let (cur, old) = (Arc::new(MemoryKeyStore::new()), Arc::new(MemoryKeyStore::new()));
    old.fail_load(true);
    let both = MigratingKeyStore::new(cur.clone(), old.clone());
    assert!(matches!(v.settle_leftover(&both).unwrap(), Leftover::Kept(_)));
    assert_eq!(test_hooks::mark_len(&v), 2, "nothing cleared");
    old.fail_load(false);
    assert_eq!(v.settle_leftover(&both).unwrap(), Leftover::Removed);
    assert!(!v.has_leftover());
}

#[test]
fn a_third_fingerprint_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let mut v = passphrase_vault(d.path());
    test_hooks::set_mark(&mut v, &[ITEM_A, ITEM_B]).unwrap();
    let before = vault_bytes(d.path());
    assert!(matches!(test_hooks::set_mark(&mut v, &[ITEM_C]), Err(VaultFileError::Refused(_))));
    assert!(vault_bytes(d.path()) == before, "nothing written");
    assert_eq!(test_hooks::mark_len(&v), 2);
    assert!(test_hooks::is_marked(&v, ITEM_A) && test_hooks::is_marked(&v, ITEM_B), "none dropped");
    assert!(!test_hooks::is_marked(&v, ITEM_C));
    // Adding one already there is no change.
    test_hooks::set_mark(&mut v, &[ITEM_B]).unwrap();
    assert_eq!(test_hooks::mark_len(&v), 2);
}

#[test]
fn the_mark_is_only_inside_the_ciphertext() {
    let d = tempfile::tempdir().unwrap();
    let mut v = passphrase_vault(d.path());
    test_hooks::set_mark(&mut v, &[ITEM_A]).unwrap();
    let fp = hex_sha256(ITEM_A);
    // The mark is that fingerprint (and nothing else).
    let plain = test_hooks::plaintext_on_disk(&v);
    assert_eq!(plain["store_leftover"], serde_json::json!([fp]));
    let raw = vault_bytes(d.path());
    let up = fp.to_uppercase();
    let digest = ring::digest::digest(&ring::digest::SHA256, ITEM_A);
    for needle in [fp.as_bytes(), up.as_bytes(), &fp.as_bytes()[..16], digest.as_ref(), b"store_leftover"] {
        assert!(!raw.windows(needle.len()).any(|w| w == needle), "not in vault.bin's bytes");
    }
    let dbg = format!("{v:?}");
    assert!(!dbg.contains(&fp) && !dbg.contains(&up) && !dbg.contains(&fp[..16]), "not in Debug");
    assert!(!dbg.contains("zq7canary"));
    for f in files(d.path()) {
        assert!(f == VAULT_FILE || f == LOCK_FILE, "no other file: {f}");
    }
}

/// In a key-store vault, the item that opens it is never deleted, whatever the mark says.
#[test]
fn settle_never_deletes_the_key_that_opens_the_vault() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
    let own = ks.raw().unwrap();
    test_hooks::set_mark(&mut v, &[&own]).unwrap();
    assert!(matches!(v.settle_leftover(&ks).unwrap(), Leftover::Kept(_)));
    assert!(holds(&ks, &own), "kept");
    assert!(v.has_leftover());
    drop(v);
    VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
}

// ---------------------------------------------------------------------------------------
// The members this build does not know

#[test]
fn unknown_plaintext_members_survive_every_write() {
    let d = tempfile::tempdir().unwrap();
    let mut v = passphrase_vault(d.path());
    let future = serde_json::json!({"a": 1});
    test_hooks::write_member(&mut v, "future_member", future.clone()).unwrap();
    let check = |v: &VaultFile, after: &str| {
        let plain = test_hooks::plaintext_on_disk(v);
        assert_eq!(plain["future_member"], future, "after {after}");
        assert_eq!(serde_json::to_string(&plain["future_member"]).unwrap(), "{\"a\":1}", "after {after}");
    };
    check(&v, "the test's seal");
    // A new handle (a later run) reads it and writes it back.
    drop(v);
    let mut v = VaultFile::open(d.path(), Unlock::Passphrase(&sv(PASS))).unwrap();
    v.apply(vec![Change::Set { id: id(), value: sv("sk-zq7canary-2-0123456789"), keep_previous: true, changed: "2026-12-06".into() }]).unwrap();
    check(&v, "apply");
    v.set_sealed(Sealed::default()).unwrap();
    check(&v, "set_sealed");
    v.rekey(NewKey::Passphrase(&sv(PASS2), fast())).unwrap();
    check(&v, "rekey to a passphrase");
    let ks = MemoryKeyStore::new();
    v.rekey(NewKey::KeyStore(&ks)).unwrap();
    check(&v, "rekey to the store");
    drop(v);
    let v = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
    check(&v, "reopen");
    assert_eq!(v.get(&id()).unwrap().expose(), "sk-zq7canary-2-0123456789");
    assert_eq!(v.previous(&id()).unwrap().expose(), SECRET);
}

#[test]
fn a_plaintext_without_the_new_members_opens_and_writes_none() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
    v.apply(vec![Change::Set { id: id(), value: sv(SECRET), keep_previous: false, changed: "2026-12-06".into() }]).unwrap();
    drop(v);
    let mut v = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
    assert!(!v.has_leftover());
    v.apply(vec![Change::ForgetPrevious(id())]).unwrap();
    let plain = test_hooks::plaintext_on_disk(&v);
    let mut keys: Vec<&str> = plain.as_object().unwrap().keys().map(|k| k.as_str()).collect();
    keys.sort();
    assert_eq!(keys, vec!["created", "generation", "id", "sealed", "secrets"], "no store_leftover, no map member");
}

// ---------------------------------------------------------------------------------------
// Stale temporary files

#[cfg(unix)]
#[test]
fn stale_temporaries_are_removed_and_nothing_else() {
    let d = tempfile::tempdir().unwrap();
    let v = passphrase_vault(d.path());
    drop(v);
    let vault = vault_bytes(d.path());
    for f in [".vault.bin.tmp-1-ab", ".vault.bin.rekey.tmp-2-cd", "~RF12ab.TMP"] {
        std::fs::write(d.path().join(f), b"FRVT\x01\x02an older copy").unwrap(); // A stale copy is a vault file (it starts with the magic)
    }
    let keep = ["vault.bin.damaged-2026-01-01", "vault.bin.rekey", "vault.bin.passphrase-kept", "connections.json", ".vault.bin.tmp-", "vault.bin.tmp-3-ef", ".vault.bin.tmp-4-zz", "~RF.TMP", "x~RF12ab.TMP"];
    for f in keep {
        std::fs::write(d.path().join(f), b"keep").unwrap();
    }
    std::fs::create_dir(d.path().join(".vault.bin.tmp-5-ab")).unwrap();
    std::fs::write(d.path().join(".vault.bin.tmp-5-ab").join("inside"), b"keep").unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("target"), b"keep").unwrap();
    std::os::unix::fs::symlink(outside.path().join("target"), d.path().join(".vault.bin.tmp-6-ab")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("target"), d.path().join("~RF34cd.TMP")).unwrap();
    let mut expect = files(d.path());
    expect.retain(|f| ![".vault.bin.tmp-1-ab", ".vault.bin.rekey.tmp-2-cd", "~RF12ab.TMP"].contains(&f.as_str()));
    assert_eq!(test_hooks::remove_stale_temporaries(d.path()), 3);
    assert_eq!(files(d.path()), expect);
    assert!(vault_bytes(d.path()) == vault);
    assert_eq!(std::fs::read(outside.path().join("target")).unwrap(), b"keep", "a link is not followed");
    assert!(std::fs::symlink_metadata(d.path().join(".vault.bin.tmp-6-ab")).unwrap().file_type().is_symlink());
    assert!(d.path().join(".vault.bin.tmp-5-ab").join("inside").exists(), "not recursive");
    VaultFile::open(d.path(), Unlock::Passphrase(&sv(PASS))).unwrap();
}

/// A file with a temporary's name that is not a vault file (a `~RF*.TMP` that
/// is the only copy of `connections.json` after a half-failed `ReplaceFileW`) is kept.
#[test]
fn stale_temporaries_that_are_not_vault_files_are_kept() {
    let d = tempfile::tempdir().unwrap();
    drop(passphrase_vault(d.path()));
    let vault = vault_bytes(d.path());
    for (f, bytes) in [("~RF34ab.TMP", &b"{\"json\": 1}"[..]), (".vault.bin.tmp-7-ab", b"{\"templates\": []}"), ("~RF77ee.TMP", b"FRV"), (".vault.bin.tmp-8-ee", b"")] {
        std::fs::write(d.path().join(f), bytes).unwrap();
    }
    std::fs::write(d.path().join("~RF56cd.TMP"), &vault).unwrap();
    std::fs::write(d.path().join(".vault.bin.rekey.tmp-9-cd"), &vault).unwrap();
    assert_eq!(test_hooks::remove_stale_temporaries(d.path()), 2, "only the two vault copies");
    assert_eq!(files(d.path()), vec![".vault.bin.tmp-7-ab", ".vault.bin.tmp-8-ee", "vault.bin", "vault.lock", "~RF34ab.TMP", "~RF77ee.TMP"]);
    assert_eq!(std::fs::read(d.path().join("~RF34ab.TMP")).unwrap(), b"{\"json\": 1}", "kept byte for byte");
}

/// A handle whose file changed form in another window settles nothing: no
/// store read, nothing deleted, nothing written.
#[test]
fn settling_a_stale_handle_after_the_form_changed_deletes_nothing() {
    let d = tempfile::tempdir().unwrap();
    let mut v = passphrase_vault(d.path());
    test_hooks::set_mark(&mut v, &[ITEM_A]).unwrap();
    let ks = MemoryKeyStore::new();
    ks.store(ITEM_A).unwrap();
    let mut other = VaultFile::open(d.path(), Unlock::Passphrase(&sv(PASS))).unwrap();
    let elsewhere = MemoryKeyStore::new();
    other.rekey(NewKey::KeyStore(&elsewhere)).unwrap();
    let before = vault_bytes(d.path());
    assert!(matches!(v.settle_leftover(&ks), Err(VaultFileError::WrongKey)));
    assert_eq!(ks.loads(), 0, "no store read");
    assert!(holds(&ks, ITEM_A), "nothing deleted");
    assert!(vault_bytes(d.path()) == before, "nothing written");
}

/// A test-written member may not take a known member's name (the file would
/// hold the name twice and open by no means).
#[test]
fn an_unknown_member_may_not_take_a_known_name() {
    let d = tempfile::tempdir().unwrap();
    let mut v = passphrase_vault(d.path());
    let before = vault_bytes(d.path());
    for name in ["generation", "id", "created", "store_leftover", "sealed", "secrets"] {
        assert!(matches!(test_hooks::write_member(&mut v, name, serde_json::json!(1)), Err(VaultFileError::Refused(_))), "{name}");
    }
    assert!(vault_bytes(d.path()) == before, "nothing written");
    drop(v);
    VaultFile::open(d.path(), Unlock::Passphrase(&sv(PASS))).unwrap();
}

// ---------------------------------------------------------------------------------------
// The legacy-move re-check

/// A legacy store whose first read reads, then waits until the test lets it go: process B
/// has the legacy item's value in hand while process A converts the vault.
struct ReadThenWait {
    inner: Arc<MemoryKeyStore>,
    reached: Mutex<Option<mpsc::Sender<()>>>,
    go: Mutex<Option<mpsc::Receiver<()>>>,
}

impl KeyStore for ReadThenWait {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        let v = self.inner.load();
        if let Some(tx) = self.reached.lock().unwrap().take() {
            tx.send(()).unwrap();
            self.go.lock().unwrap().take().expect("go").recv().unwrap();
        }
        v
    }
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError> {
        self.inner.store(value)
    }
    fn delete(&self) -> Result<bool, KeyStoreError> {
        self.inner.delete()
    }
}

#[test]
fn a_legacy_key_open_that_lost_the_race_copies_nothing() {
    let d = tempfile::tempdir().unwrap();
    let (cur, old) = (Arc::new(MemoryKeyStore::new()), Arc::new(MemoryKeyStore::new()));
    // A key-store vault whose key is only under the legacy name.
    let mut v = VaultFile::create(d.path(), NewKey::KeyStore(&*old)).unwrap();
    v.apply(vec![Change::Set { id: id(), value: sv(SECRET), keep_previous: false, changed: "2026-12-06".into() }]).unwrap();
    drop(v);
    let (reached_tx, reached_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel();
    let gate = Arc::new(ReadThenWait { inner: old.clone(), reached: Mutex::new(Some(reached_tx)), go: Mutex::new(Some(go_rx)) });
    let b = {
        let (cur, dir) = (cur.clone(), d.path().to_path_buf());
        std::thread::spawn(move || {
            let ks = MigratingKeyStore::new(cur, gate);
            matches!(VaultFile::open(&dir, Unlock::KeyStore(&ks)), Err(VaultFileError::WrongKey)) // The exact error
        })
    };
    reached_rx.recv().unwrap(); // B read the current item (absent) and the legacy item (the key)
    // A: the vault becomes a passphrase vault and the old item is deleted.
    let mut a = VaultFile::open(d.path(), Unlock::KeyStore(&*old)).unwrap();
    a.rekey(NewKey::Passphrase(&sv(PASS), fast())).unwrap();
    old.delete().unwrap();
    drop(a);
    go_tx.send(()).unwrap();
    assert!(b.join().unwrap(), "B's open is WrongKey"); // The exact error
    assert!(cur.raw().is_none(), "the current item stays absent");
    assert!(old.raw().is_none());
    assert_eq!(VaultFile::probe(d.path()).unwrap(), Some(KeyKind::Passphrase));
    let v = VaultFile::open(d.path(), Unlock::Passphrase(&sv(PASS))).unwrap();
    assert_eq!(v.get(&id()).unwrap().expose(), SECRET);
}

/// Without a race the legacy key still moves (the re-check passes).
#[test]
fn a_legacy_key_open_without_a_race_still_moves_the_key() {
    let d = tempfile::tempdir().unwrap();
    let (cur, old) = (Arc::new(MemoryKeyStore::new()), Arc::new(MemoryKeyStore::new()));
    VaultFile::create(d.path(), NewKey::KeyStore(&*old)).unwrap();
    let key = old.raw().unwrap();
    let ks = MigratingKeyStore::new(cur.clone(), old.clone());
    let v = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
    assert_eq!(v.legacy_key(), Some(LegacyKey::Moved));
    assert!(holds(&cur, &key) && old.raw().is_none());
}

/// A key-store vault keyed only under the legacy name; process B opens it with the legacy
/// key and is held right after reading that item while `during` runs (process A). Returns B's
/// answer, the directory, and the two items.
#[allow(clippy::type_complexity)]
fn legacy_open_racing(during: impl FnOnce(&Path, &Arc<MemoryKeyStore>, &Arc<MemoryKeyStore>)) -> (Result<Option<LegacyKey>, VaultFileError>, tempfile::TempDir, Arc<MemoryKeyStore>, Arc<MemoryKeyStore>) {
    let d = tempfile::tempdir().unwrap();
    let (cur, old) = (Arc::new(MemoryKeyStore::new()), Arc::new(MemoryKeyStore::new()));
    let mut v = VaultFile::create(d.path(), NewKey::KeyStore(&*old)).unwrap();
    v.apply(vec![Change::Set { id: id(), value: sv(SECRET), keep_previous: false, changed: "2026-12-06".into() }]).unwrap();
    drop(v);
    let (reached_tx, reached_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel();
    let gate = Arc::new(ReadThenWait { inner: old.clone(), reached: Mutex::new(Some(reached_tx)), go: Mutex::new(Some(go_rx)) });
    let b = {
        let (cur, dir) = (cur.clone(), d.path().to_path_buf());
        std::thread::spawn(move || {
            let ks = MigratingKeyStore::new(cur, gate);
            VaultFile::open(&dir, Unlock::KeyStore(&ks)).map(|v| {
                assert_eq!(v.get(&id()).unwrap().expose(), SECRET);
                v.legacy_key()
            })
        })
    };
    reached_rx.recv().unwrap();
    during(d.path(), &cur, &old);
    go_tx.send(()).unwrap();
    (b.join().unwrap(), d, cur, old)
}

/// Another window's harmless write (the file still kind 1) does not fail the
/// open: it opens, copies nothing, and a later open moves the key.
#[test]
fn a_legacy_key_open_after_a_harmless_write_opens_and_moves_later() {
    let (r, d, cur, old) = legacy_open_racing(|dir, _, old| {
        let mut a = VaultFile::open(dir, Unlock::KeyStore(&**old)).unwrap();
        a.apply(vec![Change::ForgetPrevious(id())]).unwrap();
    });
    assert_eq!(r.unwrap(), Some(LegacyKey::NotCopied));
    assert!(cur.raw().is_none(), "nothing copied");
    let key = old.raw().unwrap();
    let v = VaultFile::open(d.path(), Unlock::KeyStore(&MigratingKeyStore::new(cur.clone(), old.clone()))).unwrap();
    assert_eq!(v.legacy_key(), Some(LegacyKey::Moved));
    assert!(holds(&cur, &key) && old.raw().is_none());
}

/// An item that appeared under the current name meanwhile (written without the
/// lock, as the folder move does) is never overwritten by the legacy key.
#[test]
fn a_legacy_key_open_never_overwrites_a_current_item_that_appeared() {
    let (r, _d, cur, old) = legacy_open_racing(|_, cur, _| cur.store(FOREIGN).unwrap());
    assert_eq!(r.unwrap(), Some(LegacyKey::NotCopied));
    assert!(holds(&cur, FOREIGN), "kept byte for byte");
    assert!(old.raw().is_some(), "the legacy item is kept");
}
