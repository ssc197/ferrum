//! The vault.

use std::path::Path;
use std::time::Instant;

use ferrum_vault::keystore::{KeyStore, MemoryKeyStore, OsKeyStore, Setup, setup};
use ferrum_vault::secret::{SecretId, SecretSource, SecretValue};
use ferrum_vault::vault_file::*;

const CANARY: &str = "canary-9f3b2e-vault-secret";

fn sv(s: &str) -> SecretValue {
    SecretValue::from_str_copy(s)
}

fn id(s: &str) -> SecretId {
    SecretId::parse(s).unwrap()
}

fn set(i: &str, v: &str) -> Change {
    Change::Set { id: id(i), value: sv(v), keep_previous: true, changed: "2026-12-01".into() }
}

/// Cheap KDF parameters so the passphrase tests run fast (the format stores them).
fn fast() -> KdfParams {
    KdfParams { m_kib: 64, t: 1, p: 1 }
}

fn files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

#[test]
fn create_open_round_trip_with_the_os_store() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    assert_eq!(VaultFile::probe(d.path()).unwrap(), None);
    let mut v = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
    assert_eq!(v.kind(), KeyKind::KeyStore);
    // The item is the key in base64 (32 bytes → 44 characters).
    assert_eq!(ks.raw().unwrap().len(), 44);
    v.apply(vec![set("conn:loremapi/catalog/stage#public_key", CANARY), set("mcp:github", "ghp_0123456789abcdef")]).unwrap();
    let g = v.generation();
    drop(v);
    assert_eq!(VaultFile::probe(d.path()).unwrap(), Some(KeyKind::KeyStore));
    let v = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
    assert_eq!(v.get(&id("conn:loremapi/catalog/stage#public_key")).unwrap().expose(), CANARY);
    assert_eq!(v.secret(&id("mcp:github")).unwrap().expose(), "ghp_0123456789abcdef");
    assert_eq!(v.generation(), g);
    assert_eq!(v.len(), 2);
    // A second create refuses to replace the vault.
    assert!(VaultFile::create(d.path(), NewKey::KeyStore(&ks)).is_err());
    // Atomic writes leave only the vault and its lock.
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"]);
    let raw = std::fs::read(d.path().join("vault.bin")).unwrap();
    assert!(!raw.windows(CANARY.len()).any(|w| w == CANARY.as_bytes()));
}

#[test]
fn missing_key_or_unavailable_store_is_locked_not_damaged() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
    let none = MemoryKeyStore::new();
    assert!(matches!(VaultFile::open(d.path(), Unlock::KeyStore(&none)), Err(VaultFileError::NoKey)));
    let gone = MemoryKeyStore::unavailable("no session bus");
    assert!(matches!(VaultFile::open(d.path(), Unlock::KeyStore(&gone)), Err(VaultFileError::KeyStore(_))));
    // A passphrase cannot open a key-store vault.
    assert!(matches!(VaultFile::open(d.path(), Unlock::Passphrase(&sv("whatever"))), Err(VaultFileError::WrongKind)));
}

#[test]
fn no_secret_service_leads_to_the_passphrase_vault() {
    let d = tempfile::tempdir().unwrap();
    let gone = MemoryKeyStore::unavailable("The name org.freedesktop.secrets was not provided");
    assert!(matches!(setup(&gone), Setup::Passphrase { .. }));
    assert_eq!(setup(&MemoryKeyStore::new()), Setup::KeyStore);
    // Creating with the store fails and leaves nothing behind.
    assert!(matches!(VaultFile::create(d.path(), NewKey::KeyStore(&gone)), Err(VaultFileError::KeyStore(_))));
    assert!(files(d.path()).iter().all(|f| f != "vault.bin"));
    let mut v = VaultFile::create(d.path(), NewKey::Passphrase(&sv("correct horse battery"), fast())).unwrap();
    v.apply(vec![set("mcp:github", CANARY)]).unwrap();
    drop(v);
    assert_eq!(VaultFile::probe(d.path()).unwrap(), Some(KeyKind::Passphrase));
    let v = VaultFile::open(d.path(), Unlock::Passphrase(&sv("correct horse battery"))).unwrap();
    assert_eq!(v.get(&id("mcp:github")).unwrap().expose(), CANARY);
}

/// This build's real store on Linux has no Secret Service client: setup says passphrase.
#[cfg(target_os = "linux")]
#[test]
fn linux_build_uses_the_passphrase_vault() {
    assert!(matches!(setup(&OsKeyStore::default()), Setup::Passphrase { .. }));
}

/// The real OS store: create, reopen, rotate, delete. Touches the user's credential store,
/// so it is run by hand: `cargo test -p ferrum-vault --test vault_file -- --ignored`.
#[test]
#[ignore]
fn real_os_store_vault() {
    let ks = OsKeyStore { service: "Ferrum Vault test".into(), account: "vault-key-test".into() };
    let d = tempfile::tempdir().unwrap();
    let mut v = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
    v.apply(vec![set("mcp:github", CANARY)]).unwrap();
    v.rekey(NewKey::KeyStore(&ks)).unwrap();
    drop(v);
    let v = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
    assert_eq!(v.get(&id("mcp:github")).unwrap().expose(), CANARY);
    assert!(ks.delete().unwrap());
}

#[test]
fn passphrase_wrong_and_change() {
    let d = tempfile::tempdir().unwrap();
    let mut v = VaultFile::create(d.path(), NewKey::Passphrase(&sv("first passphrase"), fast())).unwrap();
    v.apply(vec![set("mcp:a-token", CANARY)]).unwrap();
    drop(v);
    assert!(matches!(VaultFile::open(d.path(), Unlock::Passphrase(&sv("wrong passphrase"))), Err(VaultFileError::WrongKey)));
    let mut v = VaultFile::open(d.path(), Unlock::Passphrase(&sv("first passphrase"))).unwrap();
    let before = std::fs::read(d.path().join("vault.bin")).unwrap();
    v.rekey(NewKey::Passphrase(&sv("second passphrase"), fast())).unwrap();
    let after = std::fs::read(d.path().join("vault.bin")).unwrap();
    // A new salt.
    assert_ne!(before[6..22], after[6..22]);
    drop(v);
    assert!(matches!(VaultFile::open(d.path(), Unlock::Passphrase(&sv("first passphrase"))), Err(VaultFileError::WrongKey)));
    let v = VaultFile::open(d.path(), Unlock::Passphrase(&sv("second passphrase"))).unwrap();
    assert_eq!(v.get(&id("mcp:a-token")).unwrap().expose(), CANARY);
}

#[test]
fn default_kdf_parameters_are_fixed() {
    assert_eq!(KdfParams::DEFAULT, KdfParams { m_kib: 64 * 1024, t: 3, p: 1 });
}

#[test]
fn passphrase_header_parameters_are_bounded() {
    let d = tempfile::tempdir().unwrap();
    VaultFile::create(d.path(), NewKey::Passphrase(&sv("first passphrase"), fast())).unwrap();
    let p = d.path().join("vault.bin");
    let mut b = std::fs::read(&p).unwrap();
    // m_kib = 0xFFFFFFFF: refused before any key derivation (a tampered header must not
    // make Ferrum allocate 4 TiB).
    b[22..26].copy_from_slice(&u32::MAX.to_le_bytes());
    std::fs::write(&p, &b).unwrap();
    assert!(matches!(VaultFile::open(d.path(), Unlock::Passphrase(&sv("first passphrase"))), Err(VaultFileError::Damaged(_))));
}

#[test]
fn os_key_rotation() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
    v.apply(vec![set("mcp:github", CANARY)]).unwrap();
    let old_item = ks.raw().unwrap();
    v.rekey(NewKey::KeyStore(&ks)).unwrap();
    assert_ne!(ks.raw().unwrap(), old_item);
    drop(v);
    let v = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
    assert_eq!(v.get(&id("mcp:github")).unwrap().expose(), CANARY);
    // The old key no longer opens it.
    let old = MemoryKeyStore::new();
    old.store(&old_item).unwrap();
    assert!(matches!(VaultFile::open(d.path(), Unlock::KeyStore(&old)), Err(VaultFileError::WrongKey)));
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"]);
}

#[test]
fn os_key_rotation_failing_store_changes_nothing() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
    v.apply(vec![set("mcp:github", CANARY)]).unwrap();
    let item = ks.raw().unwrap();
    let file = std::fs::read(d.path().join("vault.bin")).unwrap();
    ks.fail_store(true);
    assert!(v.rekey(NewKey::KeyStore(&ks)).is_err());
    ks.fail_store(false);
    assert_eq!(ks.raw().unwrap(), item);
    assert_eq!(std::fs::read(d.path().join("vault.bin")).unwrap(), file);
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"]);
    // The handle still works with the old key.
    v.apply(vec![set("mcp:other", "another-secret-value")]).unwrap();
    drop(v);
    assert!(VaultFile::open(d.path(), Unlock::KeyStore(&ks)).is_ok());
}

/// A crash after the new key went into the store and before the new file replaced the old
/// one: the next open finishes the rotation.
#[test]
fn os_key_rotation_recovers_after_a_crash() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
    v.apply(vec![set("mcp:github", CANARY)]).unwrap();
    let old_file = std::fs::read(d.path().join("vault.bin")).unwrap();
    v.rekey(NewKey::KeyStore(&ks)).unwrap();
    drop(v);
    // Recreate the crash state: the new file still under its pending name, the old file in
    // place, the store already holding the new key.
    std::fs::rename(d.path().join("vault.bin"), d.path().join(PENDING_REKEY_FILE)).unwrap();
    std::fs::write(d.path().join("vault.bin"), &old_file).unwrap();
    let v = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
    assert_eq!(v.get(&id("mcp:github")).unwrap().expose(), CANARY);
    assert_eq!(files(d.path()), vec!["vault.bin", "vault.lock"]);
    drop(v);
    assert!(VaultFile::open(d.path(), Unlock::KeyStore(&ks)).is_ok());
}

#[test]
fn switching_between_store_and_passphrase() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
    v.apply(vec![set("mcp:github", CANARY)]).unwrap();
    v.rekey(NewKey::Passphrase(&sv("now a passphrase"), fast())).unwrap();
    assert_eq!(v.kind(), KeyKind::Passphrase);
    drop(v);
    assert_eq!(VaultFile::probe(d.path()).unwrap(), Some(KeyKind::Passphrase));
    let mut v = VaultFile::open(d.path(), Unlock::Passphrase(&sv("now a passphrase"))).unwrap();
    v.rekey(NewKey::KeyStore(&ks)).unwrap();
    drop(v);
    let v = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
    assert_eq!(v.get(&id("mcp:github")).unwrap().expose(), CANARY);
}

#[test]
fn a_tampered_byte_anywhere_fails_closed_and_is_never_overwritten() {
    for passphrase in [false, true] {
        let d = tempfile::tempdir().unwrap();
        let ks = MemoryKeyStore::new();
        let pw = sv("tamper passphrase");
        let mut v = if passphrase {
            VaultFile::create(d.path(), NewKey::Passphrase(&pw, fast())).unwrap()
        } else {
            VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap()
        };
        v.apply(vec![set("mcp:github", CANARY)]).unwrap();
        let unlock = || if passphrase { Unlock::Passphrase(&pw) } else { Unlock::KeyStore(&ks) };
        let p = d.path().join("vault.bin");
        let good = std::fs::read(&p).unwrap();
        for i in 0..good.len() {
            for bit in [0x01u8, 0x80] {
                let mut b = good.clone();
                b[i] ^= bit;
                std::fs::write(&p, &b).unwrap();
                assert!(VaultFile::open(d.path(), unlock()).is_err(), "byte {i} bit {bit:#x} accepted (passphrase {passphrase})");
                assert_eq!(std::fs::read(&p).unwrap(), b, "byte {i}: the file was rewritten");
            }
        }
        // Truncations and an appended byte.
        for n in [0, 3, 5, 6, 29, 30, good.len() - 1] {
            std::fs::write(&p, &good[..n]).unwrap();
            assert!(VaultFile::open(d.path(), unlock()).is_err(), "truncated to {n}");
        }
        let mut longer = good.clone();
        longer.push(0);
        std::fs::write(&p, &longer).unwrap();
        assert!(VaultFile::open(d.path(), unlock()).is_err());

        // An open handle whose file is then damaged on disk: the next write refuses and
        // leaves the damaged file as it is.
        std::fs::write(&p, &good).unwrap();
        let mut v = VaultFile::open(d.path(), unlock()).unwrap();
        let mut bad = good.clone();
        let last = bad.len() - 1;
        bad[last] ^= 1;
        std::fs::write(&p, &bad).unwrap();
        assert!(v.apply(vec![set("mcp:other", "another-secret-value")]).is_err());
        assert_eq!(std::fs::read(&p).unwrap(), bad);
    }
}

#[test]
fn start_a_new_vault_keeps_the_damaged_file() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
    std::fs::write(d.path().join("vault.bin"), b"FRVT\x01\x01garbage").unwrap();
    assert!(VaultFile::open(d.path(), Unlock::KeyStore(&ks)).is_err());
    let moved = VaultFile::start_new(d.path(), "2026-12-01").unwrap();
    assert_eq!(moved.file_name().unwrap(), "vault.bin.damaged-2026-12-01");
    assert_eq!(std::fs::read(&moved).unwrap(), b"FRVT\x01\x01garbage");
    assert_eq!(VaultFile::probe(d.path()).unwrap(), None);
    // A second one the same day gets its own name.
    std::fs::write(d.path().join("vault.bin"), b"x").unwrap();
    let moved2 = VaultFile::start_new(d.path(), "2026-12-01").unwrap();
    assert_ne!(moved, moved2);
}

#[test]
fn nonce_changes_on_every_write() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
    let mut nonces = vec![];
    for i in 0..5 {
        v.apply(vec![set("mcp:github", &format!("{CANARY}-{i}"))]).unwrap();
        let b = std::fs::read(d.path().join("vault.bin")).unwrap();
        nonces.push(b[6..30].to_vec());
    }
    // The same content written twice still gets a new nonce.
    v.apply(vec![set("mcp:github", &format!("{CANARY}-4"))]).unwrap();
    nonces.push(std::fs::read(d.path().join("vault.bin")).unwrap()[6..30].to_vec());
    for i in 0..nonces.len() {
        for j in 0..i {
            assert_ne!(nonces[i], nonces[j]);
        }
    }
}

/// A write whose file landed but whose stamp cannot be read afterwards is a
/// write that worked: Ok, this handle holds what the file holds, its next write and reload behave
/// as after any write, and a change another process makes right after is still seen and kept.
#[test]
fn a_landed_write_whose_stamp_cannot_be_read_is_a_write() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut a = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
    test_after_landing(d.path(), Some(AfterLanding::StampUnreadable));
    a.apply(vec![set("mcp:first", "value-one")]).expect("a landed write is a write");
    let on_disk = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
    assert_eq!(a.generation(), on_disk.generation(), "the handle holds what the file holds");
    assert_eq!(a.get(&id("mcp:first")).unwrap().expose(), "value-one");
    // the unknown stamp: the next reload reads the file again, and finds its own write
    assert!(a.reload_if_changed().unwrap(), "read again, never taken as unchanged");
    assert_eq!(a.generation(), on_disk.generation());
    assert!(!a.reload_if_changed().unwrap(), "known again after that read");
    // another stamp failure, then a change by another process right after: seen, and kept by
    // this handle's next write
    test_after_landing(d.path(), Some(AfterLanding::StampUnreadable));
    a.apply(vec![set("mcp:second", "value-two")]).unwrap();
    let mut b = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
    b.apply(vec![set("mcp:from-b", "value-by-b")]).unwrap();
    assert!(a.reload_if_changed().unwrap(), "the other process's change is seen");
    assert_eq!(a.get(&id("mcp:from-b")).unwrap().expose(), "value-by-b");
    test_after_landing(d.path(), Some(AfterLanding::StampUnreadable));
    a.apply(vec![set("mcp:third", "value-three")]).unwrap();
    b.apply(vec![set("mcp:from-b-2", "second-by-b")]).unwrap();
    a.apply(vec![set("mcp:fourth", "value-four")]).unwrap();
    let c = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
    for k in ["mcp:first", "mcp:second", "mcp:from-b", "mcp:third", "mcp:from-b-2", "mcp:fourth"] {
        assert!(c.get(&id(k)).is_some(), "{k} lost");
    }
}

/// A rekey whose file landed but whose stamp cannot be read afterwards is a rekey that worked
/// (the same rule as `a_landed_write_whose_stamp_cannot_be_read_is_a_write`): Ok, the handle uses
/// the new key, the old passphrase no longer opens the file, and the next reload reads it again.
/// Both kinds of rekey: a new passphrase (Change Passphrase) and the move to the key store.
#[test]
fn a_landed_rekey_whose_stamp_cannot_be_read_is_a_rekey() {
    for to_store in [false, true] {
        let d = tempfile::tempdir().unwrap();
        let ks = MemoryKeyStore::new();
        let first = sv("zq7canary first passphrase");
        let second = sv("zq7canary second passphrase");
        let mut a = VaultFile::create(d.path(), NewKey::Passphrase(&first, fast())).unwrap();
        a.apply(vec![set("mcp:first", "value-one")]).unwrap();
        test_after_landing(d.path(), Some(AfterLanding::StampUnreadable));
        let r = if to_store { a.rekey(NewKey::KeyStore(&ks)) } else { a.rekey(NewKey::Passphrase(&second, fast())) };
        r.expect("a landed rekey is a rekey");
        let open_new = || if to_store { VaultFile::open(d.path(), Unlock::KeyStore(&ks)) } else { VaultFile::open(d.path(), Unlock::Passphrase(&second)) };
        assert_eq!(a.kind(), if to_store { KeyKind::KeyStore } else { KeyKind::Passphrase });
        assert_eq!(a.generation(), open_new().unwrap().generation(), "the handle holds what the file holds");
        assert!(VaultFile::open(d.path(), Unlock::Passphrase(&first)).is_err(), "the old passphrase opens nothing");
        // the unknown stamp: the next reload reads the file again, with the new key
        assert!(a.reload_if_changed().unwrap(), "read again, never taken as unchanged");
        assert!(!a.reload_if_changed().unwrap(), "known again after that read");
        // the handle writes under the new key
        a.apply(vec![set("mcp:second", "value-two")]).unwrap();
        let c = open_new().unwrap();
        assert_eq!(c.get(&id("mcp:first")).unwrap().expose(), "value-one");
        assert_eq!(c.get(&id("mcp:second")).unwrap().expose(), "value-two");
    }
}

#[test]
fn reload_on_a_changed_file() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut a = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
    let mut b = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
    assert!(!b.reload_if_changed().unwrap());
    a.apply(vec![set("mcp:from-a", "value-written-by-a")]).unwrap();
    assert!(b.get(&id("mcp:from-a")).is_none());
    assert!(b.reload_if_changed().unwrap());
    assert_eq!(b.get(&id("mcp:from-a")).unwrap().expose(), "value-written-by-a");
    // b writes without reloading first: a's entry is kept (the write reloads under the lock).
    a.apply(vec![set("mcp:from-a-2", "second-value-by-a")]).unwrap();
    b.apply(vec![set("mcp:from-b", "value-written-by-b")]).unwrap();
    let c = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
    for k in ["mcp:from-a", "mcp:from-a-2", "mcp:from-b"] {
        assert!(c.get(&id(k)).is_some(), "{k} lost");
    }
    assert!(c.generation() > a.generation());
}

#[test]
fn previous_and_restore() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
    let k = id("conn:stripe/live#token");
    v.apply(vec![set(k.as_str(), "first-key-value")]).unwrap();
    assert!(v.previous(&k).is_none());
    v.apply(vec![Change::Set { id: k.clone(), value: sv("second-key-value"), keep_previous: true, changed: "2026-12-02".into() }]).unwrap();
    assert_eq!(v.get(&k).unwrap().expose(), "second-key-value");
    assert_eq!(v.previous(&k).unwrap().expose(), "first-key-value");
    assert_eq!(v.changed(&k), Some("2026-12-02"));
    // The masker sees both.
    let mut seen = vec![];
    v.for_each_secret(&mut |i, s| seen.push((i.clone(), s.expose().to_string())));
    assert_eq!(seen.len(), 2);
    v.apply(vec![Change::RestorePrevious(k.clone())]).unwrap();
    assert_eq!(v.get(&k).unwrap().expose(), "first-key-value");
    assert_eq!(v.previous(&k).unwrap().expose(), "second-key-value");
    v.apply(vec![Change::ForgetPrevious(k.clone())]).unwrap();
    assert!(v.previous(&k).is_none());
    // Restoring without a previous value is refused, and nothing is written.
    let before = std::fs::read(d.path().join("vault.bin")).unwrap();
    assert!(v.apply(vec![Change::RestorePrevious(k.clone())]).is_err());
    assert_eq!(std::fs::read(d.path().join("vault.bin")).unwrap(), before);
    v.apply(vec![Change::Remove(k.clone())]).unwrap();
    assert!(v.get(&k).is_none());
    drop(v);
    assert!(VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap().is_empty());
}

#[test]
fn a_secret_value_must_pass_the_rules() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
    assert!(v.apply(vec![set("mcp:github", "short")]).is_err());
    assert!(v.apply(vec![set("mcp:github", "with\nnewline")]).is_err());
}

#[test]
fn debug_prints_no_value() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
    v.apply(vec![set("mcp:github", CANARY)]).unwrap();
    let s = format!("{v:?} {:?} {:?}", set("mcp:github", CANARY), ks);
    assert!(!s.contains(CANARY), "{s}");
    assert!(!s.contains("canary"), "{s}");
}

#[test]
fn ten_thousand_secrets_open_in_under_100_ms() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
    let changes: Vec<Change> = (0..10_000)
        .map(|i| set(&format!("conn:t{}/p{}/stage#key", i % 64, i), &format!("sk-{i:06}-0123456789abcdefghijklmnopqrstuvwxyz")))
        .collect();
    v.apply(changes).unwrap();
    assert_eq!(v.writes(), 2, "create + one apply");
    drop(v);
    let mut best = u128::MAX;
    for _ in 0..3 {
        let t = Instant::now();
        let v = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
        best = best.min(t.elapsed().as_millis());
        assert_eq!(v.len(), 10_000);
    }
    assert!(best < 100, "opening took {best} ms");
}

// ---- two processes ---------------------------------------------------------------------

const CHILD_ENV: &str = "FERRUM_VAULT_TEST_CHILD";

/// Run by `two_processes_write_through_the_lock` in child processes.
#[test]
#[ignore]
fn child_writer() {
    let Ok(spec) = std::env::var(CHILD_ENV) else { return };
    let (dir, who) = spec.split_once('|').unwrap();
    let pw = sv("two processes passphrase");
    let mut v = VaultFile::open(Path::new(dir), Unlock::Passphrase(&pw)).unwrap();
    for i in 0..15 {
        v.apply(vec![set(&format!("mcp:{who}-{i}"), &format!("value-of-{who}-{i}"))]).unwrap();
    }
}

#[test]
fn two_processes_write_through_the_lock() {
    let d = tempfile::tempdir().unwrap();
    let pw = sv("two processes passphrase");
    VaultFile::create(d.path(), NewKey::Passphrase(&pw, fast())).unwrap();
    let exe = std::env::current_exe().unwrap();
    let kids: Vec<_> = ["a", "b", "c"]
        .iter()
        .map(|who| {
            std::process::Command::new(&exe)
                .args(["--exact", "child_writer", "--ignored", "--test-threads=1"])
                .env(CHILD_ENV, format!("{}|{who}", d.path().display()))
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for mut k in kids {
        assert!(k.wait().unwrap().success());
    }
    let v = VaultFile::open(d.path(), Unlock::Passphrase(&pw)).unwrap();
    for who in ["a", "b", "c"] {
        for i in 0..15 {
            assert_eq!(v.get(&id(&format!("mcp:{who}-{i}"))).map(|s| s.expose().to_string()), Some(format!("value-of-{who}-{i}")), "{who}-{i} lost");
        }
    }
    assert_eq!(v.len(), 45);
}

/// A header with a valid magic but a key kind or a format version this build does not know
/// was made by a newer Ferrum: `Newer`, never `Damaged`, and nothing touches the file. Start
/// Over refuses it. Bytes that are not a vault header stay `Damaged`.
#[test]
fn a_vault_of_a_newer_format_is_newer_not_damaged_and_is_left_as_it_is() {
    let ks = MemoryKeyStore::new();
    for (at, byte) in [(5usize, 99u8), (4, 9)] {
        let d = tempfile::tempdir().unwrap();
        let mut v = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
        v.apply(vec![set("mcp:github", CANARY)]).unwrap();
        drop(v);
        let p = d.path().join("vault.bin");
        let mut b = std::fs::read(&p).unwrap();
        b[at] = byte;
        std::fs::write(&p, &b).unwrap();
        let names = files(d.path());
        let item = ks.raw();
        assert!(matches!(VaultFile::probe(d.path()), Err(VaultFileError::Newer(_))), "byte {at} = {byte}");
        assert!(matches!(VaultFile::open(d.path(), Unlock::KeyStore(&ks)), Err(VaultFileError::Newer(_))));
        assert!(matches!(VaultFile::open(d.path(), Unlock::Passphrase(&sv("first passphrase"))), Err(VaultFileError::Newer(_))));
        assert!(matches!(VaultFile::start_new(d.path(), "2026-12-12"), Err(VaultFileError::Newer(_))), "Start Over never moves it");
        assert_eq!(VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap_err().to_string(), NEWER);
        assert_eq!(std::fs::read(&p).unwrap(), b, "the file is unchanged");
        assert_eq!(files(d.path()), names, "nothing added, moved or removed");
        assert_eq!(ks.raw(), item, "the keyring item is unchanged");
    }
    assert_eq!(NEWER, "This vault was made by a newer version of Ferrum. Update Ferrum to open it. Your keys are safe in the file.");
    // not a vault header, or one cut short: damaged as before
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("vault.bin");
    for bytes in [&b"XXXX\x01\x01rest of it"[..], &b"FRVT\x01"[..], &b"FRVT\x00\x01rest"[..], &b"FRVT\x01\x00rest"[..]] {
        std::fs::write(&p, bytes).unwrap();
        assert!(matches!(VaultFile::probe(d.path()), Err(VaultFileError::Damaged(_))), "{bytes:?}");
    }
}

/// The count of the keys' budgets lives in the vault: kept by every other write, a new copy
/// and a rekey, shared by two handles, and not in the file's readable bytes.
#[test]
fn the_count_of_the_budgets_is_kept_by_every_write() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = VaultFile::create(d.path(), NewKey::KeyStore(&ks)).unwrap();
    assert!(v.usage().keys.is_empty());
    let g = v.generation();
    v.edit_usage(|_| {}).unwrap();
    assert_eq!(v.generation(), g, "nothing changed: no write");
    v.edit_usage(|u| u.count("zq-budget-key", 7)).unwrap();
    // another window counts on what this one wrote, and this one on that
    let mut other = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
    other.edit_usage(|u| u.allow_more("zq-budget-key", 3, 7)).unwrap();
    v.edit_usage(|u| u.count("zq-budget-key", 7)).unwrap();
    let spent = ferrum_vault::usage::Spent { used: 2, allowed: 4 };
    assert_eq!(v.usage().spent("zq-budget-key", 1, 7), spent);
    v.apply(vec![set("conn:loremapi/catalog/stage#public_key", CANARY)]).unwrap();
    v.set_sealed(ferrum_vault::seal::Sealed::default()).unwrap();
    v.rekey(NewKey::Passphrase(&sv("second passphrase"), fast())).unwrap();
    drop(v);
    let v = VaultFile::open(d.path(), Unlock::Passphrase(&sv("second passphrase"))).unwrap();
    assert_eq!(v.usage().spent("zq-budget-key", 1, 7), spent);
    let raw = std::fs::read(d.path().join("vault.bin")).unwrap();
    assert!(!raw.windows(13).any(|w| w == b"zq-budget-key"));
}

/// A vault with one entry in `d`, and the bytes of its file.
fn one_entry_vault(d: &Path, ks: &MemoryKeyStore) -> Vec<u8> {
    let mut v = VaultFile::create(d, NewKey::KeyStore(ks)).unwrap();
    v.apply(vec![set("conn:loremapi/catalog/stage#public_key", CANARY)]).unwrap();
    std::fs::read(d.join("vault.bin")).unwrap()
}

/// A replace that moved the vault file away and stopped: `vault.bin` is gone and one file
/// with the replaced file's name holds it. It is put back, and opens with the vault's key.
#[test]
fn a_vault_file_an_interrupted_replace_moved_away_is_put_back() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let bytes = one_entry_vault(d.path(), &ks);
    assert_eq!(VaultFile::recover_missing(d.path()).unwrap(), None, "a vault file that is there is left alone");
    std::fs::rename(d.path().join("vault.bin"), d.path().join("~RF1a2b3c.TMP")).unwrap();
    // the new file the write never moved in is not taken for the vault
    std::fs::write(d.path().join(".vault.bin.tmp-77-00ff"), &bytes[..bytes.len() / 2]).unwrap();
    assert_eq!(VaultFile::probe(d.path()).unwrap(), None);
    assert_eq!(VaultFile::recover_missing(d.path()).unwrap().as_deref(), Some("~RF1a2b3c.TMP"));
    assert_eq!(std::fs::read(d.path().join("vault.bin")).unwrap(), bytes);
    assert!(!d.path().join("~RF1a2b3c.TMP").exists());
    let v = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
    assert_eq!(v.get(&id("conn:loremapi/catalog/stage#public_key")).unwrap().expose(), CANARY);
}

#[test]
fn several_files_that_may_be_the_missing_vault_file_are_left_and_named() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let bytes = one_entry_vault(d.path(), &ks);
    std::fs::rename(d.path().join("vault.bin"), d.path().join("~RF1a2b3c.TMP")).unwrap();
    std::fs::write(d.path().join("~RF99.TMP"), &bytes).unwrap();
    let before = files(d.path());
    let e = VaultFile::recover_missing(d.path()).unwrap_err().to_string();
    assert!(e.contains("~RF1a2b3c.TMP, ~RF99.TMP") && e.contains("Nothing was changed"), "{e}");
    assert_eq!(files(d.path()), before);
    // and no new vault is made beside them
    let e = VaultFile::create(d.path(), NewKey::KeyStore(&MemoryKeyStore::new())).unwrap_err().to_string();
    assert!(e.contains("~RF1a2b3c.TMP"), "{e}");
    assert!(!d.path().join("vault.bin").exists());
}

#[test]
fn a_folder_without_a_replaced_vault_file_is_not_touched() {
    let d = tempfile::tempdir().unwrap();
    // nothing there, a file with the name that is no vault file, and a new file never moved in
    assert_eq!(VaultFile::recover_missing(d.path()).unwrap(), None);
    assert!(files(d.path()).is_empty(), "no lock file is made");
    assert_eq!(VaultFile::recover_missing(&d.path().join("not-there")).unwrap(), None);
    std::fs::write(d.path().join("~RF12.TMP"), b"{\"templates\": []}").unwrap();
    std::fs::write(d.path().join(".vault.bin.tmp-77-00ff"), b"FRVT....").unwrap();
    assert_eq!(VaultFile::recover_missing(d.path()).unwrap(), None);
    assert!(!d.path().join("vault.bin").exists());
    // a vault can still be made here
    VaultFile::create(d.path(), NewKey::KeyStore(&MemoryKeyStore::new())).unwrap();
}

/// What an interrupted write left behind is removed once it is old: never a young file,
/// never one that is not a vault file, never while a write holds the lock.
#[test]
fn old_temporary_files_of_a_write_are_removed_and_young_ones_kept() {
    let d = tempfile::tempdir().unwrap();
    let ks = MemoryKeyStore::new();
    let bytes = one_entry_vault(d.path(), &ks);
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    let put = |name: &str, content: &[u8], aged: bool| {
        std::fs::write(d.path().join(name), content).unwrap();
        if aged {
            std::fs::File::options().write(true).open(d.path().join(name)).unwrap().set_modified(old).unwrap();
        }
    };
    put(".vault.bin.tmp-12-ab", &bytes, true);
    put("~RF7f.TMP", &bytes, true);
    put(".vault.bin.tmp-13-cd", &bytes, false);
    put(".vault.bin.tmp-14-ef", b"not a vault file", true);
    put(".connections.json.tmp-15-aa", &bytes, true);
    // held by a writer: nothing is removed, and the call does not wait
    let lock = std::fs::File::options().read(true).write(true).open(d.path().join("vault.lock")).unwrap();
    lock.lock().unwrap();
    let t = Instant::now();
    assert_eq!(VaultFile::remove_stale_temporaries(d.path()), 0);
    assert!(t.elapsed() < std::time::Duration::from_secs(2));
    lock.unlock().unwrap();
    assert_eq!(VaultFile::remove_stale_temporaries(d.path()), 2);
    assert_eq!(files(d.path()), vec![".connections.json.tmp-15-aa", ".vault.bin.tmp-13-cd", ".vault.bin.tmp-14-ef", "vault.bin", "vault.lock"]);
}
