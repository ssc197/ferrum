//! The optional passphrase unlock. Lost writes, recovery by
//! passphrase, Start Over keeping the files, the load rule; turning it off
//! (`stop_requiring_passphrase`); turning it on
//! (`require_passphrase`), its crash points and faults; the pieces: the leftover mark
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

// ---------------------------------------------------------------------------------------
// turning the passphrase on

use ferrum_vault::engine::{Clock, FakeClock};
use ferrum_vault::keystore::BothItems;
use ferrum_vault::secret::SecretSource;
use ferrum_vault::vault_file::test_hooks::Stop;

const PREVIOUS: &str = "sk-zq7canary-0-0123456789";

fn sealed() -> Sealed {
    let mut s = Sealed::default();
    s.ca.insert("/etc/ferrum/zq7-ca.pem".into(), "ab".repeat(32));
    s
}

/// A key-store vault in `dir` under `ks`: one secret with a previous value, the sealed copy.
fn store_vault(dir: &Path, ks: &dyn KeyStore) -> VaultFile {
    let mut v = VaultFile::create(dir, NewKey::KeyStore(ks)).unwrap();
    v.apply(vec![Change::Set { id: id(), value: sv(PREVIOUS), keep_previous: false, changed: "2026-12-05".into() }]).unwrap();
    v.apply(vec![Change::Set { id: id(), value: sv(SECRET), keep_previous: true, changed: "2026-12-06".into() }]).unwrap();
    v.set_sealed(sealed()).unwrap();
    v
}

/// What `intact` compares against.
struct Was {
    id: String,
    created: u64,
    generation: u64,
}

fn was(v: &VaultFile) -> Was {
    Was { id: v.id().unwrap().to_string(), created: v.created().unwrap(), generation: v.generation() }
}

fn intact(v: &VaultFile, w: &Was) {
    assert_eq!(v.id(), Some(w.id.as_str()));
    assert_eq!(v.created(), Some(w.created));
    assert!(v.get(&id()).unwrap().expose() == SECRET, "the secret");
    assert!(v.previous(&id()).unwrap().expose() == PREVIOUS, "its previous value");
    assert_eq!(v.changed(&id()), Some("2026-12-06"));
    assert_eq!(v.len(), 1);
    assert!(v.sealed() == Some(&sealed()), "the sealed copy");
    assert!(v.generation() >= w.generation);
}

fn pass() -> SecretValue {
    sv(PASS)
}

fn on(v: &mut VaultFile, ks: &dyn KeyStore) -> Result<Switched, VaultFileError> {
    v.require_passphrase(&pass(), fast(), ks, &FakeClock::new())
}

fn open_pass(dir: &Path) -> Result<VaultFile, VaultFileError> {
    VaultFile::open(dir, Unlock::Passphrase(&pass()))
}

fn stopped(r: Result<Switched, VaultFileError>) {
    assert!(matches!(&r, Err(VaultFileError::Refused(s)) if s == "stopped by the test"), "stopped: {r:?}");
}

#[test]
fn on_keeps_every_secret_and_the_sealed_copy() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    let w = was(&v);
    assert_eq!(on(&mut v, &ks).unwrap(), Switched::Done(Leftover::Removed));
    assert_eq!(v.kind(), KeyKind::Passphrase);
    assert!(!v.has_leftover());
    intact(&v, &w);
    assert!(ks.raw().is_none(), "the old item is gone");
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"]);
    // The handle still writes, under the passphrase.
    v.apply(vec![Change::ForgetPrevious(SecretId::parse("mcp:other").unwrap())]).unwrap();
    drop(v);
    assert_eq!(VaultFile::probe(d.path()).unwrap(), Some(KeyKind::Passphrase));
    let v = open_pass(d.path()).unwrap();
    intact(&v, &w);
    assert!(!v.has_leftover());
}

#[test]
fn on_the_old_key_opens_nothing_afterwards() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    let old = ks.raw().unwrap();
    on(&mut v, &ks).unwrap();
    drop(v);
    let fresh = MemoryKeyStore::new();
    fresh.store(&old).unwrap();
    assert!(matches!(VaultFile::open(d.path(), Unlock::KeyStore(&fresh)), Err(VaultFileError::WrongKind)));
    let raw = vault_bytes(d.path());
    for w in old.windows(8) {
        assert!(!raw.windows(8).any(|r| r == w), "no part of the old item in the file");
    }
    assert!(holds(&fresh, &old), "nothing deleted by the refused open");
}

#[test]
fn on_a_crash_at_each_step_leaves_exactly_one_means() {
    for stop in [Stop::OnPending, Stop::OnVerified] {
        let d = tempfile::tempdir().unwrap();
        let ks = MemoryKeyStore::new();
        let mut v = store_vault(d.path(), &ks);
        let w = was(&v);
        test_hooks::stop_at(Some(stop));
        stopped(on(&mut v, &ks));
        drop(v);
        assert!(d.path().join(PENDING_REKEY_FILE).exists(), "{stop:?}: the crash left the pending file");
        assert!(matches!(open_pass(d.path()), Err(VaultFileError::WrongKind)), "{stop:?}: the passphrase opens nothing");
        let v = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
        intact(&v, &w);
        assert!(!d.path().join(PENDING_REKEY_FILE).exists(), "{stop:?}: that open removed the pending file");
        assert!(ks.raw().is_some());
    }
    for stop in [Stop::OnCommitted, Stop::OnReadBack, Stop::OnDeleted] {
        let d = tempfile::tempdir().unwrap();
        let ks = MemoryKeyStore::new();
        let mut v = store_vault(d.path(), &ks);
        let w = was(&v);
        test_hooks::stop_at(Some(stop));
        stopped(on(&mut v, &ks));
        drop(v);
        assert!(matches!(VaultFile::open(d.path(), Unlock::KeyStore(&ks)), Err(VaultFileError::WrongKind)), "{stop:?}: the store opens nothing");
        let mut v = open_pass(d.path()).unwrap();
        intact(&v, &w);
        assert!(v.has_leftover(), "{stop:?}: marked");
        assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::Removed, "{stop:?}");
        assert!(ks.raw().is_none(), "{stop:?}");
        assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::None, "{stop:?}");
        assert!(!d.path().join(PENDING_REKEY_FILE).exists());
    }
}

/// Flip one byte of the file at `p`.
fn flip(p: &Path) {
    let mut b = std::fs::read(p).unwrap();
    let n = b.len() - 5;
    b[n] ^= 1;
    std::fs::write(p, b).unwrap();
}

#[test]
fn on_a_corrupted_pending_file_changes_nothing() {
    // A flipped byte, and a pending file whose header salt was changed and sealed again
    // under the key in hand: the verify derives again from the file's own header.
    for case in ["flipped", "resalted"] {
        let d = tempfile::tempdir().unwrap();
        let ks = MemoryKeyStore::new();
        let mut v = store_vault(d.path(), &ks);
        let w = was(&v);
        let before = vault_bytes(d.path());
        let item = ks.raw().unwrap();
        if case == "flipped" {
            test_hooks::after_pending(Some(Box::new(flip)));
        } else {
            test_hooks::resalt_pending(true);
        }
        assert!(on(&mut v, &ks).is_err(), "{case}");
        assert!(vault_bytes(d.path()) == before, "{case}: vault.bin unchanged");
        assert!(holds(&ks, &item), "{case}: the item unchanged");
        assert!(!d.path().join(PENDING_REKEY_FILE).exists(), "{case}: no pending file");
        assert_eq!(v.kind(), KeyKind::KeyStore);
        v.apply(vec![Change::ForgetPrevious(SecretId::parse("mcp:other").unwrap())]).unwrap();
        drop(v);
        let v = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
        intact(&v, &w);
        assert!(!v.has_leftover(), "{case}: the mark was never committed");
    }
}

#[test]
fn on_a_failed_commit_changes_nothing() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    let w = was(&v);
    let before = vault_bytes(d.path());
    let item = ks.raw().unwrap();
    test_hooks::fail_commit(true);
    assert!(on(&mut v, &ks).is_err());
    assert!(vault_bytes(d.path()) == before);
    assert!(holds(&ks, &item));
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"], "the pending file removed");
    v.apply(vec![Change::ForgetPrevious(SecretId::parse("mcp:other").unwrap())]).unwrap();
    drop(v);
    intact(&VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap(), &w);
}

/// A commit that happened but answered an error is found on disk and finished.
#[test]
fn on_a_commit_that_reports_a_failure_but_happened_is_finished() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    let w = was(&v);
    test_hooks::commit_reports_failure(true);
    assert_eq!(on(&mut v, &ks).unwrap(), Switched::Done(Leftover::Removed));
    assert!(ks.raw().is_none());
    drop(v);
    intact(&open_pass(d.path()).unwrap(), &w);
}

#[test]
fn on_a_failed_read_back_deletes_nothing_and_asks_to_reopen() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    let w = was(&v);
    let item = ks.raw().unwrap();
    let clock = FakeClock::new();
    test_hooks::fail_read_back(3);
    assert_eq!(v.require_passphrase(&pass(), fast(), &ks, &clock).unwrap(), Switched::Reopen);
    assert!(holds(&ks, &item), "nothing deleted");
    assert_eq!(clock.slept(), vec![std::time::Duration::from_millis(100); 2]);
    // The handle writes nothing more.
    assert!(v.apply(vec![Change::ForgetPrevious(id())]).is_err());
    drop(v);
    assert_eq!(VaultFile::probe(d.path()).unwrap(), Some(KeyKind::Passphrase));
    let mut v = open_pass(d.path()).unwrap();
    intact(&v, &w);
    assert!(v.has_leftover());
    assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::Removed);
    assert!(ks.raw().is_none());
}

#[test]
fn on_a_read_back_that_works_at_the_third_try_finishes() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    let clock = FakeClock::new();
    test_hooks::fail_read_back(2);
    assert_eq!(v.require_passphrase(&pass(), fast(), &ks, &clock).unwrap(), Switched::Done(Leftover::Removed));
    assert_eq!(clock.slept().iter().sum::<std::time::Duration>(), std::time::Duration::from_millis(200));
    assert!(ks.raw().is_none());
}

#[test]
fn on_deletes_the_legacy_copy_too() {
    let d = tempfile::tempdir().unwrap();
    let (cur, old) = (Arc::new(MemoryKeyStore::new()), Arc::new(MemoryKeyStore::new()));
    let mut v = store_vault(d.path(), &*cur);
    old.store(&cur.raw().unwrap()).unwrap();
    let ks = MigratingKeyStore::new(cur.clone(), old.clone());
    assert_eq!(on(&mut v, &ks).unwrap(), Switched::Done(Leftover::Removed));
    assert!(cur.raw().is_none() && old.raw().is_none(), "both names");
}

/// The store the folder of before the rename writes with (`BothItems`) still reaches
/// the legacy name.
#[test]
fn on_through_both_items_deletes_the_legacy_copy_too() {
    let d = tempfile::tempdir().unwrap();
    let (cur, old) = (Arc::new(MemoryKeyStore::new()), Arc::new(MemoryKeyStore::new()));
    let mut v = store_vault(d.path(), &*cur);
    old.store(&cur.raw().unwrap()).unwrap();
    let m = MigratingKeyStore::new(cur.clone(), old.clone());
    let both = BothItems::new(&m);
    assert_eq!(on(&mut v, &both).unwrap(), Switched::Done(Leftover::Removed));
    assert!(cur.raw().is_none() && old.raw().is_none(), "neither name holds the old key");
}

#[test]
fn on_never_touches_a_foreign_item() {
    let d = tempfile::tempdir().unwrap();
    let (cur, old) = (Arc::new(MemoryKeyStore::new()), Arc::new(MemoryKeyStore::new()));
    let mut v = store_vault(d.path(), &*cur);
    old.store(FOREIGN).unwrap();
    let ks = MigratingKeyStore::new(cur.clone(), old.clone());
    assert_eq!(on(&mut v, &ks).unwrap(), Switched::Done(Leftover::Foreign));
    assert!(cur.raw().is_none());
    assert!(holds(&old, FOREIGN), "kept byte for byte");
    assert!(!v.has_leftover());
}

#[test]
fn on_a_failed_delete_is_reported_and_finished_later() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    let item = ks.raw().unwrap();
    ks.fail_delete(true);
    let r = on(&mut v, &ks).unwrap();
    let Switched::Done(Leftover::Kept(why)) = r else { panic!("not kept: {r:?}") };
    assert!(!why.contains("zq7canary") && !why.contains(std::str::from_utf8(&item).unwrap()), "no secret in the reason");
    assert_eq!(v.kind(), KeyKind::Passphrase);
    assert!(v.has_leftover());
    assert!(holds(&ks, &item));
    ks.fail_delete(false);
    drop(v);
    let mut v = open_pass(d.path()).unwrap();
    assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::Removed);
    assert!(ks.raw().is_none() && !v.has_leftover());
}

/// A file starting like a vault file (stale temporaries are removed only then).
fn vault_like() -> Vec<u8> {
    b"FRVT\x01\x01an older copy under the old key".to_vec()
}

#[test]
fn on_removes_stale_temporaries_and_a_kept_file() {
    for stop in [None, Some(Stop::OnCommitted)] {
        let d = tempfile::tempdir().unwrap();
        let ks = MemoryKeyStore::new();
        let mut v = store_vault(d.path(), &ks);
        std::fs::write(d.path().join(".vault.bin.tmp-9-ff"), vault_like()).unwrap();
        std::fs::write(d.path().join(KEPT_PASSPHRASE_FILE), vault_like()).unwrap();
        test_hooks::stop_at(stop);
        let r = on(&mut v, &ks);
        match stop {
            None => {
                assert_eq!(r.unwrap(), Switched::Done(Leftover::Removed));
                assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"]);
            }
            Some(_) => {
                stopped(r);
                assert_eq!(files(d.path()), vec![".vault.bin.tmp-9-ff", "vault.bin", "vault.bin.passphrase-kept", "vault.lock"], "not before the commit");
            }
        }
    }
}

#[test]
fn on_refuses_a_passphrase_vault() {
    let d = tempfile::tempdir().unwrap();
    let mut v = passphrase_vault(d.path());
    let ks = MemoryKeyStore::new();
    let before = vault_bytes(d.path());
    assert!(matches!(on(&mut v, &ks), Err(VaultFileError::WrongKind)));
    assert!(vault_bytes(d.path()) == before, "nothing written");
    assert_eq!(ks.loads(), 0);
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"]);
}

/// Is `vault.lock` in `dir` held (by another open file)?
fn lock_held(dir: &Path) -> bool {
    let f = std::fs::OpenOptions::new().read(true).write(true).open(dir.join(LOCK_FILE)).unwrap();
    match f.try_lock() {
        Ok(()) => {
            f.unlock().unwrap();
            false
        }
        Err(std::fs::TryLockError::WouldBlock) => true,
        Err(e) => panic!("{e:?}"),
    }
}

#[test]
fn on_holds_the_lock_from_the_first_write_to_the_last() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (dir, s) = (d.path().to_path_buf(), seen.clone());
    test_hooks::after_lock(Some(Box::new(move || s.lock().unwrap().push(("after_lock", lock_held(&dir))))));
    let (dir, s) = (d.path().to_path_buf(), seen.clone());
    test_hooks::after_pending(Some(Box::new(move |_| s.lock().unwrap().push(("after_pending", lock_held(&dir))))));
    let (dir, s) = (d.path().to_path_buf(), seen.clone());
    test_hooks::after_deleted(Some(Box::new(move |_| s.lock().unwrap().push(("after_deleted", lock_held(&dir))))));
    test_hooks::stop_at(Some(Stop::OnDeleted));
    stopped(on(&mut v, &ks));
    assert_eq!(*seen.lock().unwrap(), vec![("after_lock", true), ("after_pending", true), ("after_deleted", true)]);
    assert!(!lock_held(d.path()), "free after the return");
}

#[test]
fn on_keeps_unknown_members_and_an_earlier_mark() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    let item = ks.raw().unwrap();
    test_hooks::set_mark(&mut v, &[ITEM_A]).unwrap();
    test_hooks::write_member(&mut v, "future_member", serde_json::json!({"a": 1})).unwrap();
    test_hooks::stop_at(Some(Stop::OnCommitted));
    stopped(on(&mut v, &ks));
    drop(v);
    let mut v = open_pass(d.path()).unwrap();
    assert_eq!(test_hooks::mark_len(&v), 2);
    assert!(test_hooks::is_marked(&v, ITEM_A) && test_hooks::is_marked(&v, &item), "{{A, H(K)}}");
    assert_eq!(test_hooks::plaintext_on_disk(&v)["future_member"], serde_json::json!({"a": 1}));
    assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::Removed);
    assert!(!v.has_leftover());
    assert_eq!(test_hooks::plaintext_on_disk(&v)["future_member"], serde_json::json!({"a": 1}));
}

/// Step 1 refused (the mark is full): nothing written, nothing read from the store.
#[test]
fn on_with_a_full_mark_is_refused_and_changes_nothing() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    test_hooks::set_mark(&mut v, &[ITEM_A, ITEM_B]).unwrap();
    let before = vault_bytes(d.path());
    let item = ks.raw().unwrap();
    assert!(matches!(on(&mut v, &ks), Err(VaultFileError::Refused(_))));
    assert!(vault_bytes(d.path()) == before);
    assert!(holds(&ks, &item));
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"]);
}

/// Step 6 fails (the cleared mark cannot be written): the vault is a passphrase vault, the
/// answer is true, and the mark stays until the next settle.
#[cfg(unix)]
#[test]
fn on_a_failed_last_write_keeps_the_mark_for_the_next_unlock() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    test_hooks::after_deleted(Some(Box::new(|dir: &Path| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o500)).unwrap())));
    let r = on(&mut v, &ks);
    std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(r.unwrap(), Switched::Done(Leftover::Removed));
    assert!(ks.raw().is_none());
    assert_eq!(v.kind(), KeyKind::Passphrase);
    assert!(v.has_leftover(), "the mark is still on disk");
    drop(v);
    let mut v = open_pass(d.path()).unwrap();
    assert!(v.has_leftover());
    assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::Removed);
    assert!(!v.has_leftover());
}

/// A key-store item is never written for a vault file that is not a key-store vault.
#[test]
fn a_key_item_is_stored_only_beside_a_key_store_vault() {
    let d = tempfile::tempdir().unwrap();
    drop(passphrase_vault(d.path()));
    let ks = MemoryKeyStore::new();
    assert!(!test_hooks::store_key_item_for(d.path(), &ks, ITEM_A).unwrap());
    assert!(ks.raw().is_none(), "nothing stored beside a passphrase vault");
    let e = tempfile::tempdir().unwrap();
    assert!(!test_hooks::store_key_item_for(e.path(), &ks, ITEM_A).unwrap());
    assert!(ks.raw().is_none(), "nothing stored without a vault");
    let f = tempfile::tempdir().unwrap();
    let other = MemoryKeyStore::new();
    drop(store_vault(f.path(), &other));
    assert!(test_hooks::store_key_item_for(f.path(), &ks, ITEM_A).unwrap());
    assert!(holds(&ks, ITEM_A));
}

#[test]
fn require_passphrase_secrets_stay_out_of_debug() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    on(&mut v, &ks).unwrap();
    let dbg = format!("{v:?} {:?}", Switched::Done(Leftover::Removed));
    assert!(!dbg.contains("zq7canary"));
    let _ = (v.generation(), FakeClock::new().now());
}

// ---------------------------------------------------------------------------------------
// the verify and the read-back compare everything; the pending header
// is the one written, checked before any derivation; a commit error is judged by the
// pending file; the guard of a folder move's copy; an empty passphrase.

use ferrum_vault::vault_file::test_hooks::Alter;

// The entry's name, its previous value and its date added
const ALTERS: [Alter; 11] = [Alter::Value, Alter::RenamedEntry, Alter::Previous, Alter::Changed, Alter::MissingEntry, Alter::Sealed, Alter::Mark, Alter::Other, Alter::Generation, Alter::Id, Alter::Created];

/// A pending file sealed with the right key and header but other content is refused
/// with nothing changed, for each part the verify compares.
#[test]
fn on_a_pending_file_with_other_content_changes_nothing() {
    for alter in ALTERS {
        let d = tempfile::tempdir().unwrap();
        let ks = MemoryKeyStore::new();
        let mut v = store_vault(d.path(), &ks);
        test_hooks::write_member(&mut v, "future_member", serde_json::json!({"a": 1})).unwrap();
        let w = was(&v);
        let before = vault_bytes(d.path());
        let item = ks.raw().unwrap();
        test_hooks::alter_pending(Some(alter));
        assert!(matches!(on(&mut v, &ks), Err(VaultFileError::Refused(_))), "{alter:?}");
        assert!(vault_bytes(d.path()) == before, "{alter:?}: vault.bin untouched");
        assert!(holds(&ks, &item), "{alter:?}: the store key present");
        assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"], "{alter:?}: the pending file removed");
        assert_eq!(v.kind(), KeyKind::KeyStore);
        drop(v);
        intact(&VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap(), &w);
    }
}

/// A committed file that decrypts with the new key but holds other content is not read
/// back: `Reopen`, nothing deleted.
#[test]
fn on_a_committed_file_with_other_content_deletes_nothing() {
    for alter in ALTERS {
        let d = tempfile::tempdir().unwrap();
        let ks = MemoryKeyStore::new();
        let mut v = store_vault(d.path(), &ks);
        test_hooks::write_member(&mut v, "future_member", serde_json::json!({"a": 1})).unwrap();
        let item = ks.raw().unwrap();
        test_hooks::alter_committed(Some(alter));
        assert_eq!(on(&mut v, &ks).unwrap(), Switched::Reopen, "{alter:?}");
        assert!(holds(&ks, &item), "{alter:?}: nothing deleted");
        assert!(v.apply(vec![Change::ForgetPrevious(id())]).is_err(), "{alter:?}: the handle writes nothing");
    }
}

/// A pending file whose header is not the one this switch wrote (another salt, heavier
/// key derivation settings) is refused before any key derivation.
#[test]
fn on_a_pending_file_with_another_header_runs_no_derivation() {
    for case in ["resalted", "heavier"] {
        let d = tempfile::tempdir().unwrap();
        let ks = MemoryKeyStore::new();
        let mut v = store_vault(d.path(), &ks);
        let before = vault_bytes(d.path());
        let item = ks.raw().unwrap();
        if case == "resalted" {
            test_hooks::resalt_pending(true);
        } else {
            test_hooks::heavier_pending(true);
        }
        let n = test_hooks::derivations();
        assert!(matches!(on(&mut v, &ks), Err(VaultFileError::Refused(_))), "{case}");
        assert_eq!(test_hooks::derivations() - n, 1, "{case}: only the switch's own derivation ran");
        assert!(vault_bytes(d.path()) == before && holds(&ks, &item), "{case}: nothing changed");
        assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"], "{case}");
    }
}

/// The verify derives the key again from the passphrase (never the key in
/// hand): a switch derives exactly twice.
#[test]
fn on_derives_the_key_again_to_verify() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    let n = test_hooks::derivations();
    assert_eq!(on(&mut v, &ks).unwrap(), Switched::Done(Leftover::Removed));
    assert_eq!(test_hooks::derivations() - n, 2);
}

/// A commit that happened but answered an error, then cannot be read back: `Reopen`,
/// never "nothing changed"; nothing deleted.
#[test]
fn on_a_commit_error_after_the_rename_that_cannot_be_read_back_asks_to_reopen() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    let w = was(&v);
    let item = ks.raw().unwrap();
    test_hooks::commit_reports_failure(true);
    test_hooks::fail_read_back(3);
    assert_eq!(on(&mut v, &ks).unwrap(), Switched::Reopen);
    assert!(holds(&ks, &item), "nothing deleted");
    drop(v);
    assert_eq!(VaultFile::probe(d.path()).unwrap(), Some(KeyKind::Passphrase));
    let mut v = open_pass(d.path()).unwrap();
    intact(&v, &w);
    assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::Removed);
}

/// The copy before a folder move never overwrites an item already under the current name.
#[test]
fn a_key_item_is_never_stored_over_a_current_item() {
    let d = tempfile::tempdir().unwrap();
    let other = MemoryKeyStore::new();
    drop(store_vault(d.path(), &other));
    let ks = MemoryKeyStore::new();
    ks.store(FOREIGN).unwrap();
    assert!(!test_hooks::store_key_item_for(d.path(), &ks, ITEM_A).unwrap());
    assert!(holds(&ks, FOREIGN), "kept byte for byte");
    ks.fail_load(true);
    assert!(matches!(test_hooks::store_key_item_for(d.path(), &ks, ITEM_A), Err(VaultFileError::KeyStore(_)))); // The exact answer to a read error
    ks.fail_load(false);
    assert!(holds(&ks, FOREIGN));
}

/// An empty passphrase is refused before anything is written or read.
#[test]
fn on_refuses_an_empty_passphrase() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    let before = vault_bytes(d.path());
    let item = ks.raw().unwrap();
    assert!(matches!(v.require_passphrase(&sv(""), fast(), &ks, &FakeClock::new()), Err(VaultFileError::Refused(_))));
    assert!(vault_bytes(d.path()) == before && holds(&ks, &item));
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"]);
}

// ---------------------------------------------------------------------------------------
// turning the passphrase off

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// A passphrase vault with the content of `store_vault`.
fn pass_vault(dir: &Path) -> VaultFile {
    let mut v = VaultFile::create(dir, NewKey::Passphrase(&pass(), fast())).unwrap();
    v.apply(vec![Change::Set { id: id(), value: sv(PREVIOUS), keep_previous: false, changed: "2026-12-05".into() }]).unwrap();
    v.apply(vec![Change::Set { id: id(), value: sv(SECRET), keep_previous: true, changed: "2026-12-06".into() }]).unwrap();
    v.set_sealed(sealed()).unwrap();
    v
}

fn off(v: &mut VaultFile, ks: &dyn KeyStore) -> Result<Switched, VaultFileError> {
    v.stop_requiring_passphrase(&pass(), ks, false, &FakeClock::new())
}

fn open_store(dir: &Path, ks: &dyn KeyStore) -> Result<VaultFile, VaultFileError> {
    VaultFile::open(dir, Unlock::KeyStore(ks))
}

/// A store whose `store` keeps another value than it was given.
#[derive(Default)]
struct Garbling(MemoryKeyStore);

impl KeyStore for Garbling {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        self.0.load()
    }
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError> {
        let mut g = value.to_vec();
        g.reverse();
        self.0.store(&g)
    }
    fn delete(&self) -> Result<bool, KeyStoreError> {
        self.0.delete()
    }
}

/// A store whose loads fail once something was stored, until `heal`.
#[derive(Default)]
struct ReadBackFails {
    inner: MemoryKeyStore,
    failing: AtomicBool,
}

impl ReadBackFails {
    fn heal(&self) {
        self.failing.store(false, Ordering::SeqCst);
    }
}

impl KeyStore for ReadBackFails {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        if self.failing.load(Ordering::SeqCst) {
            return Err(KeyStoreError::Failed("cannot read (test)".into()));
        }
        self.inner.load()
    }
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError> {
        self.inner.store(value)?;
        self.failing.store(true, Ordering::SeqCst);
        Ok(())
    }
    fn delete(&self) -> Result<bool, KeyStoreError> {
        self.inner.delete()
    }
}

/// What a scripted load does: given the load's number (from 1) and the item, maybe answer
/// something else (and maybe change the item).
type LoadScript = Box<dyn FnMut(usize, &MemoryKeyStore) -> Option<Option<Vec<u8>>> + Send>;

/// A store whose loads follow a script.
struct Scripted {
    inner: MemoryKeyStore,
    n: AtomicUsize,
    script: Mutex<LoadScript>,
}

impl Scripted {
    fn new(script: LoadScript) -> Self {
        Scripted { inner: MemoryKeyStore::new(), n: AtomicUsize::new(0), script: Mutex::new(script) }
    }
}

impl KeyStore for Scripted {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        let n = self.n.fetch_add(1, Ordering::SeqCst) + 1;
        match (self.script.lock().unwrap())(n, &self.inner) {
            Some(v) => Ok(v.map(Zeroizing::new)),
            None => self.inner.load(),
        }
    }
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError> {
        self.inner.store(value)
    }
    fn delete(&self) -> Result<bool, KeyStoreError> {
        self.inner.delete()
    }
}

#[test]
fn off_keeps_every_secret_and_the_sealed_copy() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let w = was(&v);
    let ks = MemoryKeyStore::new();
    assert_eq!(off(&mut v, &ks).unwrap(), Switched::Done(Leftover::None));
    assert_eq!(v.kind(), KeyKind::KeyStore);
    intact(&v, &w);
    assert!(!v.has_leftover());
    assert!(ks.raw().is_some());
    v.apply(vec![Change::ForgetPrevious(SecretId::parse("mcp:other").unwrap())]).unwrap();
    drop(v);
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.bin.passphrase-kept", "vault.lock"]);
    let v = open_store(d.path(), &ks).unwrap();
    intact(&v, &w);
    assert!(!v.has_leftover(), "the key-store file has no mark");
    assert!(matches!(open_pass(d.path()), Err(VaultFileError::WrongKind)));
}

#[test]
fn off_the_kept_file_opens_with_the_passphrase_and_is_the_vault_at_the_switch() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let w = was(&v);
    let ks = MemoryKeyStore::new();
    off(&mut v, &ks).unwrap();
    let k2 = ks.raw().unwrap();
    drop(v);
    let kept = std::fs::read(d.path().join(KEPT_PASSPHRASE_FILE)).unwrap();
    let e = tempfile::tempdir().unwrap();
    std::fs::write(e.path().join(VAULT_FILE), &kept).unwrap();
    let kv = open_pass(e.path()).unwrap();
    intact(&kv, &w);
    assert_eq!(kv.kind(), KeyKind::Passphrase);
    // The kept copy does not ask for the store key to be deleted.
    assert!(!test_hooks::is_marked(&kv, &k2), "no fingerprint of K2 in the kept file");
    assert!(!kv.has_leftover());
}

#[test]
fn off_a_wrong_passphrase_writes_nothing_and_reads_no_store() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let before = vault_bytes(d.path());
    let ks = MemoryKeyStore::new();
    let r = v.stop_requiring_passphrase(&sv(PASS2), &ks, false, &FakeClock::new());
    assert!(matches!(r, Err(VaultFileError::WrongKey)), "{r:?}");
    assert!(vault_bytes(d.path()) == before);
    assert_eq!(ks.loads(), 0);
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"]);
    assert!(!format!("{r:?}").contains("zq7canary"));
    // The handle is still usable.
    v.apply(vec![Change::ForgetPrevious(SecretId::parse("mcp:other").unwrap())]).unwrap();
}

#[test]
fn off_a_crash_at_each_step_leaves_the_passphrase_until_the_commit() {
    for stop in [Stop::OffMarked, Stop::OffKept, Stop::OffPending, Stop::OffStored, Stop::OffVerified] {
        let d = tempfile::tempdir().unwrap();
        let mut v = pass_vault(d.path());
        let w = was(&v);
        let ks = MemoryKeyStore::new();
        test_hooks::stop_at(Some(stop));
        stopped(off(&mut v, &ks));
        drop(v);
        assert!(matches!(open_store(d.path(), &ks), Err(VaultFileError::WrongKind)), "{stop:?}: the store opens nothing");
        let mut v = open_pass(d.path()).unwrap();
        intact(&v, &w);
        assert!(!d.path().join(PENDING_REKEY_FILE).exists(), "{stop:?}: the passphrase's open removed the pending file");
        assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::Removed, "{stop:?}");
        assert!(ks.raw().is_none(), "{stop:?}: K2's item is gone");
    }
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let w = was(&v);
    let ks = MemoryKeyStore::new();
    test_hooks::stop_at(Some(Stop::OffCommitted));
    stopped(off(&mut v, &ks));
    drop(v);
    intact(&open_store(d.path(), &ks).unwrap(), &w);
    assert!(matches!(open_pass(d.path()), Err(VaultFileError::WrongKind)), "OffCommitted: the passphrase opens nothing");
}

/// After a refused "off": still a passphrase vault, its handle usable, no pending or kept file.
fn refused_and_clean(d: &Path, v: &mut VaultFile, w: &Was, case: &str) {
    assert_eq!(v.kind(), KeyKind::Passphrase, "{case}");
    assert_eq!(files(d), vec!["vault.bin", "vault.lock"], "{case}: no pending, no kept file");
    v.apply(vec![Change::ForgetPrevious(SecretId::parse("mcp:other").unwrap())]).unwrap();
    assert_eq!(VaultFile::probe(d).unwrap(), Some(KeyKind::Passphrase), "{case}");
    intact(&open_pass(d).unwrap(), w);
}

#[test]
fn off_a_store_that_fails_changes_nothing() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let w = was(&v);
    let ks = MemoryKeyStore::new();
    ks.fail_store(true);
    assert!(off(&mut v, &ks).is_err());
    assert!(ks.raw().is_none());
    refused_and_clean(d.path(), &mut v, &w, "fail_store");
}

#[test]
fn off_a_store_that_garbles_is_refused_and_cleaned() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let w = was(&v);
    let ks = Garbling::default();
    assert!(off(&mut v, &ks).is_err());
    assert!(ks.0.raw().is_none(), "what the store made of this switch's write is removed");
    refused_and_clean(d.path(), &mut v, &w, "garbling");
}

#[test]
fn off_a_store_that_cannot_be_read_back_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let w = was(&v);
    let ks = ReadBackFails::default();
    assert!(off(&mut v, &ks).is_err());
    assert!(v.has_leftover(), "the mark stays");
    refused_and_clean(d.path(), &mut v, &w, "read back fails");
    ks.heal();
    let mut v = open_pass(d.path()).unwrap();
    assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::Removed);
    assert!(ks.inner.raw().is_none());
}

#[test]
fn off_a_corrupted_pending_file_is_refused_and_cleaned() {
    for case in ["flipped", "second load differs"] {
        let d = tempfile::tempdir().unwrap();
        let mut v = pass_vault(d.path());
        let w = was(&v);
        // The verify decrypts with the key read from the store again, not K2 in hand.
        let ks = Scripted::new(Box::new(|n, _| (n == 3).then(|| Some(FOREIGN.to_vec()))));
        if case == "flipped" {
            *ks.script.lock().unwrap() = Box::new(|_, _| None);
            test_hooks::after_pending(Some(Box::new(flip)));
        }
        assert!(off(&mut v, &ks).is_err(), "{case}");
        assert!(ks.inner.raw().is_none(), "{case}: the item this switch wrote is removed");
        refused_and_clean(d.path(), &mut v, &w, case);
    }
}

/// A pending file with the right key and header but other content is refused, for
/// every part the verify compares.
#[test]
fn off_a_pending_file_with_other_content_is_refused_and_cleaned() {
    for alter in ALTERS {
        let d = tempfile::tempdir().unwrap();
        let mut v = pass_vault(d.path());
        let w = was(&v);
        let ks = MemoryKeyStore::new();
        test_hooks::alter_pending(Some(alter));
        assert!(matches!(off(&mut v, &ks), Err(VaultFileError::Refused(_))), "{alter:?}");
        assert!(ks.raw().is_none(), "{alter:?}");
        refused_and_clean(d.path(), &mut v, &w, &format!("{alter:?}"));
    }
}

/// A committed file with other content is not read back: `Reopen`.
#[test]
fn off_a_committed_file_with_other_content_asks_to_reopen() {
    for alter in ALTERS {
        let d = tempfile::tempdir().unwrap();
        let mut v = pass_vault(d.path());
        let ks = MemoryKeyStore::new();
        test_hooks::alter_committed(Some(alter));
        assert_eq!(off(&mut v, &ks).unwrap(), Switched::Reopen, "{alter:?}");
        assert!(v.apply(vec![Change::ForgetPrevious(id())]).is_err(), "{alter:?}");
    }
}

#[test]
fn off_a_failed_commit_is_refused_and_cleaned() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let w = was(&v);
    let ks = MemoryKeyStore::new();
    test_hooks::fail_commit(true);
    assert!(off(&mut v, &ks).is_err());
    assert!(ks.raw().is_none());
    refused_and_clean(d.path(), &mut v, &w, "failed commit");
}

/// A commit error after the rename is judged by the pending file: `Reopen`, the store
/// opens the vault.
#[test]
fn off_a_commit_error_after_the_rename_asks_to_reopen() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let w = was(&v);
    let ks = MemoryKeyStore::new();
    test_hooks::commit_reports_failure(true);
    test_hooks::fail_read_back(3);
    assert_eq!(off(&mut v, &ks).unwrap(), Switched::Reopen);
    drop(v);
    intact(&open_store(d.path(), &ks).unwrap(), &w);
}

#[test]
fn off_cleanup_leaves_an_item_another_process_changed() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let w = was(&v);
    // Loads: 1 the check, 2 the read-back, 3 the verify; right after the verify another
    // process puts another value there.
    let ks = Scripted::new(Box::new(|n, inner| {
        if n == 3 {
            let now = inner.raw();
            inner.store(FOREIGN).unwrap();
            return Some(now);
        }
        None
    }));
    test_hooks::fail_commit(true);
    assert!(off(&mut v, &ks).is_err());
    assert!(holds(&ks.inner, FOREIGN), "kept byte for byte");
    refused_and_clean(d.path(), &mut v, &w, "changed by another process");
}

#[test]
fn off_a_failed_read_back_asks_to_reopen() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let w = was(&v);
    let ks = MemoryKeyStore::new();
    let clock = FakeClock::new();
    test_hooks::fail_read_back(3);
    assert_eq!(v.stop_requiring_passphrase(&pass(), &ks, false, &clock).unwrap(), Switched::Reopen);
    assert_eq!(clock.slept(), vec![std::time::Duration::from_millis(100); 2]);
    assert!(v.apply(vec![Change::ForgetPrevious(id())]).is_err());
    drop(v);
    intact(&open_store(d.path(), &ks).unwrap(), &w);
}

#[test]
fn off_refuses_a_foreign_current_item() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let before = vault_bytes(d.path());
    let ks = MemoryKeyStore::new();
    ks.store(FOREIGN).unwrap();
    assert!(matches!(off(&mut v, &ks), Err(VaultFileError::ForeignItem { legacy: false })));
    assert!(holds(&ks, FOREIGN), "kept byte for byte");
    assert!(vault_bytes(d.path()) == before);
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"], "no kept file");
}

#[test]
fn off_with_both_names_refuses_a_foreign_legacy_item() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let before = vault_bytes(d.path());
    let (cur, old) = (Arc::new(MemoryKeyStore::new()), Arc::new(MemoryKeyStore::new()));
    old.store(FOREIGN).unwrap();
    let ks = MigratingKeyStore::new(cur.clone(), old.clone());
    assert!(matches!(v.stop_requiring_passphrase(&pass(), &ks, true, &FakeClock::new()), Err(VaultFileError::ForeignItem { legacy: true })));
    assert!(cur.raw().is_none() && holds(&old, FOREIGN), "both unchanged");
    assert!(vault_bytes(d.path()) == before);
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"]);
}

#[test]
fn off_without_both_names_never_reads_or_writes_the_legacy_item() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let (cur, old) = (Arc::new(MemoryKeyStore::new()), Arc::new(MemoryKeyStore::new()));
    old.store(FOREIGN).unwrap();
    let ks = MigratingKeyStore::new(cur.clone(), old.clone());
    assert_eq!(off(&mut v, &ks).unwrap(), Switched::Done(Leftover::None));
    assert_eq!(old.loads(), 0);
    assert!(holds(&old, FOREIGN));
    assert!(cur.raw().is_some());
}

#[test]
fn off_keeps_an_earlier_mark_until_its_item_is_gone() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    let k = ks.raw().unwrap();
    ks.fail_delete(true);
    assert!(matches!(on(&mut v, &ks).unwrap(), Switched::Done(Leftover::Kept(_))));
    test_hooks::stop_at(Some(Stop::OffMarked));
    stopped(off(&mut v, &ks));
    drop(v);
    let mut v = open_pass(d.path()).unwrap();
    assert!(test_hooks::is_marked(&v, &k), "the earlier mark stays");
    assert!(matches!(v.settle_leftover(&ks).unwrap(), Leftover::Kept(_)));
    assert!(v.has_leftover());
    ks.fail_delete(false);
    assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::Removed);
    assert!(ks.raw().is_none());
}

#[test]
fn off_replaces_its_own_leftover() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    let k = ks.raw().unwrap();
    ks.fail_delete(true);
    assert!(matches!(on(&mut v, &ks).unwrap(), Switched::Done(Leftover::Kept(_))));
    ks.fail_delete(false);
    assert_eq!(off(&mut v, &ks).unwrap(), Switched::Done(Leftover::None));
    let k2 = ks.raw().unwrap();
    assert!(k2 != k, "K2 replaced K");
    assert_eq!(test_hooks::mark_len(&v), 0, "the key-store file has no mark");
    drop(v);
    assert!(!open_store(d.path(), &ks).unwrap().has_leftover());
}

#[test]
fn off_in_the_legacy_folder_stores_under_both_names() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let (cur, old) = (Arc::new(MemoryKeyStore::new()), Arc::new(MemoryKeyStore::new()));
    let ks = MigratingKeyStore::new(cur.clone(), old.clone());
    assert_eq!(v.stop_requiring_passphrase(&pass(), &ks, true, &FakeClock::new()).unwrap(), Switched::Done(Leftover::None));
    let k2 = cur.raw().unwrap();
    assert!(holds(&old, &k2), "both names hold K2");
    // A failure after the store puts both back as they were (empty).
    let e = tempfile::tempdir().unwrap();
    let mut v = pass_vault(e.path());
    let (cur, old) = (Arc::new(MemoryKeyStore::new()), Arc::new(MemoryKeyStore::new()));
    let ks = MigratingKeyStore::new(cur.clone(), old.clone());
    test_hooks::fail_commit(true);
    assert!(v.stop_requiring_passphrase(&pass(), &ks, true, &FakeClock::new()).is_err());
    assert!(cur.raw().is_none() && old.raw().is_none(), "both back to empty");
    assert_eq!(files(e.path()), vec!["vault.bin", "vault.lock"]);
}

#[test]
fn off_an_unavailable_store_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let before = vault_bytes(d.path());
    let ks = MemoryKeyStore::unavailable("no keyring (test)");
    assert!(matches!(off(&mut v, &ks), Err(VaultFileError::KeyStore(_))));
    assert!(vault_bytes(d.path()) == before);
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"]);
}

/// From a cold start: an attacker's kind-1 pending file and its key in the store beside a
/// passphrase vault. Nothing opens with the planted key; the passphrase opens the real vault
/// and that open removes the pending file.
#[test]
fn a_planted_pending_file_and_store_item_never_replace_a_passphrase_vault() {
    let d = tempfile::tempdir().unwrap();
    let w = was(&pass_vault(d.path()));
    let e = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut planted = VaultFile::create(e.path(), NewKey::KeyStore(&ks)).unwrap();
    planted.apply(vec![Change::Set { id: id(), value: sv("sk-planted-0123456789"), keep_previous: false, changed: "2026-12-06".into() }]).unwrap();
    drop(planted);
    std::fs::copy(e.path().join(VAULT_FILE), d.path().join(PENDING_REKEY_FILE)).unwrap();
    let before = vault_bytes(d.path());
    assert_eq!(VaultFile::probe(d.path()).unwrap(), Some(KeyKind::Passphrase));
    assert!(matches!(open_store(d.path(), &ks), Err(VaultFileError::WrongKind)));
    assert!(vault_bytes(d.path()) == before, "vault.bin unchanged");
    let v = open_pass(d.path()).unwrap();
    intact(&v, &w);
    assert!(!d.path().join(PENDING_REKEY_FILE).exists(), "the passphrase's open removed the planted file");
    assert_eq!(VaultFile::probe(d.path()).unwrap(), Some(KeyKind::Passphrase));
}

#[test]
fn on_then_off_then_on_round_trips() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    let w = was(&v);
    let mut g = v.generation();
    for step in ["on", "off", "on again"] {
        let r = if step == "off" { off(&mut v, &ks) } else { on(&mut v, &ks) };
        assert!(matches!(r, Ok(Switched::Done(_))), "{step}: {r:?}");
        intact(&v, &w);
        assert!(v.generation() > g, "{step}: the generation only grows");
        g = v.generation();
    }
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"], "after the second on no kept file");
    assert!(ks.raw().is_none());
    drop(v);
    intact(&open_pass(d.path()).unwrap(), &w);
}

#[test]
fn a_second_handle_sees_the_switch_as_a_stale_key() {
    // on
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut a = store_vault(d.path(), &ks);
    let mut b = open_store(d.path(), &ks).unwrap();
    on(&mut a, &ks).unwrap();
    let before = vault_bytes(d.path());
    assert!(matches!(b.apply(vec![Change::ForgetPrevious(id())]), Err(VaultFileError::WrongKey)), "after on");
    assert!(vault_bytes(d.path()) == before);
    // off
    let mut b = open_pass(d.path()).unwrap();
    off(&mut a, &ks).unwrap();
    let before = vault_bytes(d.path());
    assert!(matches!(b.apply(vec![Change::ForgetPrevious(id())]), Err(VaultFileError::WrongKey)), "after off");
    assert!(vault_bytes(d.path()) == before);
}

/// Two windows (threads stand in for processes: `vault.lock` is a lock per open file) turn
/// the passphrase off at once: both return, one form on disk, intact.
#[test]
fn two_processes_switching_at_once_end_in_one_form() {
    for _ in 0..5 {
        let d = tempfile::tempdir().unwrap();
        let w = was(&pass_vault(d.path()));
        let ks = Arc::new(MemoryKeyStore::new());
        let go = Arc::new(std::sync::Barrier::new(2));
        let runs: Vec<_> = (0..2)
            .map(|_| {
                let (dir, ks, go) = (d.path().to_path_buf(), ks.clone(), go.clone());
                std::thread::spawn(move || {
                    let mut v = open_pass(&dir).unwrap();
                    go.wait();
                    v.stop_requiring_passphrase(&pass(), &*ks, false, &FakeClock::new()).map_err(|e| e.to_string())
                })
            })
            .collect();
        let answers: Vec<_> = runs.into_iter().map(|r| r.join().unwrap()).collect();
        assert_eq!(answers.iter().filter(|a| matches!(a, Ok(Switched::Done(_)))).count(), 1, "{answers:?}");
        assert_eq!(VaultFile::probe(d.path()).unwrap(), Some(KeyKind::KeyStore));
        intact(&open_store(d.path(), &*ks).unwrap(), &w);
        assert!(!d.path().join(PENDING_REKEY_FILE).exists());
    }
}

#[test]
fn off_holds_the_lock_from_the_first_write_to_the_last() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let ks = MemoryKeyStore::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (dir, s) = (d.path().to_path_buf(), seen.clone());
    test_hooks::after_lock(Some(Box::new(move || s.lock().unwrap().push(("after_lock", lock_held(&dir))))));
    let (dir, s) = (d.path().to_path_buf(), seen.clone());
    test_hooks::after_pending(Some(Box::new(move |_| s.lock().unwrap().push(("after_pending", lock_held(&dir))))));
    let (dir, s) = (d.path().to_path_buf(), seen.clone());
    test_hooks::after_deleted(Some(Box::new(move |_| s.lock().unwrap().push(("before_the_return", lock_held(&dir))))));
    assert_eq!(off(&mut v, &ks).unwrap(), Switched::Done(Leftover::None));
    assert_eq!(*seen.lock().unwrap(), vec![("after_lock", true), ("after_pending", true), ("before_the_return", true)]);
    assert!(!lock_held(d.path()), "free after the return");
}

/// In a key-store vault a settle never calls the vault's own key foreign (an earlier mark
/// kept by "off" when the old name could not be checked).
#[test]
fn settle_in_a_key_store_vault_never_calls_its_own_key_foreign() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    test_hooks::set_mark(&mut v, &[ITEM_A]).unwrap();
    assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::Removed);
    assert!(ks.raw().is_some(), "the vault's own key kept");
}

/// Without both names the old name is not written by "off", so a mark for a key that may
/// still be there stays in the key-store file; its settle then removes it under the old name
/// and keeps the vault's own key.
#[test]
fn off_without_both_names_keeps_the_mark_for_the_old_name() {
    let d = tempfile::tempdir().unwrap();
    let (cur, old) = (Arc::new(MemoryKeyStore::new()), Arc::new(MemoryKeyStore::new()));
    let mut v = store_vault(d.path(), &*cur);
    let k = cur.raw().unwrap();
    old.store(&k).unwrap();
    let ks = MigratingKeyStore::new(cur.clone(), old.clone());
    cur.fail_delete(true);
    old.fail_delete(true);
    assert!(matches!(on(&mut v, &ks).unwrap(), Switched::Done(Leftover::Kept(_))));
    cur.fail_delete(false);
    old.fail_delete(false);
    assert_eq!(v.stop_requiring_passphrase(&pass(), &ks, false, &FakeClock::new()).unwrap(), Switched::Done(Leftover::None));
    let k2 = cur.raw().unwrap();
    assert!(holds(&old, &k), "the old name still holds K");
    assert!(test_hooks::is_marked(&v, &k), "so its mark stays");
    assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::Removed);
    assert!(old.raw().is_none(), "K removed under the old name");
    assert!(holds(&cur, &k2), "the vault's own key kept");
    assert!(!v.has_leftover());
}

// ---------------------------------------------------------------------------------------

/// "on" whose delete failed (mark {K}), then an "off" that failed after its store write
/// (the undo deleted K2, which had overwritten K): the store is empty and the mark records
/// {K, K2}. The next "off" drops the fingerprints no item holds and succeeds.
#[test]
fn off_after_a_failed_off_is_not_stopped_by_records_of_gone_items() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    let w = was(&v);
    ks.fail_delete(true);
    assert!(matches!(on(&mut v, &ks).unwrap(), Switched::Done(Leftover::Kept(_))));
    ks.fail_delete(false);
    test_hooks::fail_commit(true);
    assert!(off(&mut v, &ks).is_err());
    assert!(ks.raw().is_none(), "the store is empty");
    assert_eq!(test_hooks::mark_len(&v), 2, "{{K, K2}} recorded");
    assert_eq!(off(&mut v, &ks).unwrap(), Switched::Done(Leftover::None));
    drop(v);
    intact(&open_store(d.path(), &ks).unwrap(), &w);
}

/// Without both names while a legacy name exists (that name was not read): the marks stay
/// and the refusal says to unlock again, not to remove a key.
#[test]
fn off_with_a_full_record_and_an_unread_old_name_says_to_unlock_again() {
    let d = tempfile::tempdir().unwrap();
    let (cur, old) = (Arc::new(MemoryKeyStore::new()), Arc::new(MemoryKeyStore::new()));
    let ks = MigratingKeyStore::new(cur.clone(), old.clone());
    let mut v = store_vault(d.path(), &*cur);
    cur.fail_delete(true);
    assert!(matches!(on(&mut v, &ks).unwrap(), Switched::Done(Leftover::Kept(_))));
    cur.fail_delete(false);
    test_hooks::fail_commit(true);
    assert!(off(&mut v, &ks).is_err());
    let before = vault_bytes(d.path());
    let Err(VaultFileError::Refused(why)) = off(&mut v, &ks) else { panic!("not refused") };
    assert!(!why.contains("remove the old key"), "{why}");
    assert!(why.contains("Unlock"), "{why}");
    assert!(vault_bytes(d.path()) == before, "nothing written");
    // An Unlock's settle clears the record; then "off" works.
    drop(v);
    let mut v = open_pass(d.path()).unwrap();
    assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::Removed);
    assert!(matches!(off(&mut v, &ks).unwrap(), Switched::Done(_)));
}

/// A store whose `store` keeps another valid key than it was given.
#[derive(Default)]
struct Substituting(MemoryKeyStore);

impl KeyStore for Substituting {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        self.0.load()
    }
    fn store(&self, _: &[u8]) -> Result<(), KeyStoreError> {
        self.0.store(FOREIGN)
    }
    fn delete(&self) -> Result<bool, KeyStoreError> {
        self.0.delete()
    }
}

/// A read-back that is a valid vault key other than K2 is not this switch's garbled
/// write: it is left alone and reported as foreign.
#[test]
fn off_never_deletes_a_valid_key_it_did_not_write() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let w = was(&v);
    let ks = Substituting::default();
    assert!(matches!(off(&mut v, &ks), Err(VaultFileError::ForeignItem { legacy: false })));
    assert!(holds(&ks.0, FOREIGN), "kept byte for byte");
    refused_and_clean(d.path(), &mut v, &w, "substituted");
}

/// A commit error with a pending file present although `vault.bin` is already the new
/// key-store file: no undo (it would leave neither means); the read-back finishes.
#[test]
fn off_a_commit_error_with_the_new_file_in_place_deletes_nothing() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let w = was(&v);
    let ks = MemoryKeyStore::new();
    test_hooks::commit_recreates_pending(true);
    assert_eq!(off(&mut v, &ks).unwrap(), Switched::Done(Leftover::None));
    assert!(ks.raw().is_some(), "K2 kept");
    drop(v);
    intact(&open_store(d.path(), &ks).unwrap(), &w);
}

// ---------------------------------------------------------------------------------------
// lost writes, recovery, Start Over, the load rule "Crash, kill,
// power loss")

const TODAY: &str = "2026-12-06";

fn recover(dir: &Path, ks: &dyn KeyStore) -> Result<VaultFile, VaultFileError> {
    VaultFile::recover_with_passphrase(dir, &pass(), ks, TODAY, &|_, _, _, _| true).map(|r| r.vault) // Recovery now says which copy it took // (the new floor parameter; no floor here)
}

/// Every file of `dir` with its bytes.
fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>)> {
    files(dir).into_iter().filter(|f| f != LOCK_FILE).map(|f| { let b = std::fs::read(dir.join(&f)).unwrap(); (f, b) }).collect()
}

/// "On" whose commit was lost: `vault.bin` kind 1 (old bytes), `vault.bin.rekey` kind 2, the
/// store empty (its delete reached the disk).
fn on_lost_commit(dir: &Path) -> (MemoryKeyStore, Was) {
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(dir, &ks);
    let w = was(&v);
    test_hooks::stop_at(Some(Stop::OnVerified));
    stopped(on(&mut v, &ks));
    drop(v);
    ks.delete().unwrap();
    (ks, w)
}

#[test]
fn on_lost_commit_is_recovered_with_the_passphrase() {
    let d = tempfile::tempdir().unwrap();
    let (ks, w) = on_lost_commit(d.path());
    let old = vault_bytes(d.path());
    assert!(matches!(open_store(d.path(), &ks), Err(VaultFileError::NoKey)));
    assert!(VaultFile::unfinished(d.path()).unwrap().pending_passphrase);
    let v = recover(d.path(), &ks).unwrap();
    assert_eq!(v.kind(), KeyKind::Passphrase);
    intact(&v, &w);
    drop(v);
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.bin.damaged-2026-12-06", "vault.lock"]);
    assert!(std::fs::read(d.path().join("vault.bin.damaged-2026-12-06")).unwrap() == old, "the old file moved aside, byte for byte");
    intact(&open_pass(d.path()).unwrap(), &w);
}

#[test]
fn a_vault_bin_lost_inside_the_replace_is_recovered() {
    let d = tempfile::tempdir().unwrap();
    let (ks, w) = on_lost_commit(d.path());
    std::fs::remove_file(d.path().join(VAULT_FILE)).unwrap();
    assert_eq!(VaultFile::probe(d.path()).unwrap(), None);
    assert!(VaultFile::unfinished(d.path()).unwrap().pending_passphrase);
    assert!(matches!(VaultFile::create(d.path(), NewKey::KeyStore(&ks)), Err(VaultFileError::Refused(_))));
    let v = recover(d.path(), &ks).unwrap();
    intact(&v, &w);
    drop(v);
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"]);
}

#[test]
fn off_lost_store_write_is_recovered_from_the_kept_file() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let w = was(&v);
    let ks = MemoryKeyStore::new();
    off(&mut v, &ks).unwrap();
    // A key saved after the switch, in the run whose store write is then lost.
    v.apply(vec![Change::Set { id: SecretId::parse("mcp:later").unwrap(), value: sv("sk-zq7canary-later-0123456789"), keep_previous: false, changed: "2026-12-06".into() }]).unwrap();
    drop(v);
    ks.delete().unwrap();
    assert!(matches!(open_store(d.path(), &ks), Err(VaultFileError::NoKey)));
    assert!(VaultFile::unfinished(d.path()).unwrap().kept);
    let v = recover(d.path(), &ks).unwrap();
    assert_eq!(v.kind(), KeyKind::Passphrase);
    intact(&v, &w);
    assert!(v.get(&SecretId::parse("mcp:later").unwrap()).is_none(), "a key saved after the switch is lost (stated in 5.6)");
    drop(v);
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.bin.damaged-2026-12-06", "vault.lock"]);
}

#[test]
fn off_lost_commit_leaves_the_passphrase_vault() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let w = was(&v);
    let ks = MemoryKeyStore::new();
    test_hooks::stop_at(Some(Stop::OffVerified));
    stopped(off(&mut v, &ks));
    drop(v);
    let k2 = ks.raw().unwrap();
    assert!(VaultFile::clear_pending_beside_passphrase(d.path()).unwrap());
    assert!(!d.path().join(PENDING_REKEY_FILE).exists());
    assert_eq!(VaultFile::check_key_item(d.path(), &k2), KeyCheck::DoesNotOpen, "K2 opens nothing");
    let mut v = open_pass(d.path()).unwrap();
    intact(&v, &w);
    assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::Removed);
    assert!(ks.raw().is_none());
}

#[test]
fn recovery_with_a_wrong_passphrase_moves_nothing() {
    let d = tempfile::tempdir().unwrap();
    let (ks, _) = on_lost_commit(d.path());
    let before = snapshot(d.path());
    assert!(matches!(VaultFile::recover_with_passphrase(d.path(), &sv(PASS2), &ks, TODAY, &|_, _, _, _| true).map(|r| r.vault), Err(VaultFileError::WrongKey))); // Recovery now says which copy it took // (the new floor parameter; no floor here)
    assert!(snapshot(d.path()) == before, "every file byte-equal");
}

#[test]
fn recovery_is_refused_beside_a_passphrase_vault() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let ks = MemoryKeyStore::new();
    test_hooks::stop_at(Some(Stop::OffKept));
    stopped(off(&mut v, &ks));
    drop(v);
    let before = snapshot(d.path());
    assert!(matches!(recover(d.path(), &ks), Err(VaultFileError::Refused(_))));
    assert!(snapshot(d.path()) == before);
}

#[test]
fn recovery_never_uses_a_key_store_pending_file() {
    // A key-store vault whose rotation stopped after the store got the new key, then the
    // store lost it: a kind-1 vault.bin and a kind-1 pending file only.
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    let old = vault_bytes(d.path());
    v.rekey(NewKey::KeyStore(&ks)).unwrap();
    drop(v);
    std::fs::rename(d.path().join(VAULT_FILE), d.path().join(PENDING_REKEY_FILE)).unwrap();
    std::fs::write(d.path().join(VAULT_FILE), &old).unwrap();
    ks.delete().unwrap();
    let before = snapshot(d.path());
    assert!(matches!(recover(d.path(), &ks), Err(VaultFileError::WrongKey)));
    assert!(snapshot(d.path()) == before, "nothing moved");
}

/// A kind-2 pending file beside a kind-1 vault.bin that the store opens (a crash in "on"
/// before the commit) is never promoted by recovery; the store's open removes it.
#[test]
fn recovery_never_promotes_a_pending_file_when_the_store_opens_the_vault() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    let w = was(&v);
    test_hooks::stop_at(Some(Stop::OnVerified));
    stopped(on(&mut v, &ks));
    drop(v);
    let before = snapshot(d.path());
    assert!(matches!(recover(d.path(), &ks), Err(VaultFileError::Refused(_))));
    assert!(snapshot(d.path()) == before, "nothing moved");
    intact(&open_store(d.path(), &ks).unwrap(), &w);
    assert!(!d.path().join(PENDING_REKEY_FILE).exists(), "the store's open removed it");
}

/// Recovery derives no key with settings heavier than a new vault's (a planted file cannot
/// make Argon2 run long under the lock).
#[test]
fn recovery_never_derives_with_settings_above_the_default() {
    let d = tempfile::tempdir().unwrap();
    let (ks, _) = on_lost_commit(d.path());
    let p = d.path().join(PENDING_REKEY_FILE);
    let mut b = std::fs::read(&p).unwrap();
    // m_kib (little endian, after magic, version, kind and the 16-byte salt) = 2 GiB / 1 KiB... capped at the read maximum 1 GiB.
    b[22..26].copy_from_slice(&(1024u32 * 1024).to_le_bytes());
    std::fs::write(&p, &b).unwrap();
    let before = snapshot(d.path());
    let n = test_hooks::derivations();
    assert!(matches!(recover(d.path(), &ks), Err(VaultFileError::WrongKey)));
    assert_eq!(test_hooks::derivations(), n, "no derivation");
    assert!(snapshot(d.path()) == before);
}

#[test]
fn the_load_rule_reads_the_header_again_under_the_lock() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let ks = MemoryKeyStore::new();
    test_hooks::stop_at(Some(Stop::OffVerified));
    stopped(off(&mut v, &ks));
    drop(v);
    // Under the lock the header reads kind 1: "off" finished elsewhere meanwhile.
    let dir = d.path().to_path_buf();
    test_hooks::after_lock(Some(Box::new(move || {
        let pending = std::fs::read(dir.join(PENDING_REKEY_FILE)).unwrap();
        std::fs::write(dir.join(VAULT_FILE), pending).unwrap();
    })));
    assert!(!VaultFile::clear_pending_beside_passphrase(d.path()).unwrap());
    assert!(d.path().join(PENDING_REKEY_FILE).exists(), "not removed");
}

#[test]
fn the_load_rule_needs_no_key_and_no_store() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let ks = MemoryKeyStore::new();
    test_hooks::stop_at(Some(Stop::OffPending));
    stopped(off(&mut v, &ks));
    drop(v);
    let (loads, n) = (ks.loads(), test_hooks::derivations());
    assert!(VaultFile::clear_pending_beside_passphrase(d.path()).unwrap());
    assert_eq!(ks.loads(), loads, "no store read");
    assert_eq!(test_hooks::derivations(), n, "no key");
    // An open from the store (which fails with WrongKind) applies the rule too.
    let mut v = pass_vault_at(d.path());
    test_hooks::stop_at(Some(Stop::OffPending));
    stopped(off(&mut v, &ks));
    drop(v);
    assert!(matches!(open_store(d.path(), &ks), Err(VaultFileError::WrongKind)));
    assert!(!d.path().join(PENDING_REKEY_FILE).exists(), "the store's open removed it");
}

/// The passphrase vault of `dir` opened again.
fn pass_vault_at(dir: &Path) -> VaultFile {
    open_pass(dir).unwrap()
}

#[test]
fn the_load_rule_leaves_a_pending_file_beside_a_key_store_vault() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    let old = vault_bytes(d.path());
    v.rekey(NewKey::KeyStore(&ks)).unwrap();
    drop(v);
    std::fs::rename(d.path().join(VAULT_FILE), d.path().join(PENDING_REKEY_FILE)).unwrap();
    std::fs::write(d.path().join(VAULT_FILE), &old).unwrap();
    assert!(!VaultFile::clear_pending_beside_passphrase(d.path()).unwrap());
    assert!(d.path().join(PENDING_REKEY_FILE).exists());
    let v = open_store(d.path(), &ks).unwrap();
    assert_eq!(v.get(&id()).unwrap().expose(), SECRET, "the rotation is finished by the open");
    assert!(!d.path().join(PENDING_REKEY_FILE).exists());
}

#[test]
fn start_over_moves_the_pending_and_the_kept_file_aside() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let ks = MemoryKeyStore::new();
    test_hooks::stop_at(Some(Stop::OffPending));
    stopped(off(&mut v, &ks));
    drop(v);
    let before = snapshot(d.path());
    let moved = VaultFile::start_new(d.path(), TODAY).unwrap();
    assert_eq!(moved.file_name().unwrap(), "vault.bin.damaged-2026-12-06");
    let after = snapshot(d.path());
    assert_eq!(after.iter().map(|(f, _)| f.as_str()).collect::<Vec<_>>(), vec!["vault.bin.damaged-2026-12-06", "vault.bin.passphrase-kept.damaged-2026-12-06", "vault.bin.rekey.damaged-2026-12-06"]);
    for ((_, a), (_, b)) in before.iter().zip(&after) {
        assert!(a == b, "byte-equal");
    }
    // A second Start Over the same day adds the counter to each.
    let mut v = pass_vault(d.path());
    test_hooks::stop_at(Some(Stop::OffPending));
    stopped(off(&mut v, &ks));
    drop(v);
    VaultFile::start_new(d.path(), TODAY).unwrap();
    for f in ["vault.bin.damaged-2026-12-06-2", "vault.bin.passphrase-kept.damaged-2026-12-06-2", "vault.bin.rekey.damaged-2026-12-06-2"] {
        assert!(d.path().join(f).exists(), "{f}");
    }
}

#[test]
fn start_over_works_when_only_a_pending_file_is_there() {
    let d = tempfile::tempdir().unwrap();
    let (_, _) = on_lost_commit(d.path());
    std::fs::remove_file(d.path().join(VAULT_FILE)).unwrap();
    let pending = std::fs::read(d.path().join(PENDING_REKEY_FILE)).unwrap();
    let moved = VaultFile::start_new(d.path(), TODAY).unwrap();
    assert_eq!(moved.file_name().unwrap(), "vault.bin.rekey.damaged-2026-12-06");
    assert!(std::fs::read(&moved).unwrap() == pending);
    assert_eq!(files(d.path()), vec!["vault.bin.rekey.damaged-2026-12-06", "vault.lock"]);
}

const UNFINISHED: &str = "An unfinished change of the vault's protection is in the vault folder. Unlock with your passphrase to finish it, or choose Start Over.";

#[test]
fn no_new_vault_while_a_passphrase_pending_or_kept_file_is_there() {
    for case in ["pending", "kept"] {
        let d = tempfile::tempdir().unwrap();
        if case == "pending" {
            on_lost_commit(d.path());
        } else {
            let mut v = pass_vault(d.path());
            off(&mut v, &MemoryKeyStore::new()).unwrap();
        }
        std::fs::remove_file(d.path().join(VAULT_FILE)).unwrap();
        let before = snapshot(d.path());
        let ks = MemoryKeyStore::new();
        for r in [VaultFile::create(d.path(), NewKey::KeyStore(&ks)), VaultFile::create(d.path(), NewKey::Passphrase(&pass(), fast()))] {
            assert!(matches!(&r, Err(VaultFileError::Refused(s)) if s == UNFINISHED), "{case}: {r:?}");
        }
        assert!(ks.raw().is_none(), "{case}: no key stored");
        assert!(snapshot(d.path()) == before, "{case}");
    }
}

#[test]
fn a_passphrase_open_removes_a_stale_kept_file() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let ks = MemoryKeyStore::new();
    test_hooks::stop_at(Some(Stop::OffKept));
    stopped(off(&mut v, &ks));
    drop(v);
    assert!(d.path().join(KEPT_PASSPHRASE_FILE).exists());
    open_pass(d.path()).unwrap();
    assert!(!d.path().join(KEPT_PASSPHRASE_FILE).exists());
}

/// A kept file that is not this vault's older copy (another vault's, or newer) stays.
#[test]
fn a_passphrase_open_keeps_a_kept_file_that_is_not_stale() {
    let d = tempfile::tempdir().unwrap();
    drop(pass_vault(d.path()));
    let e = tempfile::tempdir().unwrap();
    drop(pass_vault(e.path()));
    std::fs::copy(e.path().join(VAULT_FILE), d.path().join(KEPT_PASSPHRASE_FILE)).unwrap();
    open_pass(d.path()).unwrap();
    assert!(d.path().join(KEPT_PASSPHRASE_FILE).exists(), "another vault's file is kept");
}

#[test]
fn drop_kept_removes_only_the_kept_file() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let ks = MemoryKeyStore::new();
    off(&mut v, &ks).unwrap();
    drop(v);
    std::fs::write(d.path().join(".vault.bin.tmp-9-ff"), vault_like()).unwrap();
    assert!(VaultFile::drop_kept(d.path()).unwrap());
    assert_eq!(files(d.path()), vec![".vault.bin.tmp-9-ff", "vault.bin", "vault.lock"]);
    assert!(!VaultFile::drop_kept(d.path()).unwrap(), "nothing more");
    open_store(d.path(), &ks).unwrap();
}

/// A settle never deletes a marked item that opens another vault's file kept in the
/// folder (a vault moved aside); an older copy of this same vault does not count.
#[test]
fn settle_never_deletes_the_key_of_another_vault_moved_aside() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let e = tempfile::tempdir().unwrap();
    drop(store_vault(e.path(), &ks));
    let x = ks.raw().unwrap();
    std::fs::copy(e.path().join(VAULT_FILE), d.path().join("vault.bin.damaged-2026-12-01")).unwrap();
    let mut v = pass_vault(d.path());
    test_hooks::set_mark(&mut v, &[&x]).unwrap();
    assert!(matches!(v.settle_leftover(&ks).unwrap(), Leftover::Kept(_)));
    assert!(holds(&ks, &x), "the moved-aside vault's key is kept");
    assert!(v.has_leftover());
    // An older copy of the same vault under K: "on" still removes K.
    let f = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(f.path(), &ks);
    std::fs::copy(f.path().join(VAULT_FILE), f.path().join("vault.bin.damaged-2026-12-01")).unwrap();
    assert_eq!(on(&mut v, &ks).unwrap(), Switched::Done(Leftover::Removed));
    assert!(ks.raw().is_none());
}

/// In recovery: the kept file of an "off" whose vault the user moved aside is recovered,
/// and the store key that opens the moved-aside vault is never deleted by the settle after.
#[test]
fn recovery_never_leads_to_deleting_the_key_of_a_vault_moved_aside() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let ks = MemoryKeyStore::new();
    off(&mut v, &ks).unwrap();
    drop(v);
    let k2 = ks.raw().unwrap();
    // The user moves the key-store vault aside (another folder) and its key stays in the store.
    let aside = tempfile::tempdir().unwrap();
    std::fs::rename(d.path().join(VAULT_FILE), aside.path().join(VAULT_FILE)).unwrap();
    let mut v = recover(d.path(), &ks).unwrap();
    assert_eq!(v.kind(), KeyKind::Passphrase);
    assert_eq!(v.settle_leftover(&ks).unwrap(), Leftover::None, "the kept copy records no store key (N3)");
    assert!(holds(&ks, &k2), "the key of the vault moved aside is kept");
    open_store(aside.path(), &ks).unwrap();
}

/// Every state a crash or a lost write can leave, and what each entry point does there
/// (the table of protect.rs's module docs).
#[test]
fn every_state_and_what_each_entry_point_does() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Open {
        Opens,
        NoKey,
        WrongKind,
        NoFile,
    }
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Rec {
        Recovers,
        WrongKey,
        Refused,
    }
    struct Row {
        name: &'static str,
        build: fn(&Path) -> MemoryKeyStore,
        store: Open,
        passphrase: Open,
        load_rule: bool,
        unfinished: (bool, bool, bool),
        recover: Rec,
    }
    fn plain(dir: &Path) -> MemoryKeyStore {
        drop(pass_vault(dir));
        MemoryKeyStore::new()
    }
    fn store_only(dir: &Path) -> MemoryKeyStore {
        let ks = MemoryKeyStore::new();
        drop(store_vault(dir, &ks));
        ks
    }
    fn on_before_commit(dir: &Path) -> MemoryKeyStore {
        let ks = MemoryKeyStore::new();
        let mut v = store_vault(dir, &ks);
        test_hooks::stop_at(Some(Stop::OnVerified));
        let _ = on(&mut v, &ks);
        ks
    }
    fn on_lost(dir: &Path) -> MemoryKeyStore {
        on_lost_commit(dir).0
    }
    fn off_before_commit(dir: &Path) -> MemoryKeyStore {
        let ks = MemoryKeyStore::new();
        let mut v = pass_vault(dir);
        test_hooks::stop_at(Some(Stop::OffVerified));
        let _ = off(&mut v, &ks);
        ks
    }
    fn off_done(dir: &Path) -> MemoryKeyStore {
        let ks = MemoryKeyStore::new();
        off(&mut pass_vault(dir), &ks).unwrap();
        ks
    }
    fn off_lost_store(dir: &Path) -> MemoryKeyStore {
        let ks = off_done(dir);
        ks.delete().unwrap();
        ks
    }
    fn no_vault_pending(dir: &Path) -> MemoryKeyStore {
        let ks = on_lost(dir);
        std::fs::remove_file(dir.join(VAULT_FILE)).unwrap();
        ks
    }
    fn no_vault_kept(dir: &Path) -> MemoryKeyStore {
        let ks = off_lost_store(dir);
        std::fs::remove_file(dir.join(VAULT_FILE)).unwrap();
        ks
    }
    fn planted(dir: &Path) -> MemoryKeyStore {
        drop(pass_vault(dir));
        let e = tempfile::tempdir().unwrap();
        let ks = MemoryKeyStore::new();
        drop(VaultFile::create(e.path(), NewKey::KeyStore(&ks)).unwrap());
        std::fs::copy(e.path().join(VAULT_FILE), dir.join(PENDING_REKEY_FILE)).unwrap();
        ks
    }
    fn rotation(dir: &Path) -> MemoryKeyStore {
        let ks = MemoryKeyStore::new();
        let mut v = store_vault(dir, &ks);
        let old = std::fs::read(dir.join(VAULT_FILE)).unwrap();
        v.rekey(NewKey::KeyStore(&ks)).unwrap();
        drop(v);
        std::fs::rename(dir.join(VAULT_FILE), dir.join(PENDING_REKEY_FILE)).unwrap();
        std::fs::write(dir.join(VAULT_FILE), old).unwrap();
        ks
    }
    use Open::*;
    use Rec::*;
    let rows = [
        Row { name: "a passphrase vault", build: plain, store: WrongKind, passphrase: Opens, load_rule: false, unfinished: (false, false, false), recover: Refused },
        Row { name: "a key-store vault", build: store_only, store: Opens, passphrase: WrongKind, load_rule: false, unfinished: (false, false, false), recover: Refused },
        Row { name: "on: stopped before the commit", build: on_before_commit, store: Opens, passphrase: WrongKind, load_rule: false, unfinished: (true, false, false), recover: Refused },
        Row { name: "on: the commit lost", build: on_lost, store: NoKey, passphrase: WrongKind, load_rule: false, unfinished: (true, false, false), recover: Recovers },
        Row { name: "off: stopped before the commit", build: off_before_commit, store: WrongKind, passphrase: Opens, load_rule: true, unfinished: (false, true, true), recover: Refused },
        Row { name: "off: done", build: off_done, store: Opens, passphrase: WrongKind, load_rule: false, unfinished: (false, false, true), recover: Refused },
        Row { name: "off: the store write lost", build: off_lost_store, store: NoKey, passphrase: WrongKind, load_rule: false, unfinished: (false, false, true), recover: Recovers },
        Row { name: "no vault.bin, a passphrase pending file", build: no_vault_pending, store: NoFile, passphrase: NoFile, load_rule: false, unfinished: (true, false, false), recover: Recovers },
        Row { name: "no vault.bin, a kept file", build: no_vault_kept, store: NoFile, passphrase: NoFile, load_rule: false, unfinished: (false, false, true), recover: Recovers },
        Row { name: "a planted pending file and store item", build: planted, store: WrongKind, passphrase: Opens, load_rule: true, unfinished: (false, true, false), recover: Refused },
        Row { name: "a key rotation stopped after the store write", build: rotation, store: Opens, passphrase: WrongKind, load_rule: false, unfinished: (false, true, false), recover: Refused },
    ];
    let open_of = |r: Result<VaultFile, VaultFileError>| match r {
        Ok(_) => Opens,
        Err(VaultFileError::NoKey) => NoKey,
        Err(VaultFileError::WrongKind) => WrongKind,
        Err(VaultFileError::Refused(_)) => NoFile,
        Err(e) => panic!("{e:?}"),
    };
    for row in &rows {
        let n = row.name;
        let d = tempfile::tempdir().unwrap();
        let ks = (row.build)(d.path());
        let u = VaultFile::unfinished(d.path()).unwrap();
        assert_eq!((u.pending_passphrase, u.pending_key_store, u.kept), row.unfinished, "{n}: unfinished");
        assert_eq!(open_of(open_store(d.path(), &ks)), row.store, "{n}: the store's open");
        let d = tempfile::tempdir().unwrap();
        let ks = (row.build)(d.path());
        assert_eq!(open_of(open_pass(d.path())), row.passphrase, "{n}: the passphrase's open");
        let d = tempfile::tempdir().unwrap();
        (row.build)(d.path());
        assert_eq!(VaultFile::clear_pending_beside_passphrase(d.path()).unwrap(), row.load_rule, "{n}: the load rule");
        let d = tempfile::tempdir().unwrap();
        let ks2 = (row.build)(d.path());
        let r = match recover(d.path(), &ks2) {
            Ok(v) => {
                assert_eq!(v.kind(), KeyKind::Passphrase, "{n}");
                Recovers
            }
            Err(VaultFileError::WrongKey) => WrongKey,
            Err(VaultFileError::Refused(_)) => Refused,
            Err(e) => panic!("{n}: {e:?}"),
        };
        assert_eq!(r, row.recover, "{n}: recovery");
        let _ = ks;
    }
}

/// The load rule removes only a key-store pending file: a passphrase pending file beside a
/// passphrase vault may be the only copy that opens, and stays.
#[test]
fn the_load_rule_never_removes_a_passphrase_pending_file() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    test_hooks::stop_at(Some(Stop::OnVerified));
    stopped(on(&mut v, &ks));
    drop(v);
    let pending = std::fs::read(d.path().join(PENDING_REKEY_FILE)).unwrap();
    std::fs::write(d.path().join(VAULT_FILE), &pending).unwrap();
    assert!(!VaultFile::clear_pending_beside_passphrase(d.path()).unwrap());
    assert!(std::fs::read(d.path().join(PENDING_REKEY_FILE)).unwrap() == pending, "kept byte for byte");
}

// ---------------------------------------------------------------------------------------

/// A store that answers a read with an error may be what opens the kind-1 vault.bin:
/// recovery refuses and moves nothing.
#[test]
fn recovery_refuses_while_the_store_does_not_answer() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let ks = MemoryKeyStore::new();
    off(&mut v, &ks).unwrap();
    drop(v);
    let before = snapshot(d.path());
    ks.fail_load(true);
    assert!(matches!(recover(d.path(), &ks), Err(VaultFileError::KeyStore(_))));
    assert!(snapshot(d.path()) == before, "every file byte-equal");
}

/// The sequence: "off", a secret saved after it, one failed store read:
/// the healthy key-store vault stays, with the secret.
#[test]
fn recovery_never_replaces_a_healthy_key_store_vault_on_a_store_error() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let ks = MemoryKeyStore::new();
    off(&mut v, &ks).unwrap();
    let later = SecretId::parse("mcp:later").unwrap();
    v.apply(vec![Change::Set { id: later.clone(), value: sv("sk-zq7canary-later-0123456789"), keep_previous: false, changed: "2026-12-06".into() }]).unwrap();
    drop(v);
    ks.fail_load(true);
    assert!(recover(d.path(), &ks).is_err());
    ks.fail_load(false);
    assert_eq!(VaultFile::probe(d.path()).unwrap(), Some(KeyKind::KeyStore));
    assert_eq!(open_store(d.path(), &ks).unwrap().get(&later).unwrap().expose(), "sk-zq7canary-later-0123456789");
}

/// With nothing the store could open (no kind-1 vault.bin, no key-store pending
/// file), an erroring or absent store does not stop recovery.
#[test]
fn recovery_goes_on_when_nothing_here_could_open_with_the_store() {
    for case in ["erroring", "unavailable"] {
        let d = tempfile::tempdir().unwrap();
        let (_, w) = on_lost_commit(d.path());
        std::fs::remove_file(d.path().join(VAULT_FILE)).unwrap();
        let erroring = MemoryKeyStore::new();
        erroring.fail_load(true);
        let none = MemoryKeyStore::unavailable("no keyring (test)");
        let ks: &dyn KeyStore = if case == "erroring" { &erroring } else { &none };
        intact(&recover(d.path(), ks).unwrap(), &w);
    }
}

/// A lock that cannot be taken skips the open's cleanups; the passphrase still opens
/// the vault and the files wait for the next load.
#[cfg(unix)]
#[test]
fn a_passphrase_open_works_when_the_lock_cannot_be_taken() {
    let d = tempfile::tempdir().unwrap();
    let mut v = pass_vault(d.path());
    let w = was(&v);
    let ks = MemoryKeyStore::new();
    test_hooks::stop_at(Some(Stop::OffVerified));
    stopped(off(&mut v, &ks));
    drop(v);
    let lock = d.path().join(LOCK_FILE);
    std::fs::remove_file(&lock).unwrap();
    std::os::unix::fs::symlink(d.path().join("elsewhere"), &lock).unwrap();
    intact(&open_pass(d.path()).unwrap(), &w);
    assert!(d.path().join(PENDING_REKEY_FILE).exists() && d.path().join(KEPT_PASSPHRASE_FILE).exists(), "left for the next load");
    std::fs::remove_file(&lock).unwrap();
    open_pass(d.path()).unwrap();
    assert!(!d.path().join(PENDING_REKEY_FILE).exists() && !d.path().join(KEPT_PASSPHRASE_FILE).exists(), "the next load cleans up");
}

/// The check for other vaults' files reads at most a bounded number of files; more
/// than that keeps the item, with a true reason.
#[test]
fn settle_with_too_many_vault_files_to_check_keeps_the_item() {
    for (n, kept) in [(3, false), (65, true)] {
        let d = tempfile::tempdir().unwrap();
        let mut v = pass_vault(d.path());
        for i in 0..n {
            std::fs::write(d.path().join(format!("vault.bin.damaged-2026-01-01-{i}")), b"FRVT\x01\x01not a vault").unwrap();
        }
        let ks = MemoryKeyStore::new();
        ks.store(ITEM_A).unwrap();
        test_hooks::set_mark(&mut v, &[ITEM_A]).unwrap();
        let r = v.settle_leftover(&ks).unwrap();
        if kept {
            let Leftover::Kept(why) = r else { panic!("{n}: {r:?}") };
            assert!(why.contains("too many"), "{why}");
            assert!(holds(&ks, ITEM_A), "{n}: kept");
        } else {
            assert_eq!(r, Leftover::Removed, "{n}");
        }
    }
}

/// For the app: recovery says which copy it took, its generation, and where the vault.bin
/// it replaced went.
#[test]
fn recovery_says_which_copy_it_took() {
    let d = tempfile::tempdir().unwrap();
    let (ks, _) = on_lost_commit(d.path());
    let r = VaultFile::recover_with_passphrase(d.path(), &pass(), &ks, TODAY, &|_, _, _, _| true).unwrap(); // (the new floor parameter; no floor here)
    assert_eq!(r.from, RecoveredFrom::Pending);
    assert_eq!(r.generation, r.vault.generation());
    assert_eq!(r.moved_aside.as_deref(), Some(d.path().join("vault.bin.damaged-2026-12-06").as_path()));
    let e = tempfile::tempdir().unwrap();
    let mut v = pass_vault(e.path());
    let ks = MemoryKeyStore::new();
    off(&mut v, &ks).unwrap();
    drop(v);
    ks.delete().unwrap();
    let r = VaultFile::recover_with_passphrase(e.path(), &pass(), &ks, TODAY, &|_, _, _, _| true).unwrap(); // (the new floor parameter; no floor here)
    assert_eq!(r.from, RecoveredFrom::Kept);
}

// ---------------------------------------------------------------------------------------
// The Agent Mode members of the sealed copy

/// A copy with each of those members set: Vault in Agent Mode on, the recorded
/// bound of a previous key, a folder's switch and read grant (and the CA of `sealed()`).
fn full_sealed() -> Sealed {
    let mut s = sealed();
    s.agent_mode = true;
    s.prev_bounds.insert("github/zq7-env".into(), "https://zq7.example.test/api".into());
    // A grant's covered
    // list is a member of the copy too, so the fixture sets one.
    let covered = std::collections::BTreeMap::from([("/api/**".to_string(), std::collections::BTreeSet::from(["github/zq7-env".to_string()]))]);
    s.folders.insert("/home/zq7/project".into(), ferrum_vault::seal::FolderSeal { on: vec!["github".into()], covered, grants: vec!["/api/**".into()] });
    s
}

/// The handle's copy and the one decrypted from `vault.bin` are both `full_sealed()`.
fn full_copy_kept(v: &VaultFile, after: &str) {
    assert!(v.sealed() == Some(&full_sealed()), "the handle's copy after {after}");
    let on_disk = test_hooks::plaintext_on_disk(v);
    assert_eq!(on_disk["sealed"], serde_json::to_value(full_sealed()).unwrap(), "the copy in vault.bin after {after}");
    let s = v.sealed().unwrap();
    assert!(s.agent_mode, "Vault in Agent Mode after {after}");
    assert_eq!(s.prev_bounds.len(), 1, "the previous keys' bound after {after}");
    assert_eq!(s.folders["/home/zq7/project"].on, vec!["github".to_string()], "the switch after {after}");
    assert_eq!(s.folders["/home/zq7/project"].grants, vec!["/api/**".to_string()], "the read grant after {after}");
    assert_eq!(s.folders["/home/zq7/project"].covered["/api/**"].len(), 1, "the read grant's covered list after {after}");
}

/// Every path of this branch that re-encrypts or replaces `vault.bin` keeps those
/// members of the copy (`agent_mode`, `prev_bounds`) with the switches and grants: on, Change
/// Passphrase (`rekey`), off, recovery from the kept file and from the pending file, a rekey to
/// the store, and the file Start Over moves aside.
#[test]
fn the_agent_mode_sealed_members_survive_every_switch_recovery_and_rekey() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = store_vault(d.path(), &ks);
    v.set_sealed(full_sealed()).unwrap();
    full_copy_kept(&v, "the set");
    assert_eq!(on(&mut v, &ks).unwrap(), Switched::Done(Leftover::Removed));
    full_copy_kept(&v, "on");
    full_copy_kept(&open_pass(d.path()).unwrap(), "on, opened again");
    // Change Passphrase is a rekey; back to the first passphrase, which `off` uses.
    v.rekey(NewKey::Passphrase(&sv(PASS2), fast())).unwrap();
    full_copy_kept(&v, "a change of passphrase");
    v.rekey(NewKey::Passphrase(&pass(), fast())).unwrap();
    full_copy_kept(&v, "a second change of passphrase");
    assert_eq!(off(&mut v, &ks).unwrap(), Switched::Done(Leftover::None));
    full_copy_kept(&v, "off");
    drop(v);
    full_copy_kept(&open_store(d.path(), &ks).unwrap(), "off, opened from the store");
    // Off's store write lost: the kept file is recovered with the passphrase.
    ks.delete().unwrap();
    let v = recover(d.path(), &ks).unwrap();
    assert_eq!(v.kind(), KeyKind::Passphrase);
    full_copy_kept(&v, "recovery from the kept file");
    // A rekey from the passphrase to the store.
    let mut v = v;
    let ks2 = MemoryKeyStore::new();
    v.rekey(NewKey::KeyStore(&ks2)).unwrap();
    full_copy_kept(&v, "a rekey to the store");
    drop(v);
    full_copy_kept(&open_store(d.path(), &ks2).unwrap(), "a rekey to the store, opened again");
    // On's commit lost: the pending file is recovered with the passphrase.
    let e = tempfile::tempdir().unwrap();
    let ks3 = MemoryKeyStore::new();
    let mut v = store_vault(e.path(), &ks3);
    v.set_sealed(full_sealed()).unwrap();
    test_hooks::stop_at(Some(Stop::OnVerified));
    stopped(on(&mut v, &ks3));
    drop(v);
    ks3.delete().unwrap();
    let v = recover(e.path(), &ks3).unwrap();
    full_copy_kept(&v, "recovery from the pending file");
    drop(v);
    // Start Over moves the file aside byte for byte: it still opens with the copy in it.
    let moved = VaultFile::start_new(e.path(), TODAY).unwrap();
    let f = tempfile::tempdir().unwrap();
    std::fs::copy(&moved, f.path().join(VAULT_FILE)).unwrap();
    full_copy_kept(&open_pass(f.path()).unwrap(), "Start Over (the file moved aside)");
}

// ---------------------------------------------------------------------------------------
// the hostile list

/// A passphrase vault whose header is made
/// to say the store's form is opened by no store value, not even the key the passphrase derives
/// from that header's salt (what a converter without the passphrase cannot have, given here to
/// show the header is the cipher's associated data); nothing is written, nothing deleted, and
/// the passphrase no longer opens the changed file either (fail closed). Both shapes: the kind
/// byte alone flipped, and the header rewritten as a key-store header over the same nonce and
/// ciphertext. Mutation "the header is not associated data" (seal and unseal with an
/// empty AAD): the rewritten file opens with the derived key.
#[test]
fn a_header_with_the_kind_byte_flipped_fails_closed() {
    use base64::Engine as _;
    let d = tempfile::tempdir().unwrap();
    let w = was(&pass_vault(d.path()));
    let bytes = vault_bytes(d.path());
    assert_eq!((&bytes[..4], bytes[5]), (&b"FRVT"[..], 2), "a passphrase header");
    // the key the passphrase derives from the header's salt and parameters (4 + 1 + 1 + 16 + 12)
    let u = |i: usize| u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
    let params = argon2::Params::new(u(22), u(26), u(30), Some(32)).unwrap();
    let mut key = Zeroizing::new([0u8; 32]);
    argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params).hash_password_into(PASS.as_bytes(), &bytes[6..22], &mut key[..]).unwrap();
    let derived = base64::engine::general_purpose::STANDARD.encode(&key[..]).into_bytes();
    let mut flipped = bytes.clone();
    flipped[5] = 1;
    let rewritten = [&bytes[..5], &[1u8][..], &bytes[34..]].concat();
    for (name, file) in [("the byte flipped", flipped), ("the header rewritten", rewritten)] {
        std::fs::write(d.path().join(VAULT_FILE), &file).unwrap();
        assert_eq!(VaultFile::probe(d.path()).unwrap(), Some(KeyKind::KeyStore), "{name}: the header says the store's form");
        let before = files(d.path());
        for value in [&derived[..], ITEM_A, FOREIGN] {
            let ks = MemoryKeyStore::new();
            ks.store(value).unwrap();
            let r = open_store(d.path(), &ks);
            assert!(r.is_err(), "{name}: a store value opened the changed file");
            assert!(vault_bytes(d.path()) == file, "{name}: nothing written");
            assert!(holds(&ks, value), "{name}: nothing deleted");
            assert_eq!(files(d.path()), before, "{name}: no file made or moved");
        }
        assert!(open_pass(d.path()).is_err(), "{name}: the passphrase does not open a file that says the store's form");
        assert!(VaultFile::recover_with_passphrase(d.path(), &pass(), &MemoryKeyStore::new(), TODAY, &|_, _, _, _| true).is_err(), "{name}: nothing to recover from");
        assert!(vault_bytes(d.path()) == file, "{name}: recovery wrote nothing");
    }
    // the header put back: the passphrase opens the vault as it was
    std::fs::write(d.path().join(VAULT_FILE), &bytes).unwrap();
    intact(&open_pass(d.path()).unwrap(), &w);
}

/// A store that fails the first call of one kind (`load`, `store` or `delete`), then works.
struct FailsOnce<'a> {
    inner: &'a MemoryKeyStore,
    which: &'static str,
    fired: AtomicBool,
}

impl FailsOnce<'_> {
    fn fails(&self, call: &str) -> Result<(), KeyStoreError> {
        if call == self.which && !self.fired.swap(true, Ordering::SeqCst) {
            return Err(KeyStoreError::Failed(format!("the {call} failed once (test)")));
        }
        Ok(())
    }
}

impl KeyStore for FailsOnce<'_> {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, KeyStoreError> {
        self.fails("load")?;
        self.inner.load()
    }
    fn store(&self, value: &[u8]) -> Result<(), KeyStoreError> {
        self.fails("store")?;
        self.inner.store(value)
    }
    fn delete(&self) -> Result<bool, KeyStoreError> {
        self.fails("delete")?;
        self.inner.delete()
    }
}

/// What a new start does for the user: the form the header says, opened by its means (a
/// passphrase vault then settles its mark); a vault that does not open, or is not there, beside a
/// passphrase file of an unfinished change: the recovery link with the passphrase.
fn restart(dir: &Path, ks: &dyn KeyStore) -> Result<VaultFile, VaultFileError> {
    let unfinished = || VaultFile::unfinished(dir).map(|u| u.pending_passphrase || u.kept).unwrap_or(false);
    match VaultFile::probe(dir)? {
        Some(KeyKind::KeyStore) => match open_store(dir, ks) {
            Err(_) if unfinished() => recover(dir, ks),
            r => r,
        },
        Some(KeyKind::Passphrase) => {
            let mut v = open_pass(dir)?;
            v.settle_leftover(ks)?;
            Ok(v)
        }
        None => recover(dir, ks),
    }
}

/// Every state a crash (each stop point) or a lost write leaves, then a restart whose first store
/// read, store write or store delete fails once (and, on Unix, one whose folder takes no write):
/// whatever that restart did, afterwards exactly one means opens the vault, or neither and the
/// recovery link does, and the vault is intact.
#[test]
fn every_stop_point_then_every_fault_at_the_restart() {
    type Made = (tempfile::TempDir, MemoryKeyStore, Was);
    let stop_on = |stop: Stop| -> Made {
        let d = tempfile::tempdir().unwrap();
        let ks = MemoryKeyStore::new();
        let mut v = store_vault(d.path(), &ks);
        let w = was(&v);
        test_hooks::stop_at(Some(stop));
        stopped(on(&mut v, &ks));
        (d, ks, w)
    };
    let stop_off = |stop: Stop| -> Made {
        let d = tempfile::tempdir().unwrap();
        let ks = MemoryKeyStore::new();
        let mut v = pass_vault(d.path());
        let w = was(&v);
        test_hooks::stop_at(Some(stop));
        stopped(off(&mut v, &ks));
        (d, ks, w)
    };
    let mut states: Vec<(String, Box<dyn Fn() -> Made>)> = Vec::new();
    for s in [Stop::OnPending, Stop::OnVerified, Stop::OnCommitted, Stop::OnReadBack, Stop::OnDeleted] {
        states.push((format!("{s:?}"), Box::new(move || stop_on(s))));
    }
    for s in [Stop::OffMarked, Stop::OffKept, Stop::OffPending, Stop::OffStored, Stop::OffVerified, Stop::OffCommitted] {
        states.push((format!("{s:?}"), Box::new(move || stop_off(s))));
    }
    // the four lost-write states of the switch
    states.push((
        "on: the commit lost".into(),
        Box::new(|| {
            let d = tempfile::tempdir().unwrap();
            let (ks, w) = on_lost_commit(d.path());
            (d, ks, w)
        }),
    ));
    states.push((
        "on: vault.bin lost inside the replace".into(),
        Box::new(|| {
            let d = tempfile::tempdir().unwrap();
            let (ks, w) = on_lost_commit(d.path());
            std::fs::remove_file(d.path().join(VAULT_FILE)).unwrap();
            (d, ks, w)
        }),
    ));
    states.push((
        "off: the store write lost".into(),
        Box::new(|| {
            let d = tempfile::tempdir().unwrap();
            let ks = MemoryKeyStore::new();
            let mut v = pass_vault(d.path());
            let w = was(&v);
            off(&mut v, &ks).unwrap();
            drop(v);
            ks.delete().unwrap();
            (d, ks, w)
        }),
    ));
    states.push(("off: the commit lost".into(), Box::new(move || stop_off(Stop::OffVerified))));
    let mut faults = vec!["load", "store", "delete"];
    if cfg!(unix) {
        faults.push("folder");
    }
    for (name, make) in &states {
        for fault in &faults {
            let case = format!("{name}, the restart's {fault} failing once");
            let (d, ks, w) = make();
            let dir = d.path();
            let first = if *fault == "folder" {
                read_only(dir, true);
                let r = restart(dir, &ks);
                read_only(dir, false);
                r
            } else {
                restart(dir, &FailsOnce { inner: &ks, which: fault, fired: AtomicBool::new(false) })
            };
            if let Ok(v) = &first {
                intact(v, &w);
            }
            drop(first);
            // afterwards: exactly one means, or the recovery link; intact
            let by_store = open_store(dir, &ks);
            let by_pass = open_pass(dir);
            match (by_store, by_pass) {
                (Ok(_), Ok(_)) => panic!("{case}: both means open the vault"),
                (Ok(v), Err(_)) | (Err(_), Ok(v)) => intact(&v, &w),
                (Err(_), Err(_)) => {
                    let u = VaultFile::unfinished(dir).unwrap();
                    assert!(u.pending_passphrase || u.kept, "{case}: neither means opens it and there is nothing to recover: {:?}", files(dir));
                    let v = recover(dir, &ks).unwrap_or_else(|e| panic!("{case}: the recovery link: {e}"));
                    intact(&v, &w);
                }
            }
        }
    }
}

/// The vault folder takes no new file (`on`) or does again (Unix permissions).
fn read_only(dir: &Path, on: bool) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(if on { 0o500 } else { 0o700 })).unwrap();
    }
    #[cfg(not(unix))]
    let _ = (dir, on);
}
