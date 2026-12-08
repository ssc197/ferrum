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
const NEW_PROMPT: &str = "New vault passphrase (at least 12 characters)";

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
        add_key("stage-azure"),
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
        ("pp-open.json", "open", unlocks(), vec![]),
        ("pp-locked.json", "locked", unlocks(), vec!["The vault is locked.".to_string(), "Unlock...".to_string()]),
    ] {
        let d = state(&e, name);
        assert_eq!(d["vault"]["file"]["state"], st, "{name}");
        let mut b = vec![want.clone()];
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
        "{SHOWN}{PAINTED}{}{}cmd vault.addKey\nwait-for 5000 /vault/quick/focus == \"name\"\nsettle\ntext stage-azure\nkey tab\ntext {ADDRESS}\nkey tab\ntext {KEY}\nsettle\n{}key enter\nwait-for 15000 /vault/counts/templates == 1\nwait-for 15000 /vault/file/state == \"open\"\nsettle\n{}{}click-at /vault/tree/actions/3/rect\nsettle\n{}key escape\nsettle\ncmd vault.lock\nwait-for 15000 /vault/file/state == \"locked\"\nsettle\n{}{}{}{}",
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
        add_key("stage-azure"),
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
    assert_eq!(pp["vault"]["protect"]["offered"], json!(["Change Passphrase...", "Lock"]));
    assert_eq!(pp["contextMenu"], json!(["Add Key...", "Add Template with Projects...", "Change Passphrase...", "Lock", "Clear Log", "Refresh"]));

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

/// A passphrase under 12 characters is refused in the prompt, which stays.
#[test]
fn a_short_passphrase_is_refused_in_the_prompt() {
    let e = env();
    seed_key_store_vault(&e);
    let (item, bin) = (store_item(&e), vault_bin(&e));
    let s = format!("{REFRESH}cmd vault.requirePassphrase\n{DIALOG_OK}{}text elevenchars\nkey enter\nwait 200\n{}", asking("set"), dump(&e, "a.json"));
    let (code, out) = run_with_store(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let msg = a["quickInput"]["message"].as_str().unwrap_or_default();
    assert!(msg.contains("at least 12 characters") && msg != NEW_PROMPT, "the reason replaced the message: {msg}");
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
    assert_eq!(banner(&e, "a.json"), [unlocks(), warned[0].1.clone(), p::TRY_AGAIN_LINK.to_string()]);
    let rows = state(&e, "go.json")["vault"]["tree"]["list"].clone();
    let link = rows.as_array().and_then(|r| r.iter().find(|x| x["label"] == p::TRY_AGAIN_LINK)).cloned().unwrap_or(Value::Null);
    assert_eq!(link["key"], "link:vault.removeLeftoverKey", "the row's link runs Try Again: {rows}");
    assert_eq!(a["vault"]["protect"]["leftover"], true, "the old key is still there");
    let b = state(&e, "b.json");
    assert_eq!(banner(&e, "b.json"), [unlocks()], "the row went");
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
    assert_eq!(banner(&e, "a.json"), [unlocks(), "The vault is locked.".to_string(), "Unlock...".to_string()]);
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
    let ids = ["vault.requirePassphrase", "vault.removeLeftoverKey"];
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
