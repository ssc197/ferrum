//! The key store of a scripted run (`vault::test_store`): a debug build run by a script never
//! builds the OS store, on any system. Its dump says which store the service holds ("test"),
//! and the store is per directory, so the harness and two processes of the app share one.

use crate::vault_env::*;
use serde_json::json;

const KEY: &str = "sk-0123456789abcdef";

fn keys() -> [(&'static str, &'static [(&'static str, &'static str)]); 1] {
    [("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", KEY)])]
}

/// The original bug: a scripted run on Windows wrote the vault key into Credential Manager.
/// Every scripted run holds a test store, with or without `FERRUM_TEST_KEYSTORE`; without
/// it there is a store on Windows only (where the harness seeds key-store vaults).
#[test]
fn a_scripted_run_never_holds_the_os_key_store() {
    let e = env();
    let (code, out) = run(&e, &format!("{REFRESH}{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let a = &state(&e, "a.json")["vault"];
    assert_eq!(a["keyStore"], "test", "the variable is not set: still the test store");
    assert_eq!(a["osKeyStoreCalls"], 0, "the probe never called the OS store");
    assert_eq!(a["file"]["state"], "none");
    assert_eq!(a["file"]["setup"], if cfg!(windows) { "keystore" } else { "passphrase" }, "{a}");
    assert!(!test_keystore_dir(&e).exists(), "a probe writes nothing");

    let ks = e.root.join("ks");
    for (var, setup) in [("none", "passphrase"), (ks.to_str().unwrap(), "keystore")] {
        let (code, out) = run_with_env(&e, &format!("{REFRESH}{}", dump(&e, "b.json")), &[("FERRUM_TEST_KEYSTORE", var)]);
        assert_eq!(code, 0, "{out}");
        let b = &state(&e, "b.json")["vault"];
        assert_eq!(b["keyStore"], "test", "{var}");
        assert_eq!(b["osKeyStoreCalls"], 0, "{var}");
        assert_eq!(b["file"]["setup"], setup, "{var}: {b}");
    }
}

/// The vault the harness made with the test store in `ks` opens in one process of the app
/// and then in another (two windows on one vault), with no prompt; a process given another
/// directory has no key for it.
#[test]
fn every_process_of_a_test_shares_its_key_store() {
    let e = env();
    let ks = e.root.join("ks");
    seed_key_store(&e, &ks, &[catalogs_template("http://127.0.0.1:9")], &keys());
    assert!(ks.join("current").is_file(), "the harness's key is in the test store");
    let ks_var = ks.to_string_lossy().into_owned();
    let open = format!(
        "{REFRESH}{}{}wait-for 60000 /vault/tests/running == false\nwait-for 15000 /vault/file/state == \"open\"\n{}",
        dump(&e, "locked.json"),
        cmd("vault.test", json!({"key": "i:catalogs/catalog/stage"})),
        dump(&e, "open.json")
    );
    for window in ["first", "second"] {
        let (code, out) = run_with_env(&e, &open, &[("FERRUM_TEST_KEYSTORE", &ks_var)]);
        assert_eq!(code, 0, "{window} window: {out}");
        let l = &state(&e, "locked.json")["vault"];
        assert_eq!(l["file"]["kind"], "keystore", "{window}: {l}");
        assert_eq!(l["unlock"]["asking"], serde_json::Value::Null);
        let o = &state(&e, "open.json")["vault"];
        assert_eq!(o["keyStore"], "test");
        assert_eq!(o["osKeyStoreCalls"], 0);
        assert_eq!(o["file"]["state"], "open", "{window} window");
        let text = std::fs::read_to_string(e.root.join("open.json")).unwrap();
        assert!(!text.contains(KEY), "no key in the dump");
        std::fs::remove_file(e.root.join("open.json")).unwrap();
    }

    // another directory: an empty store, so the vault does not open
    let other = e.root.join("other-ks");
    let s = format!("{REFRESH}{}wait-for 60000 /vault/tests/running == false\nwait 500\n{}", cmd("vault.test", json!({"key": "i:catalogs/catalog/stage"})), dump(&e, "c.json"));
    let (code, out) = run_with_env(&e, &s, &[("FERRUM_TEST_KEYSTORE", &other.to_string_lossy())]);
    assert_eq!(code, 0, "{out}");
    let c = &state(&e, "c.json")["vault"];
    assert_eq!(c["keyStore"], "test");
    assert_eq!(c["osKeyStoreCalls"], 0);
    assert_ne!(c["file"]["state"], "open", "{c}");
    assert!(ks.join("current").is_file(), "the first store is untouched");
}

/// No file of the app's tests builds or calls the OS store (the `vault_env` harness once
/// built the OS store type on Windows and deleted its items in `Drop`): read from the sources, so
/// it holds on a system where that branch is not compiled.
#[test]
fn no_test_of_the_app_names_the_os_store() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut stack = vec![root];
    let mut seen = 0;
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "rs") {
                seen += 1;
                let text = std::fs::read_to_string(&p).unwrap();
                // (this file names them only inside the split strings below); bare tokens, so an
                // alias (`use ..::keystore as ks`) or a space before `(` does not slip through
                for word in [concat!("OsKey", "Store"), concat!("ferrum_platform::", "keystore"), concat!("Migrating", "KeyStore")] {
                    assert!(!text.contains(word), "{} names {word}", p.display());
                }
            }
        }
    }
    assert!(seen > 50, "the test sources were read ({seen})");
}

/// A `FERRUM_TEST_KEYSTORE` in the shell that runs the tests never reaches an app process the
/// harness starts: removed unless the test sets it.
#[test]
fn the_harness_removes_an_inherited_test_store_variable() {
    let e = env();
    let var = std::ffi::OsStr::new("FERRUM_TEST_KEYSTORE");
    let of = |cmd: &std::process::Command| cmd.get_envs().find(|(k, _)| *k == var).map(|(_, v)| v.map(|v| v.to_os_string()));
    let plain = app_command(&e, "settle\n", false, true, &[]);
    assert_eq!(of(&plain), Some(None), "removed when the test does not set it");
    let set = app_command(&e, "settle\n", false, true, &[("FERRUM_TEST_KEYSTORE", "none")]);
    assert_eq!(of(&set), Some(Some("none".into())), "the test's own value");
}
