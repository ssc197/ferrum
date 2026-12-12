//! 5.7 Windows Hello (`key_kind` 3) at the vault-file level, with the fake user key
//! (`FakeUserKey`: HMAC under a per-credential key, so the same credential signs a challenge the
//! same each time). Turning it on from the store, from a passphrase and again; turning it off to a
//! passphrase and to the store; the recovery key; a lost credential; a changed header; a stop at
//! each step leaves exactly one way in. In-memory key stores and temporary directories only.
//! Values are compared with `assert!(a == b, ..)`: a failure never prints a key.

use std::path::Path;

use ferrum_vault::engine::FakeClock;
use ferrum_vault::keystore::{KeyStore, MemoryKeyStore};
use ferrum_vault::recovery::RecoveryKey;
use ferrum_vault::secret::{SecretId, SecretSource, SecretValue};
use ferrum_vault::user_key::{FakeUserKey, Hardware, UserKeyError};
use ferrum_vault::vault_file::test_hooks::Stop;
use ferrum_vault::vault_file::*;

const PASS: &str = "zq7canary horse battery staple";
const PASS2: &str = "zq7canary second passphrase 26";
const SECRET: &str = "sk-zq7canary-1-0123456789";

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

fn store_vault(dir: &Path, ks: &dyn KeyStore) -> VaultFile {
    let mut v = VaultFile::create(dir, NewKey::KeyStore(ks)).unwrap();
    v.apply(vec![Change::Set { id: id(), value: sv(SECRET), keep_previous: false, changed: "2026-12-12".into() }]).unwrap();
    v
}

fn passphrase_vault(dir: &Path) -> VaultFile {
    let mut v = VaultFile::create(dir, NewKey::Passphrase(&sv(PASS), fast())).unwrap();
    v.apply(vec![Change::Set { id: id(), value: sv(SECRET), keep_previous: false, changed: "2026-12-12".into() }]).unwrap();
    v
}

fn holds_secret(v: &VaultFile) -> bool {
    v.get(&id()).is_some_and(|s| s.expose() == SECRET)
}

fn stopped(r: Result<Switched, VaultFileError>) {
    assert!(matches!(&r, Err(VaultFileError::Refused(s)) if s == "stopped by the test"), "stopped: {r:?}");
}

/// A key-store vault turned to Windows Hello: (dir, store, user key, recovery key).
fn hello_vault() -> (tempfile::TempDir, MemoryKeyStore, FakeUserKey, RecoveryKey) {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let uk = FakeUserKey::new();
    let rk = RecoveryKey::generate().unwrap();
    let mut v = store_vault(d.path(), &ks);
    assert_eq!(v.require_user_key(&uk, &rk, None, &ks, &FakeClock::new()).unwrap(), Switched::Done(Leftover::Removed));
    (d, ks, uk, rk)
}

#[test]
fn on_from_the_store_keeps_the_secrets_and_removes_the_old_item() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let uk = FakeUserKey::new();
    let rk = RecoveryKey::generate().unwrap();
    let mut v = store_vault(d.path(), &ks);
    let generation = v.generation();
    assert_eq!(v.require_user_key(&uk, &rk, None, &ks, &FakeClock::new()).unwrap(), Switched::Done(Leftover::Removed));
    assert_eq!(v.kind(), KeyKind::UserKey);
    assert_eq!(v.user_key_hardware(), Some(Hardware::Tpm));
    assert!(holds_secret(&v));
    assert!(v.generation() > generation);
    assert!(ks.raw().is_none(), "the old store item is gone");
    assert!(!v.has_leftover());
    assert_eq!(uk.credentials(), 1);
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"]);
    // The handle still writes.
    v.apply(vec![Change::ForgetPrevious(id())]).unwrap();
    drop(v);
    assert_eq!(VaultFile::probe(d.path()).unwrap(), Some(KeyKind::UserKey));
    assert_eq!(VaultFile::probe_user_key(d.path()).unwrap(), Some(Hardware::Tpm));
    let v = VaultFile::open(d.path(), Unlock::UserKey(&uk)).unwrap();
    assert!(holds_secret(&v));
    drop(v);
    let v = VaultFile::open(d.path(), Unlock::Recovery(&rk)).unwrap();
    assert!(holds_secret(&v));
    drop(v);
    assert!(matches!(VaultFile::open(d.path(), Unlock::KeyStore(&ks)), Err(VaultFileError::WrongKind)));
    assert!(matches!(VaultFile::open(d.path(), Unlock::Passphrase(&sv(PASS))), Err(VaultFileError::WrongKind)));
}

#[test]
fn a_software_key_is_recorded() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let uk = FakeUserKey::new();
    uk.set_hardware(Hardware::Software);
    let rk = RecoveryKey::generate().unwrap();
    let mut v = store_vault(d.path(), &ks);
    v.require_user_key(&uk, &rk, None, &ks, &FakeClock::new()).unwrap();
    assert_eq!(VaultFile::probe_user_key(d.path()).unwrap(), Some(Hardware::Software));
}

#[test]
fn the_store_and_a_wrong_form_never_ask_windows_hello() {
    let (d, ks, uk, _) = hello_vault();
    let before = uk.signs();
    assert!(matches!(VaultFile::open(d.path(), Unlock::KeyStore(&ks)), Err(VaultFileError::WrongKind)));
    assert!(matches!(VaultFile::open(d.path(), Unlock::Passphrase(&sv(PASS))), Err(VaultFileError::WrongKind)));
    assert_eq!(uk.signs(), before, "no Windows Hello prompt");
}

#[test]
fn on_from_a_passphrase_needs_the_right_passphrase() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let uk = FakeUserKey::new();
    let rk = RecoveryKey::generate().unwrap();
    let mut v = passphrase_vault(d.path());
    let before = std::fs::read(d.path().join(VAULT_FILE)).unwrap();
    assert!(matches!(v.require_user_key(&uk, &rk, None, &ks, &FakeClock::new()), Err(VaultFileError::Refused(_))));
    assert!(matches!(v.require_user_key(&uk, &rk, Some(&sv(PASS2)), &ks, &FakeClock::new()), Err(VaultFileError::WrongKey)));
    assert!(std::fs::read(d.path().join(VAULT_FILE)).unwrap() == before, "nothing written");
    assert_eq!(uk.credentials(), 0, "no Windows Hello key made");
    assert_eq!(v.require_user_key(&uk, &rk, Some(&sv(PASS)), &ks, &FakeClock::new()).unwrap(), Switched::Done(Leftover::None));
    drop(v);
    assert!(matches!(VaultFile::open(d.path(), Unlock::Passphrase(&sv(PASS))), Err(VaultFileError::WrongKind)));
    assert!(holds_secret(&VaultFile::open(d.path(), Unlock::UserKey(&uk)).unwrap()));
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"]);
}

#[test]
fn a_cancelled_or_failed_prompt_changes_nothing_and_leaves_no_key() {
    for case in ["cancel create", "fail create", "cancel sign", "unavailable"] {
        let d = tempfile::tempdir().unwrap();
        let ks = MemoryKeyStore::new();
        let uk = FakeUserKey::new();
        let rk = RecoveryKey::generate().unwrap();
        let mut v = store_vault(d.path(), &ks);
        let before = std::fs::read(d.path().join(VAULT_FILE)).unwrap();
        let item = ks.raw().unwrap();
        match case {
            "cancel create" => uk.cancel_next(),
            "fail create" => uk.fail_create(true),
            "unavailable" => uk.set_unavailable(true),
            _ => {
                // the make passes, the sign is cancelled: the made key is removed again
                struct CancelSign<'a>(&'a FakeUserKey);
                impl ferrum_vault::user_key::UserKey for CancelSign<'_> {
                    fn available(&self) -> Result<bool, UserKeyError> {
                        self.0.available()
                    }
                    fn create(&self, id: &[u8; 16]) -> Result<Hardware, UserKeyError> {
                        let r = self.0.create(id);
                        self.0.cancel_next();
                        r
                    }
                    fn sign(&self, id: &[u8; 16], c: &[u8; 32]) -> Result<zeroize::Zeroizing<Vec<u8>>, UserKeyError> {
                        self.0.sign(id, c)
                    }
                    fn delete(&self, id: &[u8; 16]) -> Result<bool, UserKeyError> {
                        self.0.delete(id)
                    }
                }
                let r = v.require_user_key(&CancelSign(&uk), &rk, None, &ks, &FakeClock::new());
                assert!(matches!(r, Err(VaultFileError::UserKey(UserKeyError::Cancelled))), "{case}: {r:?}");
                assert!(std::fs::read(d.path().join(VAULT_FILE)).unwrap() == before, "{case}");
                assert_eq!(uk.credentials(), 0, "{case}: the made key was removed");
                continue;
            }
        }
        let r = v.require_user_key(&uk, &rk, None, &ks, &FakeClock::new());
        assert!(matches!(r, Err(VaultFileError::UserKey(_))), "{case}: {r:?}");
        assert!(std::fs::read(d.path().join(VAULT_FILE)).unwrap() == before, "{case}: vault.bin unchanged");
        assert!(ks.raw().as_deref() == Some(&item[..]), "{case}: the store item unchanged");
        assert_eq!(uk.credentials(), 0, "{case}");
        assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"], "{case}");
        drop(v);
        assert!(holds_secret(&VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap()), "{case}");
    }
}

#[test]
fn on_a_stop_at_each_step_leaves_exactly_one_way_in() {
    // Before the commit: the old means; the pending file is removed by its next open.
    for stop in [Stop::OnPending, Stop::OnVerified] {
        let d = tempfile::tempdir().unwrap();
        let ks = MemoryKeyStore::new();
        let uk = FakeUserKey::new();
        let rk = RecoveryKey::generate().unwrap();
        let mut v = store_vault(d.path(), &ks);
        test_hooks::stop_at(Some(stop));
        stopped(v.require_user_key(&uk, &rk, None, &ks, &FakeClock::new()));
        drop(v);
        assert!(d.path().join(PENDING_REKEY_FILE).exists(), "{stop:?}");
        assert!(matches!(VaultFile::open(d.path(), Unlock::UserKey(&uk)), Err(VaultFileError::WrongKind)), "{stop:?}");
        assert!(matches!(VaultFile::open(d.path(), Unlock::Recovery(&rk)), Err(VaultFileError::WrongKind)), "{stop:?}");
        let v = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
        assert!(holds_secret(&v), "{stop:?}");
        assert!(!d.path().join(PENDING_REKEY_FILE).exists(), "{stop:?}: removed by that open");
    }
    // From the commit: Windows Hello and the recovery key; the mark removes the old item.
    for stop in [Stop::OnCommitted, Stop::OnReadBack, Stop::OnDeleted] {
        let d = tempfile::tempdir().unwrap();
        let ks = MemoryKeyStore::new();
        let uk = FakeUserKey::new();
        let rk = RecoveryKey::generate().unwrap();
        let mut v = store_vault(d.path(), &ks);
        test_hooks::stop_at(Some(stop));
        stopped(v.require_user_key(&uk, &rk, None, &ks, &FakeClock::new()));
        drop(v);
        assert!(matches!(VaultFile::open(d.path(), Unlock::KeyStore(&ks)), Err(VaultFileError::WrongKind)), "{stop:?}");
        assert!(holds_secret(&VaultFile::open(d.path(), Unlock::Recovery(&rk)).unwrap()), "{stop:?}");
        let mut v = VaultFile::open(d.path(), Unlock::UserKey(&uk)).unwrap();
        assert!(holds_secret(&v), "{stop:?}");
        if stop != Stop::OnDeleted {
            assert!(v.has_leftover(), "{stop:?}: marked");
        }
        let _ = v.settle_leftover(&ks).unwrap();
        assert!(ks.raw().is_none(), "{stop:?}: the old item is gone after the settle");
    }
}

#[test]
fn a_lost_windows_hello_key_opens_with_the_recovery_key_only() {
    let (d, _ks, uk, rk) = hello_vault();
    uk.forget_all();
    assert!(matches!(VaultFile::open(d.path(), Unlock::UserKey(&uk)), Err(VaultFileError::UserKey(UserKeyError::NotFound))));
    // a new key of another name opens nothing either
    let other = FakeUserKey::new();
    assert!(matches!(VaultFile::open(d.path(), Unlock::UserKey(&other)), Err(VaultFileError::UserKey(UserKeyError::NotFound))));
    assert!(holds_secret(&VaultFile::open(d.path(), Unlock::Recovery(&rk)).unwrap()));
}

#[test]
fn a_wrong_recovery_key_opens_nothing() {
    let (d, _ks, _uk, _rk) = hello_vault();
    let wrong = RecoveryKey::generate().unwrap();
    assert!(matches!(VaultFile::open(d.path(), Unlock::Recovery(&wrong)), Err(VaultFileError::WrongKey)));
}

#[test]
fn a_changed_header_opens_with_neither() {
    let (d, _ks, uk, rk) = hello_vault();
    let p = d.path().join(VAULT_FILE);
    let good = std::fs::read(&p).unwrap();
    // every byte of the key_kind 3 fields: the credential id, hardware, challenge, salts, nonces, wraps
    for i in 6..(6 + 16 + 1 + 32 + 16 + 24 + 48 + 16 + 24 + 48) {
        let mut b = good.clone();
        b[i] ^= 0x01;
        std::fs::write(&p, &b).unwrap();
        let by_hello = VaultFile::open(d.path(), Unlock::UserKey(&uk));
        let by_recovery = VaultFile::open(d.path(), Unlock::Recovery(&rk));
        assert!(by_hello.is_err() && by_recovery.is_err(), "byte {i} changed and the vault still opened");
    }
    std::fs::write(&p, &good).unwrap();
    assert!(VaultFile::open(d.path(), Unlock::UserKey(&uk)).is_ok());
}

#[test]
fn the_key_is_in_the_file_only_wrapped() {
    let (d, _ks, uk, _rk) = hello_vault();
    let raw = std::fs::read(d.path().join(VAULT_FILE)).unwrap();
    assert!(!raw.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()));
    let v = VaultFile::open(d.path(), Unlock::UserKey(&uk)).unwrap();
    assert!(holds_secret(&v));
}

#[test]
fn turning_it_on_again_makes_a_new_key_and_recovery_key() {
    let (d, ks, uk, rk) = hello_vault();
    let old_ids = uk.ids();
    let mut v = VaultFile::open(d.path(), Unlock::UserKey(&uk)).unwrap();
    let rk2 = RecoveryKey::generate().unwrap();
    assert_eq!(v.require_user_key(&uk, &rk2, None, &ks, &FakeClock::new()).unwrap(), Switched::Done(Leftover::None));
    assert_eq!(uk.credentials(), 1, "the old Windows Hello key was deleted");
    assert!(!uk.has(&old_ids[0]));
    drop(v);
    assert!(matches!(VaultFile::open(d.path(), Unlock::Recovery(&rk)), Err(VaultFileError::WrongKey)), "the old recovery key opens nothing");
    assert!(holds_secret(&VaultFile::open(d.path(), Unlock::Recovery(&rk2)).unwrap()));
    assert!(holds_secret(&VaultFile::open(d.path(), Unlock::UserKey(&uk)).unwrap()));
}

#[test]
fn off_to_a_passphrase() {
    let (d, _ks, uk, rk) = hello_vault();
    let mut v = VaultFile::open(d.path(), Unlock::UserKey(&uk)).unwrap();
    let r = v.stop_requiring_user_key(&Presence::UserKey(&uk), Leave::Passphrase(&sv(PASS2), fast()), &uk, &FakeClock::new());
    assert_eq!(r.unwrap(), Switched::Done(Leftover::None));
    assert_eq!(v.kind(), KeyKind::Passphrase);
    assert_eq!(uk.credentials(), 0, "the Windows Hello key was deleted");
    drop(v);
    assert!(holds_secret(&VaultFile::open(d.path(), Unlock::Passphrase(&sv(PASS2))).unwrap()));
    assert!(matches!(VaultFile::open(d.path(), Unlock::Recovery(&rk)), Err(VaultFileError::WrongKind)));
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"]);
}

#[test]
fn off_to_the_store_with_the_recovery_key() {
    let (d, ks, uk, rk) = hello_vault();
    let mut v = VaultFile::open(d.path(), Unlock::Recovery(&rk)).unwrap();
    let r = v.stop_requiring_user_key(&Presence::Recovery(&rk), Leave::KeyStore { ks: &ks, both_names: false }, &uk, &FakeClock::new());
    assert_eq!(r.unwrap(), Switched::Done(Leftover::None));
    assert_eq!(v.kind(), KeyKind::KeyStore);
    assert!(ks.raw().is_some());
    assert_eq!(uk.credentials(), 0);
    drop(v);
    let v = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
    assert!(holds_secret(&v));
    assert!(!v.has_leftover(), "the mark of the new item was cleared");
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"]);
}

#[test]
fn off_needs_the_user_first() {
    for case in ["wrong recovery key", "cancelled", "key gone"] {
        let (d, ks, uk, _rk) = hello_vault();
        let mut v = VaultFile::open(d.path(), Unlock::UserKey(&uk)).unwrap();
        let before = std::fs::read(d.path().join(VAULT_FILE)).unwrap();
        let wrong = RecoveryKey::generate().unwrap();
        let r = match case {
            "wrong recovery key" => v.stop_requiring_user_key(&Presence::Recovery(&wrong), Leave::KeyStore { ks: &ks, both_names: false }, &uk, &FakeClock::new()),
            "cancelled" => {
                uk.cancel_next();
                v.stop_requiring_user_key(&Presence::UserKey(&uk), Leave::Passphrase(&sv(PASS2), fast()), &uk, &FakeClock::new())
            }
            _ => {
                let ids = uk.ids();
                uk.forget_all();
                let r = v.stop_requiring_user_key(&Presence::UserKey(&uk), Leave::KeyStore { ks: &ks, both_names: false }, &uk, &FakeClock::new());
                assert!(!uk.has(&ids[0]));
                r
            }
        };
        assert!(r.is_err(), "{case}");
        assert!(std::fs::read(d.path().join(VAULT_FILE)).unwrap() == before, "{case}: nothing written");
        assert!(ks.raw().is_none(), "{case}: nothing stored");
        assert_eq!(v.kind(), KeyKind::UserKey, "{case}");
    }
}

#[test]
fn off_to_the_store_a_stop_at_each_step_leaves_exactly_one_way_in() {
    for stop in [Stop::OffMarked, Stop::OffPending, Stop::OffStored, Stop::OffVerified] {
        let (d, ks, uk, rk) = hello_vault();
        let mut v = VaultFile::open(d.path(), Unlock::UserKey(&uk)).unwrap();
        test_hooks::stop_at(Some(stop));
        stopped(v.stop_requiring_user_key(&Presence::UserKey(&uk), Leave::KeyStore { ks: &ks, both_names: false }, &uk, &FakeClock::new()));
        drop(v);
        // Windows Hello still opens it; the store opens nothing.
        assert!(matches!(VaultFile::open(d.path(), Unlock::KeyStore(&ks)), Err(VaultFileError::WrongKind)), "{stop:?}");
        assert!(holds_secret(&VaultFile::open(d.path(), Unlock::Recovery(&rk)).unwrap()), "{stop:?}");
        let mut v = VaultFile::open(d.path(), Unlock::UserKey(&uk)).unwrap();
        assert!(!d.path().join(PENDING_REKEY_FILE).exists(), "{stop:?}: the pending file went at that open");
        // A new item stored before the stop is in the mark: the settle removes it.
        let _ = v.settle_leftover(&ks).unwrap();
        assert!(ks.raw().is_none(), "{stop:?}: no item left in the store");
        assert_eq!(uk.credentials(), 1, "{stop:?}: the Windows Hello key stays");
    }
    let (d, ks, uk, _rk) = hello_vault();
    let mut v = VaultFile::open(d.path(), Unlock::UserKey(&uk)).unwrap();
    test_hooks::stop_at(Some(Stop::OffCommitted));
    stopped(v.stop_requiring_user_key(&Presence::UserKey(&uk), Leave::KeyStore { ks: &ks, both_names: false }, &uk, &FakeClock::new()));
    drop(v);
    assert!(holds_secret(&VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap()), "committed: the store opens it");
}

#[test]
fn off_to_a_passphrase_a_stop_at_each_step_leaves_exactly_one_way_in() {
    for stop in [Stop::OnPending, Stop::OnVerified] {
        let (d, _ks, uk, _rk) = hello_vault();
        let mut v = VaultFile::open(d.path(), Unlock::UserKey(&uk)).unwrap();
        test_hooks::stop_at(Some(stop));
        stopped(v.stop_requiring_user_key(&Presence::UserKey(&uk), Leave::Passphrase(&sv(PASS2), fast()), &uk, &FakeClock::new()));
        drop(v);
        assert!(matches!(VaultFile::open(d.path(), Unlock::Passphrase(&sv(PASS2))), Err(VaultFileError::WrongKind)), "{stop:?}");
        assert!(holds_secret(&VaultFile::open(d.path(), Unlock::UserKey(&uk)).unwrap()), "{stop:?}");
        assert!(!d.path().join(PENDING_REKEY_FILE).exists(), "{stop:?}");
    }
    for stop in [Stop::OnCommitted, Stop::OnReadBack] {
        let (d, _ks, uk, _rk) = hello_vault();
        let mut v = VaultFile::open(d.path(), Unlock::UserKey(&uk)).unwrap();
        test_hooks::stop_at(Some(stop));
        stopped(v.stop_requiring_user_key(&Presence::UserKey(&uk), Leave::Passphrase(&sv(PASS2), fast()), &uk, &FakeClock::new()));
        drop(v);
        assert!(holds_secret(&VaultFile::open(d.path(), Unlock::Passphrase(&sv(PASS2))).unwrap()), "{stop:?}");
        // the old Windows Hello key is left (a residual): it opens only older copies
        assert_eq!(uk.credentials(), 1, "{stop:?}");
    }
}

#[test]
fn a_failed_delete_of_the_old_key_still_switches() {
    let (d, _ks, uk, _rk) = hello_vault();
    let mut v = VaultFile::open(d.path(), Unlock::UserKey(&uk)).unwrap();
    uk.fail_delete(true);
    let r = v.stop_requiring_user_key(&Presence::UserKey(&uk), Leave::Passphrase(&sv(PASS2), fast()), &uk, &FakeClock::new());
    assert_eq!(r.unwrap(), Switched::Done(Leftover::None));
    assert_eq!(uk.credentials(), 1, "left, and logged");
    drop(v);
    assert!(holds_secret(&VaultFile::open(d.path(), Unlock::Passphrase(&sv(PASS2))).unwrap()));
}

#[test]
fn another_window_sees_the_switch() {
    let (d, ks, uk, _rk) = hello_vault();
    let mut a = VaultFile::open(d.path(), Unlock::UserKey(&uk)).unwrap();
    let mut b = VaultFile::open(d.path(), Unlock::UserKey(&uk)).unwrap();
    let rk2 = RecoveryKey::generate().unwrap();
    a.require_user_key(&uk, &rk2, None, &ks, &FakeClock::new()).unwrap();
    // b's key is the old one: it must open the vault again
    assert!(matches!(b.reload_if_changed(), Err(VaultFileError::WrongKey)));
}
