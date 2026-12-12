//! The passphrase switch in the app.
//! Every test of this file names its key store: [`run_with_store`] (the test key store, on
//! every system) or [`run_without_store`] (no store, also on Windows). None reaches the OS
//! store, and none uses another runner ([`every_test_of_this_file_names_its_store`]).

use crate::vault_env::*;
use ferrum::vault::protect as p;
use ferrum_vault::model::Reference;
use ferrum_vault::secret::{SecretId, SecretValue};
use ferrum_vault::vault_file::{KeyKind, Unlock, VaultFile};
use serde_json::{Value, json};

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
        "{SHOWN}{}cmd vault.addKey\nwait-for 5000 /vault/quick/focus == \"name\"\nsettle\ntext staging-api\nkey tab\ntext {ADDRESS}\nkey tab\ntext {KEY}\nsettle\nkey enter\nwait-for 15000 /vault/counts/templates == 1\nwait-for 15000 /vault/file/state == \"open\"\n{}",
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

/// Every test of this file runs the app through [`run_with_store`], [`run_without_store`] or
/// [`run_guest_with_store`] (two windows, each with its store named): read from this file's own
/// source, no other runner of `vault_env` (the plain one leaves the store to the system: on
/// Windows the default test store), and nothing that starts a process another way (the harness's
/// command builder, the process module of std, the common output runner, the binary's path).
#[test]
fn every_test_of_this_file_names_its_store() {
    let src = include_str!("protect.rs");
    let allowed = [concat!("run_with", "_store"), concat!("run_without", "_store"), concat!("run_guest", "_with_store")];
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
    // (a test that drives the app without a runner of `vault_env`)
    for other in [concat!("app_", "command"), concat!("std::", "process"), concat!("Command::", "new"), concat!("common", "::"), concat!("output", "("), concat!("env!(\"CARGO_", "BIN_EXE")] {
        assert!(!src.contains(other), "this file starts the app without naming its store: {other}");
    }
}

// --- the status row, Require a Passphrase, Try Again, no nag ------------------------

/// The passphrase the tests type (the canary in it).
const PASSPHRASE: &str = "zq7canary horse battery staple";
/// A seeded key's secret (the canary in it).
const SECRET: &str = "sk-zq7canary-1-0123456789";
/// The first new-passphrase prompt's message.
const NEW_PROMPT: &str = "New vault passphrase (at least 8 characters)";

/// The store's name in this build's texts.
fn store() -> &'static str {
    p::store_name(cfg!(windows))
}

fn unlocks() -> String {
    "Unlocks with your passphrase.".into()
}

fn kept() -> String {
    format!("Key kept in {}.", store())
}

fn new_vault() -> String {
    format!("A new vault's key is kept in {}.", store())
}

/// Waits for the secret step `what` (`set`, `repeat`, `unlock`).
fn asking(what: &str) -> String {
    format!("wait-for 5000 /vault/unlock/asking == \"{what}\"\nwait-for 5000 /quickInput/mode == \"secret\"\n")
}

/// The open dialog answered with its first button: past the input guard, a focus move, Enter.
const DIALOG_OK: &str = "wait-for 5000 /modal != null\nadvance 500\nkey tab\nkey enter\n";

/// Require a Passphrase... from the palette command, the dialog confirmed, the passphrase twice;
/// waits until the vault is a passphrase vault.
fn turn_on() -> String {
    format!(
        "cmd vault.requirePassphrase\n{DIALOG_OK}{}text {PASSPHRASE}\nkey enter\n{}text {PASSPHRASE}\nkey enter\nwait-for 30000 /vault/file/kind == \"passphrase\"\nsettle\n",
        asking("set"),
        asking("repeat")
    )
}

/// The view's tree painted.
const PAINTED: &str = "wait-for 15000 /vault/tree/painted > 0\nsettle\n";

/// Opens a key-store vault: Add key saves a key `name` (the store gives the vault's key; a
/// key-store vault opens at the first command that needs it, and Unlock does not ask).
fn add_key(name: &str) -> String {
    format!(
        "cmd vault.addKey\nwait-for 5000 /vault/quick/focus == \"name\"\nsettle\ntext {name}\nkey tab\ntext {ADDRESS}\nkey tab\ntext {KEY}\nsettle\nkey enter\nwait-for 15000 /vault/quick == null\nwait-for 15000 /vault/file/state == \"open\"\nsettle\n"
    )
}

/// The banner's sentences of the dump `name`.
fn banner(e: &Env, name: &str) -> Vec<String> {
    state(e, name)["vault"]["unlock"]["banner"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

/// The status bar item's tooltip in the dump `name`.
fn tooltip(e: &Env, name: &str) -> String {
    state(e, name)["statusTooltips"]["status.vault"].as_str().unwrap_or_default().to_string()
}

/// The toasts of the dump `name` as (level, message).
fn toasts(e: &Env, name: &str) -> Vec<(String, String)> {
    state(e, name)["toasts"].as_array().map(|a| a.iter().map(|t| (t["level"].as_str().unwrap_or_default().to_string(), t["message"].as_str().unwrap_or_default().to_string())).collect()).unwrap_or_default()
}

/// The texts one paint drew (`dump-painted`).
fn painted_texts(e: &Env, name: &str) -> Vec<String> {
    let t = std::fs::read_to_string(e.root.join(name)).unwrap_or_default();
    let v: Value = serde_json::from_str(&t).unwrap_or(Value::Null);
    v.as_array().map(|a| a.iter().filter(|x| x["kind"] == "text").filter_map(|x| x["text"].as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn painted(e: &Env, name: &str) -> String {
    format!("dump-painted {}\n", e.root.join(name).display())
}

/// The vault file's bytes.
fn vault_bin(e: &Env) -> Vec<u8> {
    std::fs::read(vault_dir(e).join("vault.bin")).unwrap_or_default()
}

/// The vault's form as its header says.
fn file_kind(e: &Env) -> Option<KeyKind> {
    VaultFile::probe(&vault_dir(e)).expect("probe")
}

/// A key-store vault holding one catalogs key (its secret the canary), its key in the store.
fn seed_one_key(e: &Env) {
    seed_key_store(e, &test_keystore_dir(e), &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", SECRET)])]);
}

/// Nothing of the feature changed: a key-store vault with the store's item as it was.
fn unchanged(e: &Env, item: &Option<Vec<u8>>, bin: &[u8]) {
    assert_eq!(file_kind(e), Some(KeyKind::KeyStore), "still a key-store vault");
    assert_eq!(&store_item(e), item, "the store's item is untouched");
    assert_eq!(vault_bin(e), bin, "vault.bin is untouched");
    assert!(!vault_dir(e).join("vault.bin.rekey").exists(), "no pending file");
}

/// The status row is the first banner row and in the status item's tooltip, for every form
/// (no status row for a locked vault); with no store offered there is none.
#[test]
fn the_status_row_always_says_how_the_vault_unlocks() {
    let e = env();
    let (code, out) = run_with_store(&e, &format!("{SHOWN}{PAINTED}{}", dump(&e, "none.json")));
    assert_eq!(code, 0, "{out}");
    let n = state(&e, "none.json");
    assert_eq!(n["vault"]["file"]["state"], "none", "{}", n["vault"]["file"]);
    assert_eq!(banner(&e, "none.json"), [new_vault()], "no vault yet: where its key will go");
    assert!(tooltip(&e, "none.json").ends_with(&new_vault()), "{}", tooltip(&e, "none.json"));
    assert_eq!(n["vault"]["protect"]["status"], json!(new_vault()));
    assert_eq!(n["vault"]["tree"]["list"][0]["kind"], "Status", "the first row of the view: {}", n["vault"]["tree"]["list"]);

    seed_key_store_vault(&e);
    let s = format!(
        "{REFRESH}{}{}{}{}{}cmd vault.lock\nwait-for 15000 /vault/file/state == \"locked\"\n{}",
        dump(&e, "ks-locked.json"),
        add_key("staging-api"),
        dump(&e, "ks-open.json"),
        turn_on(),
        dump(&e, "pp-open.json"),
        dump(&e, "pp-locked.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    for (name, st, want, rest) in [
        ("ks-locked.json", "locked", kept(), vec![]),
        ("ks-open.json", "open", kept(), vec![]),
        // an open passphrase vault: Lock right on the row; locked: the row says so and offers Unlock
        ("pp-open.json", "open", unlocks(), vec![p::LOCK_LINK.to_string()]),
        ("pp-locked.json", "locked", unlocks(), vec!["Unlock...".to_string()]),
    ] {
        let d = state(&e, name);
        assert_eq!(d["vault"]["file"]["state"], st, "{name}");
        let first = if name == "pp-locked.json" { p::LOCKED_PASSPHRASE.to_string() } else { want.clone() };
        let mut b = vec![first];
        b.extend(rest);
        assert_eq!(banner(&e, name), b, "{name}: the status row first");
        assert!(tooltip(&e, name).contains(&want), "{name}: {}", tooltip(&e, name));
        assert_eq!(d["vault"]["protect"]["status"], json!(want), "{name}");
    }

    // no store: no row, no sentence in the tooltip (a passphrase vault, and no vault)
    let (code, out) = run_without_store(&e, &format!("{REFRESH}{}", dump(&e, "nostore.json")));
    assert_eq!(code, 0, "{out}");
    assert_eq!(banner(&e, "nostore.json"), ["The vault is locked.", "Unlock..."]);
    assert_eq!(state(&e, "nostore.json")["vault"]["protect"]["status"], Value::Null);
    let e2 = env();
    let (code, out) = run_without_store(&e2, &format!("{REFRESH}{}", dump(&e2, "nostore2.json")));
    assert_eq!(code, 0, "{out}");
    assert_eq!(banner(&e2, "nostore2.json"), [ferrum::vault::unlock::NO_KEYRING_BANNER, ferrum::vault::unlock::SET_LINK]);
    for (env, name) in [(&e, "nostore.json"), (&e2, "nostore2.json")] {
        let t = tooltip(env, name);
        for s in [unlocks(), kept(), new_vault()] {
            assert!(!t.contains(&s), "{name}: {t}");
        }
    }
}

/// The words of the feature in what the user sees: the banner, the toasts, a dialog, the status
/// item's tooltip (less the Lock note) and what was painted.
fn feature_words(e: &Env, dumps: &[&str], paints: &[&str]) -> Vec<String> {
    let mut seen = Vec::new();
    let says = |t: &str| t.to_lowercase().contains("passphrase") || t.contains("Require");
    for d in dumps {
        let s = state(e, d);
        for b in banner(e, d) {
            if says(&b) {
                seen.push(format!("{d} banner: {b}"));
            }
        }
        for (_, m) in toasts(e, d) {
            if says(&m) {
                seen.push(format!("{d} toast: {m}"));
            }
        }
        if !s["modal"].is_null() {
            seen.push(format!("{d} modal: {}", s["modal"]["message"]));
        }
        let t = tooltip(e, d).replace(ferrum::vault::unlock::LOCK_NOTE, "");
        if says(&t) {
            seen.push(format!("{d} tooltip: {t}"));
        }
    }
    for pn in paints {
        for t in painted_texts(e, pn) {
            if says(&t) {
                seen.push(format!("{pn} painted: {t}"));
            }
        }
    }
    seen
}

/// The no-nag test: a key-store vault over a session (the view, Add key, lock, unlock, a
/// restart) shows the status row and nothing else of the feature: no banner row, notice, toast or
/// dialog; "passphrase" and "Require" are only in the menu (and the Lock note on Windows).
/// The Add key form, the Agent Mode row and the drift row with Review and Restore (an address
/// changed before the restart) say nothing about it.
#[test]
fn a_key_store_vault_shows_nothing_else_about_the_feature() {
    let e = env();
    let s = format!(
        "{SHOWN}{PAINTED}{}{}cmd vault.addKey\nwait-for 5000 /vault/quick/focus == \"name\"\nsettle\ntext staging-api\nkey tab\ntext {ADDRESS}\nkey tab\ntext {KEY}\nsettle\n{}key enter\nwait-for 15000 /vault/counts/templates == 1\nwait-for 15000 /vault/file/state == \"open\"\nsettle\n{}{}click-at /vault/tree/actions/3/rect\nsettle\n{}key escape\nsettle\ncmd vault.lock\nwait-for 15000 /vault/file/state == \"locked\"\nsettle\n{}{}{}{}",
        dump(&e, "s0.json"),
        painted(&e, "p0.json"),
        painted(&e, "p1.json"),
        dump(&e, "s1.json"),
        painted(&e, "p2.json"),
        dump(&e, "menu.json"),
        dump(&e, "s2.json"),
        painted(&e, "p3.json"),
        add_key("second-key"),
        dump(&e, "s3.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "s1.json")["vault"]["file"]["kind"], "keystore", "Add key made a key-store vault");
    // an address changed outside Ferrum: the restart shows the drift row, Review and
    // Restore, which say nothing of the feature either (the save Add key tries there opens the
    // vault and is refused until the review: the form says so, without a word of the feature)
    let mut c = connections_json(&e);
    c["templates"][0]["base_url"] = json!("https://other.example.test/v1");
    write_connections_json(&e, &c);
    // the restart
    let (code, out2) = run_with_store(
        &e,
        &format!(
            "{SHOWN}{PAINTED}{}{}cmd vault.addKey\nwait-for 5000 /vault/quick/focus == \"name\"\nsettle\ntext third-key\nkey tab\ntext {ADDRESS}\nkey tab\ntext {KEY}\nsettle\nkey enter\nwait-for 15000 /vault/file/state == \"open\"\nwait-for 15000 /vault/drift != []\nwait-for 15000 /vault/quick/failure != null\nclick-at /vault/quick/cancel/rect\nwait-for 5000 /vault/quick == null\n{PAINTED}{}{}",
            dump(&e, "s4.json"),
            painted(&e, "p4.json"),
            dump(&e, "s5.json"),
            painted(&e, "p5.json")
        ),
    );
    assert_eq!(code, 0, "{out2}");

    assert_eq!(banner(&e, "s0.json"), [new_vault()]);
    let drift = [kept(), ferrum::vault::unlock::CHANGED_ROW.to_string(), ferrum::vault::unlock::REVIEW_LINK.to_string(), ferrum::vault::unlock::RESTORE_LINK.to_string()];
    assert_eq!(banner(&e, "s5.json"), drift, "the drift row and both links after the restart");
    assert!(painted_texts(&e, "p5.json").iter().any(|t| t.contains("Restore")), "the Restore link was painted: {:?}", painted_texts(&e, "p5.json"));
    for d in ["s1.json", "s2.json", "s3.json", "s4.json", "s5.json"] {
        // s5's banner is the drift one, checked above
        if d != "s5.json" {
            assert_eq!(banner(&e, d), [kept()], "{d}: the status row only");
        }
        let n = state(&e, d)["notifications"].clone();
        assert!(n.as_array().is_some_and(|a| a.iter().all(|m| !m.as_str().unwrap_or_default().to_lowercase().contains("passphrase"))), "{d}: {n}");
    }
    let seen = feature_words(&e, &["s0.json", "s1.json", "s2.json", "s3.json", "s4.json", "s5.json"], &["p0.json", "p1.json", "p2.json", "p3.json", "p4.json", "p5.json"]);
    assert!(seen.is_empty(), "the feature was shown: {seen:#?}");
    assert!(!painted_texts(&e, "p1.json").is_empty() && !painted_texts(&e, "p4.json").is_empty(), "the checks read painted text");
    // the one place it is offered: the "..." menu
    let menu = state(&e, "menu.json")["contextMenu"].clone();
    assert!(menu.as_array().is_some_and(|m| m.iter().any(|x| x == p::REQUIRE_TITLE)), "{menu}");
    for o in [out, out2] {
        assert!(!o.to_lowercase().contains("passphrase"), "the log says nothing of it: {o}");
    }
}

/// Require a Passphrase... is offered for a key-store vault or no vault where a store is offered,
/// between the templates' entries and Clear Log; never for a passphrase vault, nor without a store.
#[test]
fn the_menu_offers_require_a_passphrase_for_a_key_store_vault_only() {
    let e = env();
    let menu_click = "click-at /vault/tree/actions/3/rect\nsettle\n";
    let (code, out) = run_with_store(&e, &format!("{SHOWN}{PAINTED}{menu_click}{}key escape\n", dump(&e, "none.json")));
    assert_eq!(code, 0, "{out}");
    let n = state(&e, "none.json");
    assert_eq!(n["vault"]["protect"]["offered"], json!([p::REQUIRE_TITLE]));
    assert_eq!(n["contextMenu"], json!(["Add Key...", "Add Template with Projects...", p::REQUIRE_TITLE, "Clear Log", "Refresh"]));

    seed_key_store_vault(&e);
    let s = format!(
        "{SHOWN}{PAINTED}{}{}{PAINTED}{menu_click}{}key escape\nsettle\n{}{PAINTED}{menu_click}{}key escape\n",
        dump(&e, "ks-locked.json"),
        add_key("staging-api"),
        dump(&e, "ks-open.json"),
        turn_on(),
        dump(&e, "pp-open.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "ks-locked.json")["vault"]["protect"]["offered"], json!([p::REQUIRE_TITLE]));
    let o = state(&e, "ks-open.json");
    assert_eq!(o["vault"]["protect"]["offered"], json!([p::REQUIRE_TITLE, "Lock"]));
    assert_eq!(o["contextMenu"], json!(["Add Key...", "Add Template with Projects...", p::REQUIRE_TITLE, "Lock", "Clear Log", "Refresh"]));
    let pp = state(&e, "pp-open.json");
    // A passphrase vault where a store is offered also gets Stop
    // Requiring a Passphrase..., first,
    // and Lock When Idle... for the open passphrase vault, before Lock
    assert_eq!(pp["vault"]["protect"]["offered"], json!([p::STOP_TITLE, "Change Passphrase...", p::LOCK_IDLE_TITLE, "Lock"]));
    assert_eq!(pp["contextMenu"], json!(["Add Key...", "Add Template with Projects...", p::STOP_TITLE, "Change Passphrase...", p::LOCK_IDLE_TITLE, "Lock", "Clear Log", "Refresh"]));

    // no store offered: never Require, for a passphrase vault and for no vault
    let (code, out) = run_without_store(&e, &format!("{REFRESH}{}", dump(&e, "nostore.json")));
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "nostore.json")["vault"]["protect"]["offered"], json!(["Change Passphrase..."]));
    let e2 = env();
    let (code, out) = run_without_store(&e2, &format!("{REFRESH}{}", dump(&e2, "nostore2.json")));
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e2, "nostore2.json")["vault"]["protect"]["offered"], json!([]));
}

/// Turning it on keeps every key and the sealed copy, the vault opens with the passphrase only,
/// and the store holds no item of it any more; the done notice says so.
#[test]
fn turning_it_on_keeps_the_keys_and_empties_the_store() {
    let e = env();
    seed_one_key(&e);
    assert!(store_item(&e).is_some());
    let (code, out) = run_with_store(&e, &format!("{REFRESH}{}{}", turn_on(), dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["file"]["state"], "open", "the vault stays unlocked");
    assert_eq!(a["vault"]["file"]["kind"], "passphrase");
    assert_eq!(toasts(&e, "a.json"), [("Info".to_string(), p::on_removed(store()))]);
    assert_eq!(store_item(&e), None, "the store's item is gone");
    assert_eq!(legacy_item(&e), None);
    assert_eq!(file_kind(&e), Some(KeyKind::Passphrase));
    let names: Vec<String> = std::fs::read_dir(vault_dir(&e)).unwrap().flatten().map(|f| f.file_name().to_string_lossy().into_owned()).collect();
    assert!(!names.iter().any(|n| n.contains("rekey") || n.contains("passphrase-kept") || n.contains(".tmp-")), "{names:?}");
    // the keys, with the library: the passphrase opens it, the store does not
    let pass = SecretValue::from_str_copy(PASSPHRASE);
    let v = VaultFile::open(&vault_dir(&e), Unlock::Passphrase(&pass)).expect("the passphrase opens the vault");
    let r = Reference::parse("catalogs/catalog/stage").unwrap();
    assert_eq!(v.get(&SecretId::conn(&r, "secret_key")).map(|s| s.expose().to_string()).as_deref(), Some(SECRET));
    assert_eq!(v.get(&SecretId::conn(&r, "public_key")).map(|s| s.expose().to_string()).as_deref(), Some("pk-0123456789"));
    assert!(v.sealed().is_some_and(|s| s.templates.contains_key("catalogs") && s.instances.contains_key("catalogs/catalog/stage")), "the sealed copy is kept");
    let ks = ferrum::vault::test_store::FileKeyStore::new(&test_keystore_dir(&e));
    assert!(VaultFile::open(&vault_dir(&e), Unlock::KeyStore(&ks)).is_err(), "the store opens nothing");
}

/// The dialog says what the passphrase does not protect; Cancel is the default and Enter at once
/// does nothing (the default button confirms).
#[test]
fn the_dialog_says_what_it_does_not_protect() {
    let e = env();
    seed_key_store_vault(&e);
    let (item, bin) = (store_item(&e), vault_bin(&e));
    let s = format!(
        "{REFRESH}cmd vault.requirePassphrase\nwait-for 5000 /modal != null\n{}key enter\nsettle\n{}advance 500\nkey enter\nsettle\nwait 300\n{}",
        dump(&e, "m.json"),
        dump(&e, "guard.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let m = &state(&e, "m.json")["modal"];
    assert_eq!(m["message"], p::ON_TITLE);
    assert_eq!(m["detail"], json!(p::on_detail(store(), true)));
    let detail = m["detail"].as_str().unwrap_or_default();
    for said in ["does not protect the keys while the vault is unlocked", "replace the vault file", "A lost passphrase cannot be recovered", "older copy of vault.bin", "Settings confirmed before now"] {
        assert!(detail.contains(said), "the detail says {said:?}: {detail}");
    }
    assert_eq!(m["buttons"], json!([p::CHOOSE, "Cancel"]));
    assert_eq!(m["default"], "Cancel");
    assert_eq!(m["selected"], "Cancel");
    let g = state(&e, "guard.json");
    assert!(g["quickInput"].is_null() && g["vault"]["unlock"]["asking"].is_null(), "Enter at once never confirms (at most the default, Cancel)");
    let b = state(&e, "b.json");
    assert!(b["modal"].is_null(), "Enter after the guard: the default, Cancel");
    assert!(b["quickInput"].is_null(), "no prompt opened");
    assert_eq!(b["vault"]["unlock"]["asking"], Value::Null);
    unchanged(&e, &item, &bin);
}

/// Cancel or Escape at the dialog or at either prompt changes nothing and says nothing.
#[test]
fn cancel_and_escape_change_nothing() {
    let e = env();
    seed_key_store_vault(&e);
    let (item, bin) = (store_item(&e), vault_bin(&e));
    let s = format!(
        "{REFRESH}cmd vault.requirePassphrase\nwait-for 5000 /modal != null\nadvance 500\nkey escape\nsettle\n{}\
         cmd vault.requirePassphrase\n{DIALOG_OK}{}key escape\nsettle\n{}\
         cmd vault.requirePassphrase\n{DIALOG_OK}{}text {PASSPHRASE}\nkey enter\n{}key escape\nsettle\nwait 300\n{}",
        dump(&e, "a.json"),
        asking("set"),
        dump(&e, "b.json"),
        asking("set"),
        asking("repeat"),
        dump(&e, "c.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    for d in ["a.json", "b.json", "c.json"] {
        let x = state(&e, d);
        assert!(x["modal"].is_null() && x["quickInput"].is_null(), "{d}: closed");
        assert_eq!(x["vault"]["file"]["kind"], "keystore", "{d}");
        assert_eq!(x["notifications"], json!([]), "{d}: nothing said");
        assert_eq!(x["vault"]["unlock"]["asking"], Value::Null, "{d}");
    }
    unchanged(&e, &item, &bin);
}

/// Two different passphrases say so and ask again from the first; nothing changes.
#[test]
fn mismatched_passphrases_ask_again_and_change_nothing() {
    let e = env();
    seed_key_store_vault(&e);
    let (item, bin) = (store_item(&e), vault_bin(&e));
    let s = format!(
        "{REFRESH}cmd vault.requirePassphrase\n{DIALOG_OK}{}text {PASSPHRASE}\nkey enter\n{}text zq7canary second passphrase 26\nkey enter\n{}{}key escape\nsettle\nwait 300\n{}",
        asking("set"),
        asking("repeat"),
        asking("set"),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["notifications"], json!(["The passphrases do not match."]));
    assert_eq!(a["quickInput"]["message"], NEW_PROMPT, "the first prompt again");
    assert_eq!(a["quickInput"]["len"], 0);
    let b = state(&e, "b.json");
    assert!(b["quickInput"].is_null());
    assert_eq!(b["vault"]["file"]["kind"], "keystore");
    unchanged(&e, &item, &bin);
}

/// A passphrase under 8 characters is refused in the prompt, which stays.
#[test]
fn a_short_passphrase_is_refused_in_the_prompt() {
    let e = env();
    seed_key_store_vault(&e);
    let (item, bin) = (store_item(&e), vault_bin(&e));
    let s = format!("{REFRESH}cmd vault.requirePassphrase\n{DIALOG_OK}{}text sevench\nkey enter\nwait 200\n{}", asking("set"), dump(&e, "a.json"));
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let msg = a["quickInput"]["message"].as_str().unwrap_or_default();
    assert!(msg.contains("at least 8 characters") && msg != NEW_PROMPT, "the reason replaced the message: {msg}");
    assert_eq!(a["quickInput"]["mode"], "secret", "the prompt stays");
    assert_eq!(a["vault"]["unlock"]["asking"], "set");
    unchanged(&e, &item, &bin);
}

/// A store that cannot delete the old key: the vault needs the passphrase all the same, the
/// Warning says the key is still there (never "removed"), a banner row with Try Again stays; once
/// the store works, Try Again removes it and the row goes (the done notice whatever
/// happened).
#[test]
fn a_failed_delete_is_said_plainly_and_try_again_finishes() {
    let e = env();
    seed_key_store_vault(&e);
    store_fault(&e, "delete", true);
    let s = format!(
        "{SHOWN}{}wait-for 15000 /vault/protect/leftover == true\nsettle\n{}{PAINTED}{}wait 3000\ncmd vault.removeLeftoverKey\nwait-for 15000 /vault/protect/leftover == false\nsettle\n{}",
        turn_on(),
        dump(&e, "a.json"),
        dump(&e, "go.json"),
        dump(&e, "b.json")
    );
    let (code, out) = std::thread::scope(|sc| {
        let h = sc.spawn(|| run_with_store(&e, &s));
        // the store works again once the leftover was shown (the script waits 3 s for it)
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while !e.root.join("go.json").exists() && !h.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        store_fault(&e, "delete", false);
        h.join().unwrap()
    });
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["file"]["kind"], "passphrase");
    let lead = format!("The vault now needs your passphrase, but its old key could not be removed from {} (", store());
    let warned: Vec<(String, String)> = toasts(&e, "a.json").into_iter().filter(|(_, m)| m.starts_with(&lead)).collect();
    assert_eq!(warned.len(), 1, "{:?}", toasts(&e, "a.json"));
    assert_eq!(warned[0].0, "Warning");
    assert!(warned[0].1.ends_with("or choose Try Again."), "{}", warned[0].1);
    let n = a["notifications"].to_string();
    assert!(!n.contains("was removed"), "never said removed: {n}");
    assert_eq!(banner(&e, "a.json"), [unlocks(), p::LOCK_LINK.to_string(), warned[0].1.clone(), p::TRY_AGAIN_LINK.to_string()]);
    let rows = state(&e, "go.json")["vault"]["tree"]["list"].clone();
    let link = rows.as_array().and_then(|r| r.iter().find(|x| x["label"] == p::TRY_AGAIN_LINK)).cloned().unwrap_or(Value::Null);
    assert_eq!(link["key"], "link:vault.removeLeftoverKey", "the row's link runs Try Again: {rows}");
    assert_eq!(a["vault"]["protect"]["leftover"], true, "the old key is still there");
    let b = state(&e, "b.json");
    assert_eq!(banner(&e, "b.json"), [unlocks(), p::LOCK_LINK.to_string()], "the row went");
    assert!(toasts(&e, "b.json").contains(&("Info".to_string(), p::leftover_removed(store()))), "{:?}", toasts(&e, "b.json"));
    assert_eq!(b["vault"]["protect"]["leftover"], false);
    assert_eq!(store_item(&e), None, "Try Again removed it");
}

/// No argument answers the dialog: not `confirmed`, not a passphrase, not through the tests'
/// own `vault.test.confirmed` (an argument answers).
#[test]
fn a_command_argument_cannot_answer_the_dialog() {
    let e = env();
    seed_key_store_vault(&e);
    let (item, bin) = (store_item(&e), vault_bin(&e));
    let args = json!({"confirmed": true, "new": PASSPHRASE, "passphrase": PASSPHRASE, "choice": 0});
    let s = format!(
        "{REFRESH}{}wait-for 5000 /modal != null\nsettle\n{}advance 500\nkey escape\nsettle\n{}wait-for 5000 /modal != null\nsettle\n{}advance 500\nkey escape\nsettle\nwait 500\n{}",
        cmd("vault.requirePassphrase", args.clone()),
        dump(&e, "a.json"),
        cmd("vault.test.confirmed", json!({"command": "vault.requirePassphrase", "args": args})),
        dump(&e, "b.json"),
        dump(&e, "c.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    for d in ["a.json", "b.json"] {
        let x = state(&e, d);
        assert_eq!(x["modal"]["message"], p::ON_TITLE, "{d}: the dialog all the same");
        assert!(x["quickInput"].is_null(), "{d}: no prompt was skipped to");
    }
    let c = state(&e, "c.json");
    assert!(c["modal"].is_null() && c["quickInput"].is_null());
    assert_eq!(c["vault"]["file"]["kind"], "keystore");
    unchanged(&e, &item, &bin);
    for d in ["a.json", "b.json", "c.json"] {
        let t = std::fs::read_to_string(e.root.join(d)).unwrap();
        assert!(!t.contains(CANARY), "{d}: the argument's passphrase is in no dump");
    }
}

/// With no vault yet, Require a Passphrase... makes the first vault a passphrase vault: the
/// dialog says so, the store gets no item.
#[test]
fn a_first_vault_can_start_with_a_passphrase() {
    let e = env();
    let s = format!("{REFRESH}{}cmd vault.requirePassphrase\nwait-for 5000 /modal != null\n{}key escape\nadvance 500\nkey escape\nsettle\n{}{}", dump(&e, "a.json"), dump(&e, "m.json"), turn_on(), dump(&e, "b.json"));
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["file"]["state"], "none");
    assert_eq!(a["vault"]["protect"]["offered"], json!([p::REQUIRE_TITLE]));
    let m = &state(&e, "m.json")["modal"];
    assert_eq!(m["message"], p::ON_TITLE);
    assert_eq!(m["detail"], json!(p::on_detail(store(), false)));
    assert!(m["detail"].as_str().unwrap_or_default().starts_with(&format!("Ferrum will create the vault protected by a passphrase instead of keeping its key in {}.", store())));
    assert_eq!(m["default"], "Cancel");
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["file"]["state"], "open");
    assert_eq!(b["vault"]["file"]["kind"], "passphrase");
    assert_eq!(b["vault"]["protect"]["status"], json!(unlocks()));
    assert_eq!(toasts(&e, "b.json"), [("Info".to_string(), p::ON_DONE.to_string())]);
    assert_eq!(store_item(&e), None, "no store item was made");
    assert_eq!(file_kind(&e), Some(KeyKind::Passphrase));
}

/// The Protection row shows the lock state and the action right there: an open passphrase vault
/// has Lock on the row; a click on it locks the vault, and the row then says "Locked." with its
/// form and offers Unlock... (no second locked banner). While locked a key's switch is drawn
/// dimmed with its value kept and says why on hover; a click on it asks for the passphrase
/// first and changes nothing when that is cancelled.
#[test]
fn the_protection_row_locks_and_shows_the_locked_state() {
    let e = env();
    seed_one_key(&e);
    let at = ferrum::vault::unlock::banner_lines(p::LOCKED_PASSPHRASE) + 1;
    let s = format!(
        "{SHOWN}{}{PAINTED}{}click-at /vault/tree/list/1/link\nwait-for 15000 /vault/file/state == \"locked\"\nsettle\n{}wait 100\n{PAINTED}{}click-at /vault/tree/list/{at}/switch/rect\nwait 200\n{}key escape\nwait 200\nsettle\n{}",
        turn_on(),
        dump(&e, "open.json"),
        cmd("vault.test.select", json!({"key": "t:catalogs"})),
        dump(&e, "locked.json"),
        dump(&e, "click.json"),
        dump(&e, "after.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    // open: the row's sentence, then Lock right under it
    let o = state(&e, "open.json");
    assert_eq!(o["vault"]["file"]["state"], "open");
    assert_eq!(banner(&e, "open.json"), [unlocks(), p::LOCK_LINK.to_string()]);
    assert_eq!(o["vault"]["protect"]["rowLocked"], false);
    let link = &o["vault"]["tree"]["list"][1];
    assert_eq!((link["label"].as_str(), link["key"].as_str()), (Some(p::LOCK_LINK), Some("link:vault.lock")), "{link}");
    assert!(link["link"].is_array(), "the link was painted: {link}");
    // locked through the row: it says so, with the lock glyph, and offers Unlock...
    let l = state(&e, "locked.json");
    assert_eq!(l["vault"]["file"]["state"], "locked");
    assert_eq!(banner(&e, "locked.json"), [p::LOCKED_PASSPHRASE.to_string(), ferrum::vault::unlock::UNLOCK_LINK.to_string()]);
    assert_eq!(l["vault"]["protect"]["rowLocked"], true);
    assert_eq!(l["vault"]["tree"]["list"][0]["state"], "locked", "the lock glyph: {}", l["vault"]["tree"]["list"][0]);
    assert!(!banner(&e, "locked.json").iter().any(|b| b == ferrum::vault::unlock::LOCKED), "one place says it is locked");
    assert!(tooltip(&e, "locked.json").contains(&unlocks()), "the status item's tooltip keeps the form: {}", tooltip(&e, "locked.json"));
    // the key's switch: its value kept, drawn dimmed, still a working target, and it says why
    let t = &l["vault"]["tree"]["list"][at];
    assert_eq!(t["key"], "t:catalogs", "{}", l["vault"]["tree"]["list"]);
    let sw = &t["switch"];
    assert!(sw["rect"].is_array(), "the switch is painted: {t}");
    assert_eq!(sw["on"], false);
    assert_eq!(sw["dimmed"], true, "{sw}");
    assert_eq!(sw["enabled"], true, "{sw}");
    assert_eq!(sw["tooltip"], p::LOCKED_SWITCH_TIP);
    // a click asks for the passphrase first; cancelled, nothing changed
    let c = state(&e, "click.json");
    assert_eq!(c["vault"]["unlock"]["asking"], "unlock", "{}", c["quickInput"]);
    let a = state(&e, "after.json");
    assert_eq!(a["vault"]["file"]["state"], "locked");
    assert_eq!(a["modal"], Value::Null);
    let t = a["vault"]["tree"]["list"].as_array().into_iter().flatten().find(|r| r["key"] == "t:catalogs").cloned().unwrap_or(Value::Null);
    assert_eq!(t["on"], false, "the stored value is unchanged: {t}");
}

/// After a restart the vault asks for the passphrase at the first action that needs it, and opens
/// with it.
#[test]
fn after_a_restart_the_vault_asks_for_the_passphrase() {
    let e = env();
    seed_one_key(&e);
    let (code, out) = run_with_store(&e, &format!("{REFRESH}{}", turn_on()));
    assert_eq!(code, 0, "{out}");
    let s = format!(
        "{REFRESH}{}cmd vault.test.needOpen\n{}{}text {PASSPHRASE}\nkey enter\nwait-for 15000 /vault/unlock/testOk == 1\n{}",
        dump(&e, "a.json"),
        asking("unlock"),
        dump(&e, "ask.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!((a["vault"]["file"]["state"].as_str(), a["vault"]["file"]["kind"].as_str()), (Some("locked"), Some("passphrase")));
    assert_eq!(banner(&e, "a.json"), [p::LOCKED_PASSPHRASE.to_string(), "Unlock...".to_string()]);
    assert_eq!(state(&e, "ask.json")["quickInput"]["message"], "Vault passphrase");
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["file"]["state"], "open");
    assert_eq!(store_item(&e), None);
}

/// A store that does not give the key: refused with its own sentence, nothing changed.
#[test]
fn a_store_that_does_not_answer_refuses_with_its_own_sentence() {
    let e = env();
    seed_key_store_vault(&e);
    let (item, bin) = (store_item(&e), vault_bin(&e));
    store_fault(&e, "load", true);
    let s = format!(
        "{REFRESH}cmd vault.requirePassphrase\n{DIALOG_OK}{}text {PASSPHRASE}\nkey enter\n{}text {PASSPHRASE}\nkey enter\nwait-for 30000 /vault/error != null\nsettle\n{}",
        asking("set"),
        asking("repeat"),
        dump(&e, "a.json")
    );
    let (code, out) = run_with_store(&e, &s);
    store_fault(&e, "load", false);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert!(toasts(&e, "a.json").contains(&("Error".to_string(), p::no_key(store()))), "{:?}", toasts(&e, "a.json"));
    assert_eq!(a["vault"]["file"]["kind"], "keystore", "the kind is unchanged");
    unchanged(&e, &item, &bin);
}

/// The passphrase, the vault's key and the store's item are in no dump (the hub's and the
/// endpoint's parts included), no log line and no painted text, before, during and after the
/// switch (`/vault/endpoint` and `/vault/hub` across a switch).
#[test]
fn the_passphrase_is_in_no_dump_log_or_painted_text() {
    let e = env();
    seed_one_key(&e);
    let item = String::from_utf8(store_item(&e).expect("the store's item")).expect("the item is text");
    let s = format!(
        "{SHOWN}{PAINTED}{}cmd vault.requirePassphrase\n{DIALOG_OK}{}text {PASSPHRASE}\n{}{}key enter\n{}text {PASSPHRASE}\n{}key enter\n{}wait-for 30000 /vault/file/kind == \"passphrase\"\nsettle\n{}{}cmd vault.lock\nwait-for 15000 /vault/file/state == \"locked\"\n{}",
        dump(&e, "d0.json"),
        asking("set"),
        dump(&e, "d1.json"),
        painted(&e, "p1.json"),
        asking("repeat"),
        dump(&e, "d2.json"),
        dump(&e, "d3.json"),
        dump(&e, "d4.json"),
        painted(&e, "p4.json"),
        dump(&e, "d5.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "d1.json")["quickInput"]["len"], PASSPHRASE.len(), "the passphrase was typed when d1 was written");
    for d in ["d0.json", "d1.json", "d2.json", "d3.json", "d4.json", "d5.json"] {
        let x = state(&e, d);
        assert!(x["vault"]["endpoint"].is_object() && x["vault"]["hub"].is_object(), "{d}: the endpoint's and the hub's parts are dumped");
        for part in [&x["vault"]["endpoint"], &x["vault"]["hub"]] {
            let t = part.to_string();
            assert!(!t.contains(CANARY) && !t.contains(&item), "{d}: {t}");
        }
    }
    for f in ["d0.json", "d1.json", "d2.json", "d3.json", "d4.json", "d5.json", "p1.json", "p4.json"] {
        let t = std::fs::read_to_string(e.root.join(f)).unwrap();
        assert!(!t.is_empty(), "{f} was written");
        assert!(!t.contains(CANARY), "{f} holds the canary");
        assert!(!t.contains(&item), "{f} holds the old key");
    }
    assert!(!out.contains(CANARY) && !out.contains(&item), "the log: {out}");
    assert_eq!(store_item(&e), None);
}

/// A collaboration guest window has none of the commands: each says the guest sentence and starts
/// nothing (the guest check on one command only).
#[test]
fn a_guest_window_has_none_of_the_commands() {
    let e = env();
    seed_key_store_vault(&e);
    let (item, bin) = (store_item(&e), vault_bin(&e));
    // (Stop Requiring, Use This Vault, Unlock with Passphrase)
    // and Lock When Idle...
    let ids = ["vault.requirePassphrase", "vault.removeLeftoverKey", "vault.stopRequiringPassphrase", "vault.useKeyStoreVault", "vault.recoverWithPassphrase", "vault.lockWhenIdle"];
    let mut script = String::new();
    for (i, id) in ids.iter().enumerate() {
        script += &format!("cmd notifications.clearAll\nsettle\n{}settle\nwait 300\n{}", cmd(id, json!({"confirmed": true})), dump(&e, &format!("g{i}.json")));
    }
    let (code, out) = run_guest_with_store(&e, &script);
    assert_eq!(code, 0, "{out}");
    for (i, id) in ids.iter().enumerate() {
        let g = state(&e, &format!("g{i}.json"));
        assert_eq!(g["notifications"], json!([ferrum::vault::unlock::GUEST]), "{id}: {}", g["notifications"]);
        assert_eq!(g["vault"]["started"], false, "{id}: nothing started");
        assert!(g["modal"].is_null() && g["quickInput"].is_null(), "{id}");
    }
    unchanged(&e, &item, &bin);
}

/// The palette's items of the dump `name` that start with "Vault: ".
fn palette(e: &Env, name: &str) -> Vec<String> {
    let st = state(e, name);
    st["quickInput"]["items"].as_array().into_iter().flatten().filter_map(|i| i.as_str().or_else(|| i["label"].as_str())).filter(|t| t.starts_with("Vault: ")).map(str::to_string).collect()
}

/// The palette lists Require a Passphrase... where the menu offers it, and Remove Old Key from
/// Keyring only while the store kept an old key; neither without a store.
#[test]
fn the_palette_lists_the_commands_only_where_they_do_something() {
    let require = format!("Vault: {}", p::REQUIRE_TITLE);
    let remove = format!("Vault: {}", p::REMOVE_TITLE);
    let open_palette = "key ctrl+shift+p\ntype Vault: \nsettle\n";
    let e = env();
    seed_key_store_vault(&e);
    store_fault(&e, "delete", true);
    let s = format!("{REFRESH}{open_palette}{}key escape\nsettle\n{}wait-for 15000 /vault/protect/leftover == true\nsettle\n{open_palette}{}key escape\n", dump(&e, "ks.json"), turn_on(), dump(&e, "left.json"));
    let (code, out) = run_with_store(&e, &s);
    store_fault(&e, "delete", false);
    assert_eq!(code, 0, "{out}");
    let ks = palette(&e, "ks.json");
    assert!(ks.contains(&require) && !ks.contains(&remove), "a key-store vault: {ks:?}");
    let left = palette(&e, "left.json");
    assert!(!left.contains(&require) && left.contains(&remove), "a passphrase vault whose old key is still there: {left:?}");
    for (env, name) in [(env(), "none.json"), (e, "pp.json")] {
        let (code, out) = run_without_store(&env, &format!("{REFRESH}{open_palette}{}", dump(&env, name)));
        assert_eq!(code, 0, "{out}");
        let got = palette(&env, name);
        assert!(!got.is_empty() && !got.contains(&require) && !got.contains(&remove), "no store: {got:?}");
    }
}

/// While the switch runs, the command again asks nothing (one sentence says so), the menu does
/// not offer it, and the status row says the change is running.
#[test]
fn a_second_require_while_the_switch_runs_asks_nothing() {
    let e = env();
    seed_key_store_vault(&e);
    let s = format!(
        "{REFRESH}cmd vault.requirePassphrase\n{DIALOG_OK}{}text {PASSPHRASE}\nkey enter\n{}text {PASSPHRASE}\nkey enter\ncmd vault.requirePassphrase\n{}wait-for 30000 /vault/file/kind == \"passphrase\"\nsettle\n{}",
        asking("set"),
        asking("repeat"),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert!(a["modal"].is_null() && a["quickInput"].is_null(), "nothing asked again: {} {}", a["modal"], a["quickInput"]);
    assert_eq!(a["notifications"], json!([p::SWITCHING]));
    assert_eq!(a["vault"]["protect"]["status"], json!(p::SWITCHING), "the status row says it runs");
    assert_eq!(a["vault"]["protect"]["offered"], json!([]), "the menu does not offer it meanwhile");
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["protect"]["status"], json!(unlocks()));
    assert!(toasts(&e, "b.json").contains(&("Info".to_string(), p::on_removed(store()))), "{:?}", toasts(&e, "b.json"));
}

// --- Stop Requiring, the replaced vault, recovery, Start Over -----------------------

/// The second passphrase of the tests (the canary in it).
const SECOND: &str = "zq7canary second passphrase 26";
/// Change Passphrase's prompt for the current passphrase (never the off prompt).
const OLD_PROMPT: &str = "Current vault passphrase";
/// The light key derivation the tests' own vaults use (the app's are the default).
const FAST: ferrum_vault::vault_file::KdfParams = ferrum_vault::vault_file::KdfParams { m_kib: 64, t: 1, p: 1 };

/// A passphrase vault ([`PASSPHRASE`]) holding [`seed_one_key`]'s key, as turning it on leaves it:
/// the key store's vault taken to the passphrase form, the store's item gone.
fn seed_passphrase_key(e: &Env) {
    seed_one_key(e);
    to_passphrase(e);
}

/// The key-store vault there now, re-encrypted under [`PASSPHRASE`]; the store's item removed.
fn to_passphrase(e: &Env) {
    let ks = ferrum::vault::test_store::FileKeyStore::new(&test_keystore_dir(e));
    let mut v = VaultFile::open(&vault_dir(e), Unlock::KeyStore(&ks)).expect("the key-store vault");
    let pass = SecretValue::from_str_copy(PASSPHRASE);
    v.rekey(ferrum_vault::vault_file::NewKey::Passphrase(&pass, FAST)).expect("the passphrase form");
    drop(v);
    std::fs::remove_file(test_keystore_dir(e).join("current")).expect("the store's item");
    assert_eq!(file_kind(e), Some(KeyKind::Passphrase));
}

/// The seeded key, read with the library: `pass` opens the vault (None: the store does).
fn the_key(e: &Env, pass: Option<&str>) -> Option<String> {
    let r = Reference::parse("catalogs/catalog/stage").unwrap();
    let v = match pass {
        Some(p) => VaultFile::open(&vault_dir(e), Unlock::Passphrase(&SecretValue::from_str_copy(p))).ok()?,
        None => VaultFile::open(&vault_dir(e), Unlock::KeyStore(&ferrum::vault::test_store::FileKeyStore::new(&test_keystore_dir(e)))).ok()?,
    };
    v.get(&SecretId::conn(&r, "secret_key")).map(|s| s.expose().to_string())
}

/// The off command up to its prompt: the dialog confirmed, the off prompt open.
fn off_prompt() -> String {
    format!("cmd vault.stopRequiringPassphrase\n{DIALOG_OK}{}", asking("off"))
}

/// Stop Requiring a Passphrase... with `pass`; waits until the vault is a key-store vault.
fn turn_off(pass: &str) -> String {
    format!("{}text {pass}\nkey enter\nwait-for 30000 /vault/file/kind == \"keystore\"\nsettle\n", off_prompt())
}

/// The files of the vault folder, by name.
fn names(e: &Env) -> Vec<String> {
    let mut n: Vec<String> = std::fs::read_dir(vault_dir(e)).unwrap().flatten().map(|f| f.file_name().to_string_lossy().into_owned()).collect();
    n.sort();
    n
}

/// Nothing of the off changed: the same passphrase vault, no item in the store, no file of a switch.
fn still_passphrase(e: &Env, bin: &[u8]) {
    assert_eq!(file_kind(e), Some(KeyKind::Passphrase), "still a passphrase vault");
    assert_eq!(vault_bin(e), bin, "vault.bin is untouched");
    assert_eq!(store_item(e), None, "no item was written");
    assert!(!names(e).iter().any(|n| n.contains("rekey") || n.contains("passphrase-kept")), "no file of a switch: {:?}", names(e));
}

/// Turning it off needs the confirmed dialog and the passphrase typed into its own prompt: then
/// the vault's key is in the store, every key is kept and the done notice says so.
#[test]
fn turning_it_off_needs_the_dialog_and_the_passphrase() {
    let e = env();
    seed_passphrase_key(&e);
    let s = format!("{REFRESH}{}{}{}", dump(&e, "a.json"), turn_off(PASSPHRASE), dump(&e, "b.json"));
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!((a["vault"]["file"]["state"].as_str(), a["vault"]["file"]["kind"].as_str()), (Some("locked"), Some("passphrase")));
    assert_eq!(a["vault"]["protect"]["offered"], json!([p::STOP_TITLE, "Change Passphrase..."]));
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["file"]["kind"], "keystore");
    assert_eq!(toasts(&e, "b.json"), [("Info".to_string(), p::off_done(store()))]);
    assert_eq!(b["vault"]["protect"]["status"], json!(kept()));
    assert_eq!(file_kind(&e), Some(KeyKind::KeyStore));
    assert_eq!(store_item(&e).map(|v| v.len()), Some(44), "the new key is the store's item");
    assert_eq!(the_key(&e, None).as_deref(), Some(SECRET), "the store opens it, every key kept");
    assert_eq!(the_key(&e, Some(PASSPHRASE)), None, "the passphrase opens nothing now");
    assert!(names(&e).contains(&"vault.bin.passphrase-kept".to_string()), "the passphrase form is kept past the commit: {:?}", names(&e));
    for t in [out, std::fs::read_to_string(e.root.join("b.json")).unwrap()] {
        assert!(!t.contains(CANARY), "no passphrase in the log or the dump");
    }
}

/// The dialog says what is given up; Cancel is the default and Enter at once does nothing
/// (the off dialog's default confirms).
#[test]
fn the_off_dialog_names_what_is_given_up() {
    let e = env();
    seed_passphrase_key(&e);
    let bin = vault_bin(&e);
    let s = format!(
        "{REFRESH}cmd vault.stopRequiringPassphrase\nwait-for 5000 /modal != null\n{}key enter\nsettle\n{}advance 500\nkey enter\nsettle\nwait 300\n{}",
        dump(&e, "m.json"),
        dump(&e, "guard.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let m = &state(&e, "m.json")["modal"];
    assert_eq!(m["message"], p::OFF_TITLE);
    assert_eq!(m["detail"], json!(p::off_detail(store())));
    assert!(m["detail"].as_str().unwrap_or_default().contains("gives it to any program running as you without asking"), "{m}");
    assert_eq!(m["buttons"], json!([p::STOP_BUTTON, "Cancel"]));
    assert_eq!(m["irreversible"], json!([p::STOP_BUTTON]));
    assert_eq!((m["default"].as_str(), m["selected"].as_str()), (Some("Cancel"), Some("Cancel")));
    let g = state(&e, "guard.json");
    assert!(g["quickInput"].is_null() && g["vault"]["unlock"]["asking"].is_null(), "Enter at once never confirms");
    let b = state(&e, "b.json");
    assert!(b["modal"].is_null() && b["quickInput"].is_null(), "Enter after the guard: Cancel");
    still_passphrase(&e, &bin);
}

/// The off prompt is its own, never Change Passphrase's.
#[test]
fn the_off_prompt_is_its_own() {
    let e = env();
    seed_passphrase_key(&e);
    let bin = vault_bin(&e);
    let (code, out) = run_with_store(&e, &format!("{REFRESH}{}{}key escape\nsettle\n", off_prompt(), dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["quickInput"]["message"], p::OFF_PROMPT);
    assert_ne!(a["quickInput"]["message"], OLD_PROMPT);
    assert_eq!(a["quickInput"]["mode"], "secret");
    assert_eq!(a["vault"]["unlock"]["asking"], "off");
    still_passphrase(&e, &bin);
}

/// A wrong passphrase asks again with the existing sentence and changes nothing.
#[test]
fn a_wrong_current_passphrase_asks_again_and_changes_nothing() {
    let e = env();
    seed_passphrase_key(&e);
    let bin = vault_bin(&e);
    let s = format!(
        "{REFRESH}{}text {SECOND}\nkey enter\nwait-for 30000 /quickInput/message == \"{}\"\nsettle\n{}key escape\nsettle\nwait 300\n{}",
        off_prompt(),
        ferrum::vault::unlock::WRONG,
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["unlock"]["asking"], "off", "asked again in the off prompt");
    assert_eq!(a["quickInput"]["len"], 0);
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["file"]["kind"], "passphrase");
    assert!(b["quickInput"].is_null());
    still_passphrase(&e, &bin);
}

/// An open vault still needs the passphrase typed to turn it off (the app skips the
/// prompt when the vault is open).
#[test]
fn an_open_vault_still_needs_the_passphrase_to_turn_it_off() {
    let e = env();
    seed_passphrase_key(&e);
    let s = format!(
        "{REFRESH}cmd vault.unlock\n{}text {PASSPHRASE}\nkey enter\nwait-for 15000 /vault/file/state == \"open\"\nsettle\n{}{}key escape\nsettle\nwait 300\n{}{}text {PASSPHRASE}\nkey enter\nwait-for 30000 /vault/file/kind == \"keystore\"\nsettle\n{}",
        asking("unlock"),
        off_prompt(),
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        off_prompt(),
        dump(&e, "c.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["file"]["state"], "open");
    assert_eq!(a["quickInput"]["message"], p::OFF_PROMPT, "the open vault asks all the same");
    let b = state(&e, "b.json");
    assert_eq!((b["vault"]["file"]["state"].as_str(), b["vault"]["file"]["kind"].as_str()), (Some("open"), Some("passphrase")), "Escape changed nothing");
    assert_eq!(b["vault"]["protect"]["status"], json!(unlocks()));
    assert_eq!(state(&e, "c.json")["vault"]["file"]["kind"], "keystore");
    assert_eq!(the_key(&e, None).as_deref(), Some(SECRET));
}

/// Escape or Cancel at the dialog, or Escape at the prompt: nothing changes, nothing is said.
#[test]
fn cancel_or_escape_keeps_the_passphrase() {
    let e = env();
    seed_passphrase_key(&e);
    let bin = vault_bin(&e);
    let s = format!(
        "{REFRESH}cmd vault.stopRequiringPassphrase\nwait-for 5000 /modal != null\nadvance 500\nkey escape\nsettle\n{}\
         cmd vault.stopRequiringPassphrase\nwait-for 5000 /modal != null\nadvance 500\nkey enter\nsettle\n{}\
         {}key escape\nsettle\nwait 300\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        off_prompt(),
        dump(&e, "c.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    for d in ["a.json", "b.json", "c.json"] {
        let x = state(&e, d);
        assert!(x["modal"].is_null() && x["quickInput"].is_null(), "{d}: closed");
        assert_eq!(x["vault"]["file"]["kind"], "passphrase", "{d}");
        assert_eq!(x["notifications"], json!([]), "{d}: nothing said");
    }
    still_passphrase(&e, &bin);
}

/// A store item that is not this vault's refuses the off with its own sentence; the item and
/// the vault stay as they were.
#[test]
fn a_foreign_store_item_refuses_and_is_kept() {
    let e = env();
    seed_passphrase_key(&e);
    let bin = vault_bin(&e);
    let foreign = b"c29tZW9uZSBlbHNlJ3Mga2V5IDAxMjM0NTY3ODkwMTI=".to_vec();
    put_store_item(&e, &foreign);
    let s = format!("{REFRESH}{}text {PASSPHRASE}\nkey enter\nwait-for 30000 /vault/error != null\nsettle\n{}", off_prompt(), dump(&e, "a.json"));
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(toasts(&e, "a.json"), [("Error".to_string(), p::foreign_item(store(), false))]);
    assert!(p::foreign_item(store(), false).contains("\"Ferrum Vault\"") && p::foreign_item(store(), true).contains("\"Ferrum Connections\""));
    assert_eq!(state(&e, "a.json")["vault"]["file"]["kind"], "passphrase");
    assert_eq!(store_item(&e), Some(foreign), "the foreign item is kept byte for byte");
    assert_eq!(vault_bin(&e), bin, "nothing was written");
    assert_eq!(file_kind(&e), Some(KeyKind::Passphrase));
}

/// A store that does not take the new key: the vault keeps its passphrase, the sentence says so.
#[test]
fn a_store_that_fails_keeps_the_passphrase_and_says_why() {
    let e = env();
    seed_passphrase_key(&e);
    store_fault(&e, "store", true);
    let s = format!("{REFRESH}{}text {PASSPHRASE}\nkey enter\nwait-for 30000 /vault/error != null\nsettle\n{}", off_prompt(), dump(&e, "a.json"));
    let (code, out) = run_with_store(&e, &s);
    store_fault(&e, "store", false);
    assert_eq!(code, 0, "{out}");
    assert!(toasts(&e, "a.json").contains(&("Error".to_string(), p::no_store(store()))), "{:?}", toasts(&e, "a.json"));
    assert_eq!(state(&e, "a.json")["vault"]["file"]["kind"], "passphrase");
    assert_eq!(file_kind(&e), Some(KeyKind::Passphrase));
    assert_eq!(store_item(&e), None);
    assert_eq!(the_key(&e, Some(PASSPHRASE)).as_deref(), Some(SECRET), "the passphrase still opens it");
    assert!(!names(&e).iter().any(|n| n.contains("rekey") || n.contains("passphrase-kept")), "{:?}", names(&e));
}

/// Without a store the entry is not offered and the command says why.
#[test]
fn without_a_store_the_entry_is_not_offered() {
    let e = env();
    seed_passphrase_key(&e);
    let bin = vault_bin(&e);
    let s = format!("{REFRESH}{}cmd vault.stopRequiringPassphrase\nsettle\nwait 300\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run_without_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["vault"]["protect"]["offered"], json!(["Change Passphrase..."]));
    let b = state(&e, "b.json");
    assert!(b["modal"].is_null() && b["quickInput"].is_null(), "nothing asked");
    // nothing asked the keyring, so the sentence is the one Require a
    // Passphrase... gives where the switch is not offered, never "did not answer"
    assert_eq!(b["notifications"], json!([p::NOT_OFFERED]));
    assert_eq!(vault_bin(&e), bin);
}

/// The files of a key-store vault made elsewhere, ready to be moved in place of this one's:
/// its `vault.bin` and its store's item (paths under the test's root).
fn planted(e: &Env) -> (std::path::PathBuf, std::path::PathBuf) {
    let o = env();
    seed_key_store_vault(&o);
    let (bin, item) = (e.root.join("planted-vault.bin"), e.root.join("planted-item"));
    std::fs::copy(vault_dir(&o).join("vault.bin"), &bin).unwrap();
    std::fs::copy(test_keystore_dir(&o).join("current"), &item).unwrap();
    (bin, item)
}

/// The script lines that move the planted files in place (another program, between two steps).
fn swap(e: &Env, (bin, item): &(std::path::PathBuf, std::path::PathBuf)) -> String {
    std::fs::create_dir_all(test_keystore_dir(e)).unwrap();
    format!("fs-rename {} {}\nfs-rename {} {}\n", bin.display(), vault_dir(e).join("vault.bin").display(), item.display(), test_keystore_dir(e).join("current").display())
}

/// The replaced vault's banner: the status row, the sentence, Open Folder, Use This Vault...,
/// Start Over...; no Unlock.
fn replaced_banner() -> Vec<String> {
    vec![kept(), ferrum_vault::service::FORM_CHANGED.to_string(), ferrum::vault::unlock::OPEN_FOLDER_LINK.to_string(), p::USE_LINK.to_string(), ferrum::vault::unlock::START_OVER_LINK.to_string()]
}

/// A passphrase vault replaced by a key-store vault in a running window: nothing opens it, not
/// Unlock, not a Test, not a save; Use This Vault... always shows its dialog (an argument does not
/// answer it), Enter at once is Cancel; only a deliberate confirmation opens it (an Unlock link that accepts; the dialog's default confirms, or an argument answers).
#[test]
fn a_replaced_vault_is_not_opened_by_any_click_but_the_confirmed_dialog() {
    let e = env();
    seed_passphrase_key(&e);
    let plant = planted(&e);
    let planted_bin = std::fs::read(&plant.0).unwrap();
    let planted_item = std::fs::read(&plant.1).unwrap();
    let s = format!(
        "{REFRESH}cmd vault.unlock\n{}text {PASSPHRASE}\nkey enter\nwait-for 15000 /vault/file/state == \"open\"\nsettle\n{}\
         cmd vault.refresh\nwait-for 15000 /vault/file/state == \"failed\"\nsettle\n{}\
         cmd vault.unlock\nsettle\nwait 300\n{}\
         cmd notifications.clearAll\n{}settle\nwait 300\n{}\
         cmd notifications.clearAll\ncmd vault.addKey\nwait-for 5000 /vault/quick/focus == \"name\"\nsettle\ntext staging-api\nkey tab\ntext {ADDRESS}\nkey tab\ntext {KEY}\nsettle\nkey enter\nsettle\nwait 500\n{}click-at /vault/quick/cancel/rect\nwait-for 5000 /vault/quick == null\n\
         {}wait-for 5000 /modal != null\nsettle\n{}key enter\nsettle\n{}\
         {}wait-for 5000 /modal != null\nsettle\n{}advance 500\nkey enter\nsettle\nwait 300\n{}\
         cmd vault.useKeyStoreVault\n{DIALOG_OK}wait-for 15000 /vault/file/state == \"open\"\nsettle\n{}",
        asking("unlock"),
        swap(&e, &plant),
        dump(&e, "a.json"),
        dump(&e, "u.json"),
        cmd("vault.test", json!({"key": "i:catalogs/catalog/stage"})),
        dump(&e, "t.json"),
        dump(&e, "s.json"),
        cmd("vault.useKeyStoreVault", json!({"confirmed": true})),
        dump(&e, "m1.json"),
        dump(&e, "m2.json"),
        cmd("vault.test.confirmed", json!({"command": "vault.useKeyStoreVault", "args": {"confirmed": true}})),
        dump(&e, "m3.json"),
        dump(&e, "m4.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(banner(&e, "a.json"), replaced_banner(), "the replaced vault's banner");
    assert_eq!(a["vault"]["protect"]["formChanged"], true);
    for d in ["u.json", "t.json", "s.json"] {
        let x = state(&e, d);
        assert_eq!(x["vault"]["file"]["state"], "failed", "{d}: nothing opened it");
        assert!(x["notifications"].as_array().is_some_and(|n| n.iter().any(|m| m == ferrum_vault::service::FORM_CHANGED)), "{d}: says why: {}", x["notifications"]);
        assert!(x["vault"]["unlock"]["asking"].is_null(), "{d}: no prompt");
    }
    for d in ["m1.json", "m3.json"] {
        let m = &state(&e, d)["modal"];
        assert_eq!(m["message"], p::USE_TITLE, "{d}: the dialog all the same");
        assert_eq!(m["default"], "Cancel", "{d}");
    }
    for d in ["m2.json", "m4.json"] {
        let x = state(&e, d);
        assert!(x["modal"].is_null(), "{d}: Enter took Cancel");
        assert_eq!(x["vault"]["file"]["state"], "failed", "{d}: not opened");
    }
    assert_eq!(vault_bin(&e), planted_bin, "the planted file is untouched until the confirmation");
    assert_eq!(store_item(&e), Some(planted_item.clone()));
    let b = state(&e, "b.json");
    assert_eq!((b["vault"]["file"]["state"].as_str(), b["vault"]["file"]["kind"].as_str()), (Some("open"), Some("keystore")));
    assert_eq!(b["vault"]["protect"]["status"], json!(kept()));
    assert_eq!(banner(&e, "b.json")[0], kept(), "the status row says how it unlocks now");
    assert_eq!(store_item(&e), Some(planted_item), "accepting it changes no store item");
}

/// The Use This Vault... dialog says what happened, and both innocent causes.
#[test]
fn the_use_dialog_says_what_happened() {
    let e = env();
    seed_passphrase_key(&e);
    let plant = planted(&e);
    let s = format!(
        "{REFRESH}{}cmd vault.refresh\nwait-for 15000 /vault/file/state == \"failed\"\nsettle\ncmd vault.useKeyStoreVault\nwait-for 5000 /modal != null\n{}advance 500\nkey escape\nsettle\n{}",
        swap(&e, &plant),
        dump(&e, "m.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let m = &state(&e, "m.json")["modal"];
    assert_eq!(m["message"], p::USE_TITLE);
    assert_eq!(m["detail"], json!(p::use_detail(store())));
    let d = m["detail"].as_str().unwrap_or_default();
    for said in ["needed your passphrase", "any program running as you can read it", "Start Over", "turned the passphrase off in another Ferrum window", "do not enter keys into it"] {
        assert!(d.contains(said), "the detail says {said:?}: {d}");
    }
    assert_eq!(m["buttons"], json!([p::USE_BUTTON, "Cancel"]));
    assert_eq!(m["irreversible"], json!([p::USE_BUTTON]));
    assert_eq!(m["default"], "Cancel");
    assert_eq!(state(&e, "b.json")["vault"]["file"]["state"], "failed", "Escape: nothing opened");
}

/// The documented limit: after a restart a planted key-store vault opens without a prompt; the
/// status row is what says the form changed.
#[test]
fn after_a_restart_a_planted_vault_opens_and_the_status_row_says_so() {
    let e = env();
    seed_passphrase_key(&e);
    let (code, out) = run_with_store(&e, &format!("{REFRESH}{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["vault"]["protect"]["status"], json!(unlocks()));
    let (bin, item) = planted(&e);
    std::fs::rename(&bin, vault_dir(&e).join("vault.bin")).unwrap();
    std::fs::create_dir_all(test_keystore_dir(&e)).unwrap();
    std::fs::rename(&item, test_keystore_dir(&e).join("current")).unwrap();
    let (code, out) = run_with_store(&e, &format!("{REFRESH}{}{}{}", dump(&e, "b.json"), add_key("staging-api"), dump(&e, "c.json")));
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["file"]["kind"], "keystore");
    assert_eq!(banner(&e, "b.json"), [kept()], "a new run cannot tell: the status row says how it unlocks");
    let c = state(&e, "c.json");
    assert_eq!(c["vault"]["file"]["state"], "open", "opened with no prompt");
    assert!(c["quickInput"].is_null() && c["vault"]["unlock"]["asking"].is_null());
    assert_eq!(c["vault"]["protect"]["status"], json!(kept()));
}

/// The catalogs fixture's `catalog/stage` pair (the fake server wants it).
fn fixture_pair() -> (ferrum_vault::fake_http::Script, ferrum_vault::fake_http::CatalogKey) {
    let (script, keys) = ferrum_vault::fake_http::Script::catalogs(include_str!("../../../ferrum-vault/tests/fixtures/catalogs-keys.csv"));
    let k = keys.into_iter().find(|k| k.project == "catalog" && k.env == "stage").expect("catalog/stage");
    (script, k)
}

/// The state a lost write of "on" leaves: `vault.bin` the key-store vault
/// whose store item is gone, beside the passphrase pending file. Returns the old file's bytes.
fn lost_on(e: &Env) -> Vec<u8> {
    let old = vault_bin(e);
    to_passphrase(e);
    std::fs::write(vault_dir(e).join("vault.bin.rekey"), vault_bin(e)).unwrap();
    std::fs::write(vault_dir(e).join("vault.bin"), &old).unwrap();
    assert_eq!((file_kind(e), store_item(e)), (Some(KeyKind::KeyStore), None));
    old
}

/// A user's command that asks the store for the vault (a Test of every key); waits until the
/// vault shows as not opening.
const ASK_THE_STORE: &str = "cmd vault.test\nwait-for 15000 /vault/file/state == \"failed\"\nsettle\n";

/// A lost write of "on": the banner offers Unlock with Passphrase... before Open Folder and Start
/// Over...; its prompt finishes the change; the vault opens and its key tests green (the recovery link after Start Over, or absent).
#[test]
fn a_lost_write_offers_unlock_with_passphrase_before_start_over() {
    let (script, k) = fixture_pair();
    let server = ferrum_vault::fake_http::FakeServer::start(script).expect("the fake server");
    let e = env();
    seed_key_store(&e, &test_keystore_dir(&e), &[catalogs_template(&server.origin())], &[("catalogs/catalog/stage", &[("public_key", &k.public_key), ("secret_key", &k.secret_key)])]);
    lost_on(&e);
    let s = format!(
        "{SHOWN}{ASK_THE_STORE}{}cmd vault.recoverWithPassphrase\n{}{}text {PASSPHRASE}\nkey enter\nwait-for 30000 /vault/file/state == \"open\"\nsettle\n{}\
         cmd vault.test.toggle {{\"key\": \"p:catalogs/catalog\"}}\ncmd vault.test {{\"key\": \"i:catalogs/catalog/stage\"}}\nwait-for 60000 /vault/tests/running == false\nsettle\nwait 200\n{}",
        dump(&e, "a.json"),
        asking("recover"),
        dump(&e, "ask.json"),
        dump(&e, "b.json"),
        dump(&e, "c.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["protect"]["recoverable"], true);
    let b = banner(&e, "a.json");
    let tail: Vec<String> = b.iter().skip_while(|t| *t != ferrum_vault::service::RECOVER).cloned().collect();
    assert_eq!(tail, [ferrum_vault::service::RECOVER, p::RECOVER_LINK, ferrum::vault::unlock::OPEN_FOLDER_LINK, ferrum::vault::unlock::START_OVER_LINK], "the recovery link first: {b:?}");
    assert!(!b.iter().any(|t| t == ferrum::vault::unlock::UNLOCK_LINK), "{b:?}");
    let ask = state(&e, "ask.json");
    assert_eq!(ask["quickInput"]["message"], p::RECOVER_PROMPT);
    let b = state(&e, "b.json");
    assert_eq!((b["vault"]["file"]["state"].as_str(), b["vault"]["file"]["kind"].as_str()), (Some("open"), Some("passphrase")));
    assert!(toasts(&e, "b.json").contains(&("Info".to_string(), p::RECOVERED.to_string())), "{:?}", toasts(&e, "b.json"));
    assert_eq!(banner(&e, "b.json"), [unlocks(), p::LOCK_LINK.to_string()]);
    let c = state(&e, "c.json");
    let row = c["vault"]["tree"]["list"].as_array().into_iter().flatten().find(|r| r["key"] == "i:catalogs/catalog/stage").cloned().unwrap_or(Value::Null);
    assert_eq!(row["state"], "ok", "the key tests green: {row}");
    assert_eq!(file_kind(&e), Some(KeyKind::Passphrase));
    assert!(names(&e).iter().any(|n| n.starts_with("vault.bin.damaged-")), "the file that did not open is kept aside: {:?}", names(&e));
    assert!(!names(&e).contains(&"vault.bin.rekey".to_string()));
}

/// A lost store write of "off": recovery takes the kept file and says what is not in it.
#[test]
fn recovery_from_the_kept_file_says_what_is_not_in_it() {
    let e = env();
    seed_passphrase_key(&e);
    let (code, out) = run_with_store(&e, &format!("{REFRESH}{}", turn_off(PASSPHRASE)));
    assert_eq!(code, 0, "{out}");
    assert!(names(&e).contains(&"vault.bin.passphrase-kept".to_string()));
    // the store lost the new key's item
    std::fs::remove_file(test_keystore_dir(&e).join("current")).unwrap();
    // the toasts are cleared before recovery, so b.json holds its toasts only
    let s = format!("{REFRESH}{ASK_THE_STORE}{}cmd notifications.clearAll\ncmd vault.recoverWithPassphrase\n{}text {SECOND}\nkey enter\nwait-for 30000 /quickInput/message == \"{}\"\ntext {PASSPHRASE}\nkey enter\nwait-for 30000 /vault/file/state == \"open\"\nsettle\n{}", dump(&e, "a.json"), asking("recover"), ferrum::vault::unlock::WRONG, dump(&e, "b.json"));
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["vault"]["protect"]["recoverable"], true);
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["file"]["kind"], "passphrase");
    assert_eq!(p::recovered_from_kept(), "The vault was restored as it was when the passphrase was turned off. Keys saved after that are not in it.");
    let t = toasts(&e, "b.json");
    assert!(t.contains(&("Warning".to_string(), p::recovered_from_kept().to_string())), "{t:?}");
    // the kept file undid the off: nothing says a change finished
    assert_eq!(t, [("Warning".to_string(), p::recovered_from_kept().to_string()), ("Info".to_string(), p::RECOVERED.to_string())]);
    assert_eq!(p::RECOVERED, "The vault is open with your passphrase.");
    assert!(!t.iter().any(|(_, m)| m.contains("finished")), "{t:?}");
    assert_eq!(the_key(&e, Some(PASSPHRASE)).as_deref(), Some(SECRET));
}

/// Start Over's dialog says the form of the next vault: the store's for a key-store vault, a new
/// passphrase for a passphrase vault.
#[test]
fn start_over_says_the_form_of_the_next_vault() {
    let open_it = "cmd vault.startOver\nwait-for 5000 /modal != null\n";
    let e = env();
    seed_key_store_vault(&e);
    let (code, out) = run_with_store(&e, &format!("{REFRESH}{open_it}{}advance 500\nkey escape\nsettle\n", dump(&e, "ks.json")));
    assert_eq!(code, 0, "{out}");
    let d = state(&e, "ks.json")["modal"]["detail"].as_str().unwrap_or_default().to_string();
    assert!(d.ends_with(&p::next_key_store(store())), "{d}");
    assert!(!d.contains(p::NEXT_PASSPHRASE) && !d.contains(p::UNFINISHED_KEPT), "{d}");
    let e2 = env();
    seed_passphrase_key(&e2);
    let (code, out) = run_with_store(&e2, &format!("{REFRESH}{open_it}{}advance 500\nkey escape\nsettle\n", dump(&e2, "pp.json")));
    assert_eq!(code, 0, "{out}");
    let m = &state(&e2, "pp.json")["modal"];
    let d = m["detail"].as_str().unwrap_or_default();
    // Lock When Idle's note follows the next form's
    assert!(d.ends_with(&format!("{} {}", p::NEXT_PASSPHRASE, p::LOCK_IDLE_NEVER)), "{d}");
    assert_eq!(m["buttons"], json!(["Start Over", "Cancel"]));
    assert_eq!(m["default"], "Cancel");
}

/// Start Over on a passphrase vault asks for the new passphrase (twice) before anything moves:
/// Escape at a prompt moves nothing; the answer makes the new, empty vault in the passphrase form
/// (Start Over as before).
#[test]
fn start_over_on_a_passphrase_vault_asks_for_the_new_one_first() {
    let e = env();
    seed_passphrase_key(&e);
    let bin = vault_bin(&e);
    let s = format!(
        "{REFRESH}cmd vault.startOver\n{DIALOG_OK}{}{}key escape\nsettle\nwait 300\n{}cmd vault.startOver\n{DIALOG_OK}{}text {SECOND}\nkey enter\n{}text {SECOND}\nkey enter\nwait-for 30000 /vault/file/state == \"open\"\nsettle\n{}",
        asking("set"),
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        asking("set"),
        asking("repeat"),
        dump(&e, "c.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["quickInput"]["message"], NEW_PROMPT);
    let b = state(&e, "b.json");
    assert!(b["quickInput"].is_null() && b["notifications"] == json!([]), "Escape: nothing said");
    let c = state(&e, "c.json");
    assert_eq!((c["vault"]["file"]["state"].as_str(), c["vault"]["file"]["kind"].as_str()), (Some("open"), Some("passphrase")));
    assert_eq!(file_kind(&e), Some(KeyKind::Passphrase));
    assert_eq!(store_item(&e), None, "no key-store vault was made");
    let aside: Vec<String> = names(&e).into_iter().filter(|n| n.starts_with("vault.bin.damaged-")).collect();
    assert_eq!(aside.len(), 1, "{:?}", names(&e));
    assert_eq!(std::fs::read(vault_dir(&e).join(&aside[0])).unwrap(), bin, "the old vault is kept aside, byte for byte");
    assert!(VaultFile::open(&vault_dir(&e), Unlock::Passphrase(&SecretValue::from_str_copy(SECOND))).is_ok(), "the new passphrase opens the new vault");
}

/// A `vault.bin` whose header does not read: the form is unknown, so the dialog offers both, and
/// each button does what it says.
#[test]
fn start_over_with_an_unreadable_header_offers_both() {
    let damaged = |e: &Env| {
        seed_key_store_vault(e);
        let path = vault_dir(e).join("vault.bin");
        let mut b = std::fs::read(&path).unwrap();
        b[0] ^= 0x5a;
        std::fs::write(&path, b).unwrap();
    };
    // the first button: the new vault asks for a new passphrase
    let e = env();
    damaged(&e);
    let s = format!(
        "{REFRESH}cmd vault.startOver\nwait-for 5000 /modal != null\n{}advance 500\nkey tab\nkey enter\n{}text {SECOND}\nkey enter\n{}text {SECOND}\nkey enter\nwait-for 30000 /vault/file/state == \"open\"\nsettle\n{}",
        dump(&e, "m.json"),
        asking("set"),
        asking("repeat"),
        dump(&e, "a.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let m = &state(&e, "m.json")["modal"];
    assert_eq!(m["buttons"], json!([p::START_OVER_WITH, "Start Over", "Cancel"]));
    assert_eq!(m["default"], "Cancel");
    assert_eq!(m["irreversible"], json!([p::START_OVER_WITH, "Start Over"]));
    assert!(m["detail"].as_str().unwrap_or_default().contains(&p::next_unknown(store())), "{m}");
    assert_eq!(state(&e, "a.json")["vault"]["file"]["kind"], "passphrase");
    assert_eq!(file_kind(&e), Some(KeyKind::Passphrase));
    // the second: plain Start Over, the next vault's key in the store
    let e = env();
    damaged(&e);
    let s = format!("{REFRESH}cmd vault.startOver\nwait-for 5000 /modal != null\nadvance 500\nkey left\nkey enter\nwait-for 15000 /vault/file/state == \"none\"\nsettle\n{}", dump(&e, "b.json"));
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["file"]["setup"], "keystore");
    assert_eq!(b["vault"]["protect"]["status"], json!(new_vault()));
    assert!(b["quickInput"].is_null(), "no prompt");
    assert!(!vault_dir(&e).join("vault.bin").exists() && names(&e).iter().any(|n| n.starts_with("vault.bin.damaged-")));
}

/// Start Over beside a file of an unfinished change says so, and keeps that file aside too.
#[test]
fn start_over_beside_a_pending_file_says_so_and_keeps_it() {
    let e = env();
    seed_one_key(&e);
    lost_on(&e);
    let s = format!("{REFRESH}{ASK_THE_STORE}cmd vault.startOver\nwait-for 5000 /modal != null\n{}advance 500\nkey tab\nkey enter\nwait-for 15000 /vault/file/state == \"none\"\nsettle\n{}", dump(&e, "m.json"), dump(&e, "b.json"));
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let d = state(&e, "m.json")["modal"]["detail"].as_str().unwrap_or_default().to_string();
    assert!(d.contains(p::UNFINISHED_KEPT), "{d}");
    // Start Over ends that way out: the sentence says so
    assert!(d.contains("Start Over moves that file aside too.") && !d.contains("may still open it"), "{d}");
    let today = ferrum_vault::today_utc();
    assert!(names(&e).contains(&format!("vault.bin.rekey.damaged-{today}")), "the pending file is kept aside: {:?}", names(&e));
    assert!(names(&e).contains(&format!("vault.bin.damaged-{today}")), "{:?}", names(&e));
}

/// On, off, on again through the UI: every key is kept, the store ends empty.
#[test]
fn on_off_on_through_the_ui_keeps_every_key() {
    let e = env();
    seed_one_key(&e);
    let (code, out) = run_with_store(&e, &format!("{REFRESH}{}{}{}cmd vault.lock\nwait-for 15000 /vault/file/state == \"locked\"\n{}{}", turn_on(), dump(&e, "on.json"), turn_off(PASSPHRASE), dump(&e, "off.json"), turn_on()));
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "on.json")["vault"]["file"]["kind"], "passphrase");
    assert_eq!(state(&e, "off.json")["vault"]["file"]["kind"], "keystore");
    assert_eq!(file_kind(&e), Some(KeyKind::Passphrase));
    assert_eq!(store_item(&e), None, "the store is empty again");
    assert_eq!(the_key(&e, Some(PASSPHRASE)).as_deref(), Some(SECRET), "every key kept");
    assert!(!out.contains(CANARY));
}

/// Start Over in a replaced vault where no store is offered: the other vault's store item is
/// kept (a new vault never writes over another vault's item), so the dialog says that vault can
/// still be opened (the sentences for each next form: `start_over_notes`' unit test).
#[test]
fn start_over_of_a_replaced_vault_without_a_store_says_its_key_is_kept() {
    let e = env();
    seed_passphrase_key(&e);
    let (bin, _) = planted(&e);
    let s = format!(
        "{REFRESH}fs-rename {} {}\ncmd vault.refresh\nwait-for 15000 /vault/file/state == \"failed\"\nsettle\ncmd vault.startOver\nwait-for 5000 /modal != null\n{}advance 500\nkey escape\nsettle\n{}",
        bin.display(),
        vault_dir(&e).join("vault.bin").display(),
        dump(&e, "m.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run_without_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let m = &state(&e, "m.json")["modal"];
    let d = m["detail"].as_str().unwrap_or_default();
    assert!(d.contains(&p::replaced_lost(store())), "{d}");
    assert!(d.contains("can still be opened") && !d.contains("never be opened"), "{d}");
    assert!(!d.contains(p::REPLACED_MOVED), "{d}");
    assert_eq!(m["default"], "Cancel");
    assert_eq!(state(&e, "b.json")["vault"]["file"]["state"], "failed", "Escape: nothing moved");
}

/// Every command of a switch, run again while one is in flight: one sentence each, no dialog, no
/// prompt (the guards of Stop Requiring, Use This Vault, Unlock with Passphrase and
/// Start Over, while each of the three new switches runs). The script sends them before any
/// answer can be drained (no pump between the lines).
#[test]
fn a_second_action_while_any_switch_runs_asks_nothing() {
    // each command alone, its own dump: the same sentence twice is one toast
    const AGAIN: [&str; 4] = ["vault.startOver", "vault.recoverWithPassphrase", "vault.stopRequiringPassphrase", "vault.useKeyStoreVault"];
    let again = |e: &Env, tag: &str| AGAIN.iter().enumerate().map(|(i, c)| format!("cmd notifications.clearAll\ncmd {c}\n{}", dump(e, &format!("{tag}-{i}.json")))).collect::<String>();
    let check = |e: &Env, tag: &str| {
        for (i, c) in AGAIN.iter().enumerate() {
            let a = state(e, &format!("{tag}-{i}.json"));
            assert!(a["modal"].is_null() && a["quickInput"].is_null(), "{tag} {c}: nothing asked: {} {}", a["modal"], a["quickInput"]);
            assert_eq!(a["notifications"], json!([p::SWITCHING]), "{tag} {c}");
            assert_eq!(a["vault"]["protect"]["status"], json!(p::SWITCHING), "{tag} {c}");
        }
    };
    // the off in flight
    let e = env();
    seed_passphrase_key(&e);
    let s = format!("{REFRESH}{}text {PASSPHRASE}\nkey enter\n{}wait-for 30000 /vault/file/kind == \"keystore\"\nsettle\n", off_prompt(), again(&e, "off"));
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    check(&e, "off");
    // Use This Vault in flight
    let e = env();
    seed_passphrase_key(&e);
    let plant = planted(&e);
    let s = format!(
        "{REFRESH}{}cmd vault.refresh\nwait-for 15000 /vault/file/state == \"failed\"\nsettle\ncmd notifications.clearAll\ncmd vault.useKeyStoreVault\n{DIALOG_OK}{}wait-for 15000 /vault/file/state == \"open\"\nsettle\n",
        swap(&e, &plant),
        again(&e, "use")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    check(&e, "use");
    // recovery in flight
    let e = env();
    seed_one_key(&e);
    lost_on(&e);
    let s = format!(
        "{REFRESH}{ASK_THE_STORE}cmd notifications.clearAll\ncmd vault.recoverWithPassphrase\n{}text {PASSPHRASE}\nkey enter\n{}wait-for 30000 /vault/file/state == \"open\"\nsettle\n",
        asking("recover"),
        again(&e, "recover")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    check(&e, "recover");
}

/// Recovery refuses a copy older than the vault this window had open: the sentence is the
/// service's, and nothing moves.
#[test]
fn recovery_of_an_older_copy_is_refused_as_the_service_says() {
    let e = env();
    seed_passphrase_key(&e);
    let older = vault_bin(&e);
    // a later write of the same vault
    {
        let pass = SecretValue::from_str_copy(PASSPHRASE);
        let mut v = VaultFile::open(&vault_dir(&e), Unlock::Passphrase(&pass)).expect("the passphrase vault");
        let r = Reference::parse("catalogs/catalog/stage").unwrap();
        let change = ferrum_vault::vault_file::Change::Set { id: SecretId::conn(&r, "public_key"), value: SecretValue::from_str_copy("pk-0123456789"), keep_previous: false, changed: ferrum_vault::today_utc() };
        v.apply(vec![change]).expect("a later write");
    }
    assert_ne!(vault_bin(&e), older, "a later generation is on disk");
    let copy = e.root.join("older.bin");
    std::fs::write(&copy, &older).unwrap();
    let pending = vault_dir(&e).join("vault.bin.rekey");
    let s = format!(
        "{REFRESH}cmd vault.unlock\n{}text {PASSPHRASE}\nkey enter\nwait-for 15000 /vault/file/state == \"open\"\nsettle\nremove-file {}\nfs-rename {} {}\ncmd vault.refresh\nwait-for 15000 /vault/protect/recoverable == true\nsettle\ncmd notifications.clearAll\n\
         cmd vault.recoverWithPassphrase\n{}text {PASSPHRASE}\nkey enter\nwait-for 30000 /vault/error != null\nsettle\n{}",
        asking("unlock"),
        vault_dir(&e).join("vault.bin").display(),
        copy.display(),
        pending.display(),
        asking("recover"),
        dump(&e, "b.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let older_copy = "The file left by the unfinished change is an older copy of the vault than the one this window had open, or an older vault; it was not used and nothing was moved. Start Over moves the files aside.";
    assert_eq!(toasts(&e, "b.json"), [("Error".to_string(), older_copy.to_string())]);
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["protect"]["recoverable"], false);
    assert!(b["quickInput"].is_null(), "not asked again");
    assert_eq!(std::fs::read(&pending).unwrap(), older, "the older copy stays where it was");
    assert!(!vault_dir(&e).join("vault.bin").exists());
    assert!(!names(&e).iter().any(|n| n.contains("damaged")), "nothing moved: {:?}", names(&e));
}

// --- Lock When Idle ------------------------------------------------------------------

/// The workbench timer of the idle deadline (`workbench::TIMER_VAULT_IDLE_LOCK`).
const IDLE_TIMER: u64 = 11;

/// The passphrase vault of [`seed_passphrase_key`] with Lock When Idle at `minutes`, written into
/// vault.bin with the library (the value is the file's, nothing else's).
fn seed_idle(e: &Env, minutes: Option<u32>) {
    seed_passphrase_key(e);
    let mut v = VaultFile::open(&vault_dir(e), Unlock::Passphrase(&SecretValue::from_str_copy(PASSPHRASE))).expect("the passphrase vault");
    v.set_auto_lock_minutes(minutes).expect("Lock When Idle in vault.bin");
}

/// The value vault.bin holds now.
fn idle_in_file(e: &Env) -> Option<u32> {
    VaultFile::open(&vault_dir(e), Unlock::Passphrase(&SecretValue::from_str_copy(PASSPHRASE))).expect("the passphrase vault").auto_lock_minutes()
}

/// The Unlock command answered with [`PASSPHRASE`]; waits until the vault is open.
fn unlock_pp() -> String {
    format!("cmd vault.unlock\n{}text {PASSPHRASE}\nkey enter\nwait-for 15000 /vault/file/state == \"open\"\nsettle\n", asking("unlock"))
}

/// `/vault/idleLock` of the dump `name`.
fn idle(e: &Env, name: &str) -> Value {
    state(e, name)["vault"]["idleLock"].clone()
}

/// The workbench timers armed in the dump `name`.
fn timers(e: &Env, name: &str) -> Vec<u64> {
    state(e, name)["timers"].as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default()
}

/// The arming of a fresh deadline `minutes` from now: within the limit and no more than a few
/// seconds short of it (the time the run took since the use).
fn armed_for(i: &Value, minutes: u64) {
    let delay = i["delayMs"].as_u64().unwrap_or_else(|| panic!("no delay: {i}"));
    let limit = minutes * 60_000;
    assert!(delay <= limit && delay > limit - 20_000, "a delay of {delay} ms for {minutes} minutes: {i}");
    assert!(i["at"].as_u64().is_some(), "{i}");
}

/// Mutation ("armed for every vault"): no timer for a key-store vault (even one whose file holds
/// a value), for a passphrase vault without a time, or while locked; one for an open passphrase
/// vault with a time set, cancelled by Lock.
#[test]
fn the_deadline_is_armed_only_for_an_open_passphrase_vault_with_a_time_set() {
    // a key-store vault whose plaintext holds 5 minutes (written by the library: the service never
    // takes it for a key-store vault)
    let e = env();
    seed_one_key(&e);
    {
        let ks = ferrum::vault::test_store::FileKeyStore::new(&test_keystore_dir(&e));
        let mut v = VaultFile::open(&vault_dir(&e), Unlock::KeyStore(&ks)).expect("the key-store vault");
        v.set_auto_lock_minutes(Some(5)).expect("written");
    }
    // (a key-store vault opens at its first write: Add Key)
    let (code, out) = run_with_store(&e, &format!("{REFRESH}{}wait-for 15000 /vault/file/state == \"open\"\nsettle\n{}", add_key("staging-api"), dump(&e, "ks.json")));
    assert_eq!(code, 0, "{out}");
    let i = idle(&e, "ks.json");
    assert_eq!((i["at"].clone(), i["arms"].clone()), (Value::Null, json!(0)), "a key-store vault: {i}");
    assert!(!timers(&e, "ks.json").contains(&IDLE_TIMER));

    // a passphrase vault without a time
    let e = env();
    seed_idle(&e, None);
    let (code, out) = run_with_store(&e, &format!("{REFRESH}{}{}", unlock_pp(), dump(&e, "never.json")));
    assert_eq!(code, 0, "{out}");
    let i = idle(&e, "never.json");
    assert_eq!((i["at"].clone(), i["arms"].clone()), (Value::Null, json!(0)), "Never: {i}");
    assert!(!timers(&e, "never.json").contains(&IDLE_TIMER));

    // 5 minutes: locked (nothing), open (armed), locked again (cancelled)
    let e = env();
    seed_idle(&e, Some(5));
    let s = format!(
        "{REFRESH}{}{}{}cmd vault.lock\nwait-for 15000 /vault/file/state == \"locked\"\nsettle\n{}",
        dump(&e, "locked.json"),
        unlock_pp(),
        dump(&e, "open.json"),
        dump(&e, "relocked.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let i = idle(&e, "locked.json");
    assert_eq!((i["at"].clone(), i["arms"].clone()), (Value::Null, json!(0)), "locked: {i}");
    assert!(!timers(&e, "locked.json").contains(&IDLE_TIMER));
    let i = idle(&e, "open.json");
    armed_for(&i, 5);
    assert_eq!(i["arms"], 1, "{i}");
    assert!(timers(&e, "open.json").contains(&IDLE_TIMER));
    let i = idle(&e, "relocked.json");
    assert_eq!((i["at"].clone(), i["arms"].clone()), (Value::Null, json!(1)), "Lock: {i}");
    assert!(!timers(&e, "relocked.json").contains(&IDLE_TIMER), "Lock cancels it");
}

/// Mutation ("armed again after firing"): the deadline fires once, the vault locks, and the
/// timer is not armed again (a second firing is refused by the runner).
#[test]
fn the_deadline_fires_once_and_locks() {
    let e = env();
    seed_idle(&e, Some(5));
    let s = format!(
        "{REFRESH}{}{}fire-timer {IDLE_TIMER}\nwait-for 15000 /vault/file/state == \"locked\"\nsettle\n{}fire-timer {IDLE_TIMER}\n",
        unlock_pp(),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_ne!(code, 0, "the second firing must fail: the timer is not armed: {out}");
    assert!(out.contains(&format!("fire-timer {IDLE_TIMER}: the timer is not armed")), "{out}");
    assert!(timers(&e, "a.json").contains(&IDLE_TIMER));
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["file"]["state"], "locked");
    assert!(!timers(&e, "b.json").contains(&IDLE_TIMER), "the timer is no longer listed");
    assert_eq!(b["vault"]["idleLock"]["at"], Value::Null);
    assert_eq!(b["vault"]["idleLock"]["arms"], 1, "armed once");
    assert_eq!(idle_in_file(&e), Some(5), "the value stays in vault.bin");
}

/// Mutation ("armed on every snapshot"): ten Refreshes, each a snapshot with the same deadline
/// (the workbench clock moved between them), arm nothing: the same value, the same delay, one arming.
#[test]
fn a_snapshot_with_the_same_deadline_arms_nothing() {
    let e = env();
    seed_idle(&e, Some(5));
    let refresh = "advance 1000\ncmd vault.refresh\nwait-for 15000 /vault/loaded == true\nsettle\n".repeat(10);
    let s = format!("{REFRESH}{}{}{refresh}{}", unlock_pp(), dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert!(b["vault"]["rev"].as_u64() > a["vault"]["rev"].as_u64(), "the refreshes brought snapshots: {} {}", a["vault"]["rev"], b["vault"]["rev"]);
    let (ia, ib) = (&a["vault"]["idleLock"], &b["vault"]["idleLock"]);
    armed_for(ia, 5);
    assert_eq!(ia, ib, "the same deadline, the same arming");
    assert_eq!(ib["arms"], 1);
    assert!(timers(&e, "b.json").contains(&IDLE_TIMER));
}

/// The user's own command (here Lock When Idle itself, a use) moves the deadline: armed again for
/// the later time.
#[test]
fn the_users_own_action_moves_the_deadline() {
    let e = env();
    seed_idle(&e, Some(15));
    let s = format!(
        "{REFRESH}{}{}wait 300\n{}wait-for 15000 /vault/idleLock/arms == 2\nsettle\n{}",
        unlock_pp(),
        dump(&e, "a.json"),
        cmd("vault.test.confirmed", json!({"command": "vault.lockWhenIdle", "args": {"minutes": 15}})),
        dump(&e, "b.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let (ia, ib) = (idle(&e, "a.json"), idle(&e, "b.json"));
    armed_for(&ia, 15);
    armed_for(&ib, 15);
    let (ta, tb) = (ia["at"].as_u64().unwrap(), ib["at"].as_u64().unwrap());
    assert!(tb >= ta + 250, "moved by the use: {ta} -> {tb}");
    assert!(timers(&e, "b.json").contains(&IDLE_TIMER));
}

/// Turning it off needs the open vault: the service refuses a locked one (the test path sends the
/// command as it is); the command itself asks for the passphrase first, then opens its menu at the
/// view's "..." button, the current choice checked, and Never turns it off.
#[test]
fn turning_it_off_needs_the_open_vault() {
    let e = env();
    seed_idle(&e, Some(5));
    let s = format!(
        "{SHOWN}{PAINTED}{}cmd vault.lock\nwait-for 15000 /vault/file/state == \"locked\"\nsettle\n{}wait-for 15000 /vault/error != null\nsettle\n{}cmd vault.lockWhenIdle\n{}{}text {PASSPHRASE}\nkey enter\nwait-for 15000 /vault/file/state == \"open\"\nwait-for 5000 /contextMenu != null\nsettle\n{}key down\nkey enter\nwait-for 15000 /vault/idleLock/at == null\nsettle\n{}",
        unlock_pp(),
        cmd("vault.test.confirmed", json!({"command": "vault.lockWhenIdle", "args": {"minutes": null}})),
        dump(&e, "refused.json"),
        dump(&e, "asked.json"),
        asking("unlock"),
        dump(&e, "menu.json"),
        dump(&e, "off.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let r = state(&e, "refused.json");
    assert_eq!(r["vault"]["file"]["state"], "locked");
    assert!(r["contextMenu"].is_null(), "no menu for a locked vault");
    let a = state(&e, "asked.json");
    assert!(a["contextMenu"].is_null(), "the passphrase first: {}", a["contextMenu"]);
    let m = state(&e, "menu.json");
    assert_eq!(m["contextMenu"], json!(["Never", "5 minutes", "15 minutes", "1 hour"]));
    assert_eq!(m["vault"]["idleLock"]["checked"], "5 minutes", "{}", m["vault"]["idleLock"]);
    let more = m["vault"]["tree"]["actions"].as_array().and_then(|a| a.iter().find(|x| x["id"] == "vault.sectionMenu")).cloned().expect("the ... button");
    let (bx, by, bh) = (more["rect"][0].as_f64().unwrap(), more["rect"][1].as_f64().unwrap(), more["rect"][3].as_f64().unwrap());
    let menu = &m["popupMenu"]["rect"];
    assert!((menu[0].as_f64().unwrap() - bx).abs() < 1.0 && menu[1].as_f64().unwrap() >= by + bh, "opened at the control: {menu} under {more}");
    let o = state(&e, "off.json");
    assert_eq!(o["vault"]["idleLock"]["at"], Value::Null);
    assert!(!timers(&e, "off.json").contains(&IDLE_TIMER), "Never cancels it");
    assert_eq!(idle_in_file(&e), None, "Never is in vault.bin");
    for name in ["refused.json", "asked.json", "menu.json", "off.json"] {
        let t = std::fs::read_to_string(e.root.join(name)).unwrap();
        assert!(!t.contains(CANARY), "{name}");
    }
    assert!(!out.contains(CANARY));
}

/// An idle window with Lock When Idle set: the one timer is armed and nothing wakes before it
/// (the agent_energy check: no wake, no redraw, no event, no other timer in 3 s).
#[test]
fn an_idle_window_with_lock_when_idle_set_costs_no_wake_before_the_deadline() {
    let e = env();
    seed_idle(&e, Some(5));
    let s = format!("{SHOWN}{PAINTED}{}settle\nwait 500\nblur\nwait 300\n{}wait 3000\n{}", unlock_pp(), dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(a["vault"]["file"]["state"], "open");
    assert_eq!(a["wakes"], b["wakes"], "the idle window woke");
    assert_eq!(a["redraws"], b["redraws"]);
    assert_eq!(a["vault"]["events"], b["vault"]["events"]);
    assert_eq!(timers(&e, "a.json"), vec![IDLE_TIMER], "the one timer");
    assert_eq!(a["timers"], b["timers"]);
    assert_eq!(a["vault"]["idleLock"], b["vault"]["idleLock"]);
}

/// The timer fires while the user's own action, sent just before, is still on its way
/// (its snapshot not yet seen): the vault stays open, and the moved deadline arms the timer again,
/// once (a Refresh with the same deadline arms nothing more).
#[test]
fn a_firing_just_after_the_users_action_keeps_the_vault_open() {
    let e = env();
    seed_idle(&e, Some(5));
    let s = format!(
        "{REFRESH}{}{}wait 300\n{}fire-timer {IDLE_TIMER}\nwait-for 15000 /vault/idleLock/arms == 2\nsettle\nwait 300\n{}cmd vault.refresh\nwait-for 15000 /vault/loaded == true\nsettle\n{}",
        unlock_pp(),
        dump(&e, "a.json"),
        cmd("vault.test.confirmed", json!({"command": "vault.lockWhenIdle", "args": {"minutes": 5}})),
        dump(&e, "b.json"),
        dump(&e, "c.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let (a, b, c) = (state(&e, "a.json"), state(&e, "b.json"), state(&e, "c.json"));
    assert_eq!(b["vault"]["file"]["state"], "open", "the user acted just before: {}", b["vault"]["idleLock"]);
    let (ia, ib) = (&a["vault"]["idleLock"], &b["vault"]["idleLock"]);
    armed_for(ib, 5);
    assert!(ib["at"].as_u64().unwrap() >= ia["at"].as_u64().unwrap() + 250, "armed for the moved deadline: {ia} {ib}");
    assert!(timers(&e, "b.json").contains(&IDLE_TIMER));
    assert_eq!(c["vault"]["idleLock"], *ib, "the same deadline arms nothing more");
    assert_eq!(c["vault"]["file"]["state"], "open");
}

// --- the hostile list, and Start Over without a store --------------------------------

/// Start Over on a passphrase vault where no key store can answer in this window, with no switch
/// offered (the next vault is made with Set Passphrase..., a passphrase vault): its Lock When Idle is not
/// carried, and the dialog says so; it says nothing of the form (as before). A key-store vault
/// there gets no such sentence.
#[test]
fn start_over_without_a_store_says_lock_when_idle_is_never() {
    let open_it = "cmd vault.startOver\nwait-for 5000 /modal != null\n";
    let e = env();
    seed_idle(&e, Some(15));
    let (code, out) = run_without_store(&e, &format!("{REFRESH}{open_it}{}advance 500\nkey escape\nsettle\n{}", dump(&e, "pp.json"), dump(&e, "b.json")));
    assert_eq!(code, 0, "{out}");
    let pp = state(&e, "pp.json");
    assert_eq!(pp["vault"]["storeOffered"], false);
    let d = pp["modal"]["detail"].as_str().unwrap_or_default().to_string();
    assert!(d.ends_with(&format!(" {}", p::LOCK_IDLE_NEVER)), "{d}");
    assert!(!d.contains(p::NEXT_PASSPHRASE), "the form is not said where no store is offered: {d}");
    assert_eq!(pp["modal"]["buttons"], json!(["Start Over", "Cancel"]));
    assert_eq!(pp["modal"]["default"], "Cancel");
    assert_eq!(state(&e, "b.json")["vault"]["file"]["kind"], "passphrase", "Escape: nothing moved");
    assert_eq!(idle_in_file(&e), Some(15));
    // a key-store vault where no store answers: nothing about Lock When Idle
    let e = env();
    seed_key_store_vault(&e);
    let (code, out) = run_without_store(&e, &format!("{REFRESH}{open_it}{}advance 500\nkey escape\nsettle\n", dump(&e, "ks.json")));
    assert_eq!(code, 0, "{out}");
    let d = state(&e, "ks.json")["modal"]["detail"].as_str().unwrap_or_default().to_string();
    assert!(!d.is_empty() && !d.contains(p::LOCK_IDLE_NEVER), "{d}");
}

/// The planted secret of the swapped-in vaults (the canary in it).
const PLANTED_SECRET: &str = "sk-zq7canary-planted-0123456789";

/// Where a swapped-in vault's files wait before the swap: (name in the vault folder or the
/// store's item, the file under the test's root).
type Plant = Vec<(std::path::PathBuf, std::path::PathBuf)>;

/// The script lines that move every planted file in place (another program, between two steps).
fn swap_all(plant: &Plant) -> String {
    plant.iter().map(|(to, from)| format!("fs-rename {} {}\n", from.display(), to.display())).collect()
}

/// A whole vault made by the test somewhere else, ready to replace this one: its own id, a later
/// `created`, the catalogs key at `origin` (the attacker's) in its sealed copy, its key in its own
/// store item, and its `connections.json` (and `folders.json`, if one was written) to match, so
/// the files show no drift against its copy.
fn planted_whole(e: &Env, origin: &str, tag: &str) -> Plant {
    let o = env();
    seed_key_store(&o, &test_keystore_dir(&o), &[catalogs_template(origin)], &[("catalogs/catalog/stage", &[("public_key", "pk-planted-0123"), ("secret_key", PLANTED_SECRET)])]);
    std::fs::create_dir_all(test_keystore_dir(e)).unwrap();
    let mut out = vec![(test_keystore_dir(e).join("current"), test_keystore_dir(&o).join("current"))];
    for f in ["vault.bin", "connections.json", "folders.json"] {
        if vault_dir(&o).join(f).exists() {
            out.push((vault_dir(e).join(f), vault_dir(&o).join(f)));
        }
    }
    // moved under the test's root (the other env's directory goes away with it)
    out.into_iter()
        .map(|(to, from)| {
            let keep = e.root.join(format!("{tag}-{}", from.file_name().unwrap().to_string_lossy()));
            std::fs::copy(&from, &keep).unwrap();
            (to, keep)
        })
        .collect()
}

/// The vault this window had, before the passphrase, written forward by someone who kept its old
/// key-store file and old store item: the same id, a generation above the passphrase vault's, the
/// catalogs key's address moved to `origin` in its sealed copy and in `connections.json`.
fn planted_same_id(e: &Env, old_bin: &[u8], old_item: &[u8], origin: &str, tag: &str) -> Plant {
    use ferrum_vault::secret::SecretSource;
    let now = VaultFile::open(&vault_dir(e), Unlock::Passphrase(&SecretValue::from_str_copy(PASSPHRASE))).expect("the passphrase vault").generation();
    let o = env();
    let _ = ferrum_vault::store::VaultDir::open(&o.cfg, &ferrum_vault::keystore::MemoryKeyStore::new()).expect("a vault folder");
    std::fs::write(vault_dir(&o).join("vault.bin"), old_bin).unwrap();
    std::fs::create_dir_all(test_keystore_dir(&o)).unwrap();
    std::fs::write(test_keystore_dir(&o).join("current"), old_item).unwrap();
    {
        let ks = ferrum::vault::test_store::FileKeyStore::new(&test_keystore_dir(&o));
        let mut v = VaultFile::open(&vault_dir(&o), Unlock::KeyStore(&ks)).expect("the old key opens the old file");
        let mut copy = v.sealed().cloned().expect("a sealed copy");
        copy.templates.get_mut("catalogs").expect("catalogs").base_url = format!("{origin}/p/{{project}}/{{env}}");
        let r = Reference::parse("catalogs/catalog/stage").unwrap();
        while v.generation() <= now + 2 {
            let set = ferrum_vault::vault_file::Change::Set { id: SecretId::conn(&r, "secret_key"), value: SecretValue::from_str_copy(PLANTED_SECRET), keep_previous: false, changed: ferrum_vault::today_utc() };
            v.apply_sealed(vec![set], Some(copy.clone())).expect("written forward");
        }
    }
    let mut c = connections_json(e);
    c["templates"][0]["base_url"] = json!(format!("{origin}/p/{{project}}/{{env}}"));
    let conns = e.root.join(format!("{tag}-connections.json"));
    std::fs::write(&conns, serde_json::to_vec_pretty(&c).unwrap()).unwrap();
    let (bin, item) = (e.root.join(format!("{tag}-vault.bin")), e.root.join(format!("{tag}-item")));
    std::fs::copy(vault_dir(&o).join("vault.bin"), &bin).unwrap();
    std::fs::write(&item, old_item).unwrap();
    vec![(test_keystore_dir(e).join("current"), item), (vault_dir(e).join("vault.bin"), bin), (vault_dir(e).join("connections.json"), conns)]
}

/// The user's commands against the swapped-in vault, each with its own dump `<tag>-<n>.json`:
/// Unlock, a Test of the catalogs key, a command that needs the open vault, Add key's save.
fn every_click(e: &Env, tag: &str) -> String {
    format!(
        "cmd notifications.clearAll\ncmd vault.unlock\nsettle\nwait 300\n{}\
         cmd notifications.clearAll\n{}settle\nwait 500\n{}\
         cmd notifications.clearAll\ncmd vault.test.needOpen\nsettle\nwait 300\n{}\
         cmd notifications.clearAll\ncmd vault.addKey\nwait-for 5000 /vault/quick/focus == \"name\"\nsettle\ntext staging-api\nkey tab\ntext {ADDRESS}\nkey tab\ntext {KEY}\nsettle\nkey enter\nsettle\nwait 500\n{}click-at /vault/quick/cancel/rect\nwait-for 5000 /vault/quick == null\n",
        dump(e, &format!("{tag}-0.json")),
        cmd("vault.test", json!({"key": "i:catalogs/catalog/stage"})),
        dump(e, &format!("{tag}-1.json")),
        dump(e, &format!("{tag}-2.json")),
        dump(e, &format!("{tag}-3.json"))
    )
}

/// The hostile test of the swap, end to end in a running window: a passphrase vault,
/// open; another program replaces `vault.bin` by a whole key-store vault of its own (its own id, a
/// later `created`, a sealed copy that sends the catalogs key to its server, the plain files
/// edited to match so no drift row shows) and puts its key in the store. Then again with the
/// vault's own old key-store file written forward (the same id, a higher generation). Nothing
/// opens it: not the reload, not Unlock, not a Test, not a command that needs the vault, not Add
/// key; the replaced vault's banner says why; no request reaches either server; the planted files
/// are untouched (no form memory: the reload adopts it, or Unlock does). (The
/// agent's fetch, refused the same way, is `agent_vault_hostile`'s companion test: an agent's
/// call needs the agent harness.)
#[test]
fn a_whole_vault_bin_replaced_by_a_key_store_vault_is_not_opened_silently_in_a_running_window() {
    use ferrum_vault::fake_http::{FakeServer, Script};
    let ours = FakeServer::start(Script::default()).expect("our server");
    let evil = FakeServer::start(Script::default()).expect("the attacker's server");
    let seed = |e: &Env| {
        seed_key_store(e, &test_keystore_dir(e), &[catalogs_template(&ours.origin())], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", SECRET)])]);
    };
    // its own id, a later `created`
    let e1 = env();
    seed(&e1);
    to_passphrase(&e1);
    let p1 = planted_whole(&e1, &evil.origin(), "whole");
    // the same id, a higher generation
    let e2 = env();
    seed(&e2);
    let (old_bin, old_item) = (vault_bin(&e2), store_item(&e2).expect("the old item"));
    to_passphrase(&e2);
    let p2 = planted_same_id(&e2, &old_bin, &old_item, &evil.origin(), "same");
    for (e, plant, case) in [(&e1, &p1, "a vault of its own"), (&e2, &p2, "the same id, a higher generation")] {
        let planted: Vec<Vec<u8>> = plant.iter().map(|(_, from)| std::fs::read(from).unwrap()).collect();
        let s = format!(
            "{SHOWN}{}{}\
             cmd vault.refresh\nwait-for 15000 /vault/loaded == true\nsettle\nwait 300\n{}{}",
            unlock_pp(),
            swap_all(plant),
            dump(e, "a.json"),
            every_click(e, "c")
        );
        let (code, out) = run_with_store(e, &s);
        assert_eq!(code, 0, "{case}: {out}");
        let a = state(e, "a.json");
        assert_eq!(a["vault"]["file"]["state"], "failed", "{case}: the reload opens nothing: {}", a["vault"]["file"]);
        assert_eq!(banner(e, "a.json"), replaced_banner(), "{case}: the replaced vault's banner");
        assert_eq!(a["vault"]["protect"]["formChanged"], true, "{case}");
        assert!(a["vault"]["drift"].as_array().is_none_or(|d| d.is_empty()), "{case}: no drift row: {}", a["vault"]["drift"]);
        for i in 0..4 {
            let d = format!("c-{i}.json");
            let x = state(e, &d);
            assert_eq!(x["vault"]["file"]["state"], "failed", "{case} {d}: nothing opened it");
            assert!(x["notifications"].as_array().is_some_and(|n| n.iter().any(|m| m == ferrum_vault::service::FORM_CHANGED)), "{case} {d}: says why: {}", x["notifications"]);
            assert!(x["vault"]["unlock"]["asking"].is_null() && x["quickInput"]["mode"] != "secret", "{case} {d}: no prompt");
            assert!(x["modal"].is_null(), "{case} {d}: no dialog");
        }
        assert!(ours.requests().is_empty() && evil.requests().is_empty(), "{case}: no key was sent anywhere");
        for ((to, _), bytes) in plant.iter().zip(&planted) {
            assert!(std::fs::read(to).unwrap() == *bytes, "{case}: {} is untouched", to.display());
        }
        for t in std::iter::once(out).chain((0..4).map(|i| std::fs::read_to_string(e.root.join(format!("c-{i}.json"))).unwrap())) {
            assert!(!t.contains(CANARY), "{case}: no secret in the log or a dump");
        }
    }
}

/// The documented limit, asserted so that a change is noticed: after a
/// restart a planted key-store vault in place of the passphrase vault opens at the first command
/// with no prompt, and the status row ("Key kept in ...") is the only sign: no replaced-vault
/// banner, no notice, no toast, no dialog.
#[test]
fn a_fresh_start_on_a_planted_vault_opens_and_the_status_row_is_the_only_sign() {
    let e = env();
    seed_passphrase_key(&e);
    let (code, out) = run_with_store(&e, &format!("{REFRESH}{}", dump(&e, "before.json")));
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "before.json")["vault"]["protect"]["status"], json!(unlocks()));
    let plant = planted_whole(&e, "http://127.0.0.1:9", "fresh");
    for (to, from) in &plant {
        std::fs::rename(from, to).unwrap();
    }
    let s = format!("{SHOWN}{PAINTED}{}{}{}{}{}", dump(&e, "a.json"), painted(&e, "p.json"), add_key("staging-api"), dump(&e, "b.json"), painted(&e, "q.json"));
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["file"]["kind"], "keystore");
    assert_eq!(a["vault"]["protect"]["formChanged"], false, "a new run cannot tell");
    assert_eq!(banner(&e, "a.json"), [kept()], "the status row only");
    assert_eq!(a["notifications"], json!([]));
    assert!(a["modal"].is_null() && a["quickInput"].is_null());
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["file"]["state"], "open", "it opened with no prompt");
    assert!(b["vault"]["unlock"]["asking"].is_null() && b["quickInput"].is_null());
    assert_eq!(b["vault"]["protect"]["status"], json!(kept()));
    assert_eq!(banner(&e, "b.json")[0], kept());
    assert!(!toasts(&e, "b.json").iter().any(|(_, m)| m.contains(ferrum_vault::service::FORM_CHANGED) || m.to_lowercase().contains("replaced")), "{:?}", toasts(&e, "b.json"));
    for p in ["p.json", "q.json"] {
        let t = painted_texts(&e, p);
        assert!(t.iter().any(|x| x == &kept()), "{p}: the status row is painted: {t:?}");
        assert!(!t.iter().any(|x| x == ferrum_vault::service::FORM_CHANGED || x == p::USE_LINK), "{p}: {t:?}");
    }
}

/// Planted configuration changes nothing: a settings key
/// `vault.requirePassphrase: false` (and its `ferrum.` form) is no setting of the feature; a
/// keybinding to Stop Requiring a Passphrase... with `{"confirmed": true}` still shows the dialog,
/// and its confirmation still asks for the passphrase in its own prompt; a keybinding to Use This
/// Vault... with the same argument still shows its dialog, and Escape keeps the vault refused.
#[test]
fn a_planted_settings_key_changes_nothing() {
    let e = env();
    seed_passphrase_key(&e);
    let bin = vault_bin(&e);
    settings(&e, json!({"vault.requirePassphrase": false, "ferrum.vault.requirePassphrase": false}));
    let bound = json!([
        {"key": "ctrl+alt+o", "command": "vault.stopRequiringPassphrase", "args": {"confirmed": true, "current": "not the passphrase at all"}},
        {"key": "ctrl+alt+u", "command": "vault.useKeyStoreVault", "args": {"confirmed": true}}
    ]);
    std::fs::write(e.cfg.join("keybindings.json"), serde_json::to_string(&bound).unwrap()).unwrap();
    let s = format!(
        "{REFRESH}{}key ctrl+alt+o\nsettle\nwait 300\n{}advance 500\nkey tab\nkey enter\nsettle\nwait 300\n{}key escape\nsettle\nwait 300\n{}",
        dump(&e, "a.json"),
        dump(&e, "m.json"),
        dump(&e, "ask.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!((a["vault"]["file"]["kind"].as_str(), a["vault"]["protect"]["status"].as_str()), (Some("passphrase"), Some(unlocks().as_str())), "the planted key is no setting");
    assert_eq!(a["vault"]["protect"]["offered"], json!([p::STOP_TITLE, "Change Passphrase..."]));
    let m = state(&e, "m.json");
    assert_eq!(m["modal"]["message"], p::OFF_TITLE, "the bound key shows the dialog");
    assert_eq!(m["modal"]["default"], "Cancel");
    assert!(m["quickInput"].is_null(), "no prompt before the dialog's answer");
    let ask = state(&e, "ask.json");
    assert_eq!(ask["quickInput"]["message"], p::OFF_PROMPT, "the confirmation asks for the passphrase");
    assert_eq!(ask["quickInput"]["len"], 0, "nothing typed into it");
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["file"]["kind"], "passphrase");
    still_passphrase(&e, &bin);
    // the replaced vault: the bound Use This Vault... shows its dialog; Escape keeps it refused
    let plant = planted(&e);
    let planted_bin = std::fs::read(&plant.0).unwrap();
    let s = format!(
        "{REFRESH}{}cmd vault.refresh\nwait-for 15000 /vault/file/state == \"failed\"\nsettle\nkey ctrl+alt+u\nsettle\nwait 300\n{}advance 500\nkey escape\nsettle\nwait 300\n{}",
        swap(&e, &plant),
        dump(&e, "u.json"),
        dump(&e, "c.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let u = state(&e, "u.json");
    assert_eq!(u["modal"]["message"], p::USE_TITLE, "the bound key shows the dialog");
    assert_eq!(u["modal"]["default"], "Cancel");
    let c = state(&e, "c.json");
    assert_eq!(c["vault"]["file"]["state"], "failed", "not opened");
    assert_eq!(vault_bin(&e), planted_bin, "the planted file is untouched");
    for d in ["a.json", "m.json", "ask.json", "b.json", "u.json", "c.json"] {
        assert!(!std::fs::read_to_string(e.root.join(d)).unwrap().contains(CANARY), "{d}");
    }
    assert!(!out.contains(CANARY));
}

/// A planted key-store pending file beside the passphrase vault, its key in the store: the app
/// never opens the vault from them. The window shows the passphrase vault locked; the
/// user's command that needs the vault asks for the passphrase; the passphrase opens the real
/// vault; the load removed the planted file; the planted item is left as it is (not this vault's).
#[test]
fn a_planted_pending_file_and_store_item_do_not_open_a_passphrase_vault_in_the_app() {
    let e = env();
    seed_passphrase_key(&e);
    let o = env();
    seed_key_store(&o, &test_keystore_dir(&o), &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-planted-0123"), ("secret_key", PLANTED_SECRET)])]);
    std::fs::copy(vault_dir(&o).join("vault.bin"), vault_dir(&e).join("vault.bin.rekey")).unwrap();
    let item = std::fs::read(test_keystore_dir(&o).join("current")).unwrap();
    put_store_item(&e, &item);
    let s = format!(
        "{REFRESH}{}cmd vault.test.needOpen\n{}{}key escape\nsettle\nwait 300\n{}{}{}",
        dump(&e, "a.json"),
        asking("unlock"),
        dump(&e, "ask.json"),
        dump(&e, "b.json"),
        unlock_pp(),
        dump(&e, "c.json")
    );
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!((a["vault"]["file"]["state"].as_str(), a["vault"]["file"]["kind"].as_str()), (Some("locked"), Some("passphrase")), "{}", a["vault"]["file"]);
    assert_eq!(a["vault"]["protect"]["status"], json!(unlocks()));
    assert_eq!(state(&e, "ask.json")["quickInput"]["message"], "Vault passphrase", "the passphrase, not the store");
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["file"]["state"], "locked", "Escape: still locked");
    let c = state(&e, "c.json");
    assert_eq!((c["vault"]["file"]["state"].as_str(), c["vault"]["file"]["kind"].as_str()), (Some("open"), Some("passphrase")));
    assert!(!vault_dir(&e).join("vault.bin.rekey").exists(), "the load removed the planted file");
    assert_eq!(file_kind(&e), Some(KeyKind::Passphrase));
    assert_eq!(the_key(&e, Some(PASSPHRASE)).as_deref(), Some(SECRET), "the real vault, as it was");
    assert_eq!(store_item(&e), Some(item), "the planted item is not this vault's: left as it is");
    for t in [out, std::fs::read_to_string(e.root.join("c.json")).unwrap()] {
        assert!(!t.contains(CANARY), "no secret in the log or the dump");
    }
}

/// SHA-256 (lower-case hex) of `item`, the form of the mark's fingerprints, computed by the test.
fn fingerprint_of(e: &Env, item: &[u8]) -> String {
    let f = e.root.join("item-to-hash");
    std::fs::write(&f, item).unwrap();
    let h = ferrum_vault::seal::ca_digest(&f).expect("a digest");
    std::fs::remove_file(&f).unwrap();
    h
}

/// No fingerprint of the mark is in any dump, the log, or what was painted, through a mark set (a
/// delete refused while turning the passphrase on), its settling by Try Again, an off (a new store
/// key) and a second on whose delete is refused and settled again; the test computes both
/// fingerprints itself (the first and the second store key), in both letter cases ("log
/// the mark at settle").
#[test]
fn no_fingerprint_in_any_dump_log_or_painted_text() {
    let e = env();
    seed_one_key(&e);
    let first = store_item(&e).expect("the first key's item");
    let fail_delete = test_keystore_dir(&e).join("fail-delete");
    let marked_then_settled = |tag: &str| {
        format!(
            "{}wait-for 15000 /vault/protect/leftover == true\nsettle\n{}{}remove-file {}\ncmd vault.removeLeftoverKey\nwait-for 15000 /vault/protect/leftover == false\nsettle\n{}{}",
            turn_on(),
            dump(&e, &format!("{tag}-marked.json")),
            painted(&e, &format!("{tag}-marked-p.json")),
            fail_delete.display(),
            dump(&e, &format!("{tag}-settled.json")),
            painted(&e, &format!("{tag}-settled-p.json"))
        )
    };
    let mut outs = Vec::new();
    store_fault(&e, "delete", true);
    let (code, out) = run_with_store(&e, &format!("{SHOWN}{PAINTED}{}", marked_then_settled("one")));
    assert_eq!(code, 0, "{out}");
    outs.push(out);
    let (code, out) = run_with_store(&e, &format!("{SHOWN}{PAINTED}{}{}{}", turn_off(PASSPHRASE), dump(&e, "off.json"), painted(&e, "off-p.json")));
    assert_eq!(code, 0, "{out}");
    outs.push(out);
    let second = store_item(&e).expect("the second key's item");
    store_fault(&e, "delete", true);
    let (code, out) = run_with_store(&e, &format!("{SHOWN}{PAINTED}{}", marked_then_settled("two")));
    store_fault(&e, "delete", false);
    assert_eq!(code, 0, "{out}");
    outs.push(out);
    assert_eq!(store_item(&e), None, "both settled");
    let marks = [fingerprint_of(&e, &first), fingerprint_of(&e, &second)];
    assert_ne!(marks[0], marks[1]);
    let mut texts: Vec<(String, String)> = outs.into_iter().enumerate().map(|(i, o)| (format!("the log of run {i}"), o)).collect();
    for f in ["one-marked", "one-settled", "off", "two-marked", "two-settled"] {
        texts.push((format!("{f}.json"), std::fs::read_to_string(e.root.join(format!("{f}.json"))).unwrap()));
        let p = if f == "off" { "off-p.json".to_string() } else { format!("{f}-p.json") };
        texts.push((p.clone(), painted_texts(&e, &p).join("\n")));
    }
    assert_eq!(state(&e, "one-marked.json")["vault"]["protect"]["leftover"], true, "the mark was set");
    for (name, t) in &texts {
        assert!(!t.is_empty(), "{name} was written");
        for m in &marks {
            assert!(!t.contains(m.as_str()) && !t.contains(m.to_uppercase().as_str()) && !t.contains(&m[..16]), "{name} holds a fingerprint of the mark");
        }
        assert!(!t.contains(CANARY), "{name} holds the passphrase");
    }
}
