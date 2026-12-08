//! The passphrase switch in the app.
//! Every test of this file names its key store: [`run_with_store`] (the test key store, on
//! every system) or [`run_without_store`] (no store, also on Windows). None reaches the OS
//! store, and none uses another runner ([`every_test_of_this_file_names_its_store`]).

use crate::vault_env::*;

/// The leak oracle of this file's typed values.
const CANARY: &str = "zq7canary";
/// A key as pasted into Add Key.
const KEY: &str = "sk-zq7canary-Q2xV9pLmN4tR8sWkY1zB6cH3dF7gJ0aE5";
const ADDRESS: &str = "https://api.example.test/v1";

/// With the test key store a scripted run makes a key-store vault, on every system: Add Key on
/// a folder with no vault writes the vault, its key is the store's item (32 bytes, 44 in
/// base64), and the switch is offered.
#[test]
fn a_scripted_run_with_the_fake_store_makes_a_key_store_vault() {
    let e = env();
    let s = format!(
        "{SHOWN}{}cmd vault.addKey\nwait-for 5000 /vault/quick/focus == \"name\"\nsettle\ntext stage-azure\nkey tab\ntext {ADDRESS}\nkey tab\ntext {KEY}\nsettle\nkey enter\nwait-for 15000 /vault/counts/templates == 1\nwait-for 15000 /vault/file/state == \"open\"\n{}",
        dump(&e, "before.json"),
        dump(&e, "after.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let b = &state(&e, "before.json")["vault"];
    assert_eq!(b["file"]["state"], "none", "{b}");
    assert_eq!(b["file"]["setup"], "keystore", "{b}");
    assert_eq!(b["storeOffered"], true, "the test key store is offered on every system: {b}");
    let a = &state(&e, "after.json")["vault"];
    assert_eq!(a["keyStore"], "test");
    assert_eq!(a["osKeyStoreCalls"], 0);
    assert_eq!(a["file"]["kind"], "keystore", "{a}");
    assert_eq!(a["storeOffered"], true);
    assert_eq!(store_item(&e).map(|v| v.len()), Some(44), "the vault key is the store's item");
    assert_eq!(legacy_item(&e), None, "a new vault writes only the current item");
    for text in [out, std::fs::read_to_string(e.root.join("after.json")).unwrap()] {
        assert!(!text.contains(CANARY), "no key in the output or the dump");
    }
}

/// With no store the vault is a passphrase vault and nothing of the switch is offered, on
/// every system: on Windows too, where the run builds no store at all.
#[test]
fn with_no_store_the_vault_is_passphrase_only_on_every_system() {
    let e = env();
    let (code, out) = run_without_store(&e, &format!("{REFRESH}{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let a = &state(&e, "a.json")["vault"];
    assert_eq!(a["keyStore"], "test");
    assert_eq!(a["osKeyStoreCalls"], 0);
    assert_eq!(a["file"]["state"], "none", "{a}");
    assert_eq!(a["file"]["setup"], "passphrase", "{a}");
    assert_eq!(a["storeOffered"], false, "no store, nothing offered: {a}");
    assert!(!test_keystore_dir(&e).exists(), "no store was written");

    // a key-store vault made earlier: still not offered, and the store is not read
    seed_key_store_vault(&e);
    let (code, out) = run_without_store(&e, &format!("{REFRESH}{}", dump(&e, "b.json")));
    assert_eq!(code, 0, "{out}");
    let b = &state(&e, "b.json")["vault"];
    assert_eq!(b["file"]["kind"], "keystore", "{b}");
    assert_eq!(b["storeOffered"], false, "{b}");
    assert_ne!(b["file"]["state"], "open", "{b}");
}

/// Every test of this file runs the app through [`run_with_store`] or
/// [`run_without_store`]: read from this file's own source, no other runner of `vault_env`
/// (the plain one leaves the store to the system: on Windows the default test store).
#[test]
fn every_test_of_this_file_names_its_store() {
    let src = include_str!("protect.rs");
    let allowed = [concat!("run_with", "_store"), concat!("run_without", "_store")];
    let mut calls = 0;
    let bytes = src.as_bytes();
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    for (i, _) in src.match_indices("run") {
        if i > 0 && word(bytes[i - 1]) {
            continue;
        }
        let end = i + src[i..].bytes().take_while(|b| word(*b)).count();
        let name = &src[i..end];
        if name != "run" && !name.starts_with("run_") {
            continue;
        }
        let rest = src[end..].trim_start();
        if !rest.starts_with('(') {
            continue;
        }
        assert!(allowed.contains(&name), "this file calls {name}(: every test names its store");
        calls += 1;
    }
    assert!(calls >= 3, "the scan saw the runners ({calls})");
}
