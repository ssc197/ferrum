//! Windows Hello's Protection row and the Settings entry "Protect the Vault with", end to end
//! with the test key store and the fake Windows Hello (`FERRUM_VAULT_FAKE_HELLO=1`, a scripted
//! debug run): never the system's store or Windows Hello. Each test names its store.

use crate::vault_env::*;
use ferrum::vault::protect as p;
use ferrum_vault::vault_file::{KeyKind, VaultFile};
use serde_json::{Value, json};

fn store() -> &'static str {
    p::store_name(cfg!(windows))
}

fn banner(e: &Env, name: &str) -> Vec<String> {
    state(e, name)["vault"]["unlock"]["banner"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn file_kind(e: &Env) -> Option<KeyKind> {
    VaultFile::probe(&vault_dir(e)).expect("probe")
}

/// Where Windows Hello is offered (the fake one): the status row is the Protection row with
/// Use Windows Hello under it; Settings lists "Protect the Vault with" showing the vault's form,
/// and choosing Windows Hello there opens the same confirmation as the menu, writing nothing to
/// settings.json.
#[test]
fn where_windows_hello_is_offered_the_protection_row_and_the_setting_offer_it() {
    let e = env();
    seed_key_store_vault(&e);
    let dir = test_keystore_dir(&e).to_string_lossy().into_owned();
    let vars = [("FERRUM_TEST_KEYSTORE", dir.as_str()), ("FERRUM_VAULT_FAKE_HELLO", "1")];
    let key = "ferrum.vault.protection";
    let s = format!(
        "{REFRESH}{}key ctrl+,\nsettle\nclick-at /settingsEditor/search\ntype protect the vault\nsettle\n{}{}wait-for 5000 /modal != null\n{}",
        dump(&e, "row.json"),
        dump(&e, "settings.json"),
        cmd("settings.action.setValue", json!({"key": key, "value": "windowsHello", "scope": "user"})),
        dump(&e, "m.json")
    );
    let (code, out) = run_with_env(&e, &s, &vars);
    assert_eq!(code, 0, "{out}");
    let b = banner(&e, "row.json");
    let row = format!("Protection: {}. Any program running as you can read the key.", store());
    assert_eq!(b.get(..2), Some(&[row.clone(), p::USE_HELLO_LINK.to_string()][..]), "{b:?}");
    assert_eq!(state(&e, "row.json")["vault"]["protect"]["status"], json!(row));
    let st = state(&e, "settings.json");
    let visible: Vec<&str> = st["settingsEditor"]["visible"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    assert!(visible.contains(&key), "{}", st["settingsEditor"]);
    assert_eq!(st["settingsEditor"]["values"][key], "credentialManager");
    assert_eq!(state(&e, "m.json")["modal"]["message"], "Unlock the vault with Windows Hello?");
    let detail = state(&e, "m.json")["modal"]["detail"].as_str().unwrap_or_default().to_string();
    assert!(detail.contains("The vault locks after 15 minutes without use; change it with Lock When Idle."), "{detail}");
    let file = std::fs::read_to_string(e.cfg.join("settings.json")).unwrap_or_default();
    assert!(!file.contains(key), "nothing written: {file}");
    assert_eq!(file_kind(&e), Some(KeyKind::KeyStore), "nothing switched without the user's answers");
}

/// Where Windows Hello is not offered, the status row keeps its sentence and has no action. With
/// the store switch offered (the test store) Settings still lists the entry for it; Windows Hello
/// is not among its choices (`setting_choices`, unit-tested).
#[test]
fn where_windows_hello_is_not_offered_the_status_row_is_as_before() {
    let e = env();
    seed_key_store_vault(&e);
    let dir = test_keystore_dir(&e).to_string_lossy().into_owned();
    let s = format!("{REFRESH}{}key ctrl+,\nsettle\nclick-at /settingsEditor/search\ntype protect the vault\nsettle\n{}", dump(&e, "row.json"), dump(&e, "settings.json"));
    let (code, out) = run_with_env(&e, &s, &[("FERRUM_TEST_KEYSTORE", dir.as_str())]);
    assert_eq!(code, 0, "{out}");
    let b = banner(&e, "row.json");
    assert_eq!(b.first(), Some(&format!("Key kept in {}.", store())), "{b:?}");
    assert!(!b.iter().any(|l| l == p::USE_HELLO_LINK || l == p::CHANGE_LINK), "{b:?}");
    let st = state(&e, "settings.json");
    let visible: Vec<&str> = st["settingsEditor"]["visible"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    assert!(visible.contains(&"ferrum.vault.protection"), "{}", st["settingsEditor"]);
}
