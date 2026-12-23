//! The card under a selected key, "Who may use this key in this folder?": each switch changes
//! only its own setting, turning on asks what the menu path asks, and a state that is not a
//! plain on or off is shown as it is and never widened by a click. The real `ferrum` in
//! scripted headless mode.

#[path = "vault_env/mod.rs"]
mod vault_env;

use ferrum_vault::model::{Auth, Reads, quick_template};
use ferrum_vault::store::VaultDir;
use serde_json::{Value, json};
use vault_env::*;

const ORIGIN: &str = "https://api.example.com";
const KEY: &str = "t:staging-api";
/// Answers a question with its first button (the default is Cancel / Not Now).
const YES: &str = "wait-for 10000 /modal != null\nadvance 500\nkey tab\nkey enter\n";
/// Leaves a question with its default.
const NO: &str = "wait-for 10000 /modal != null\nadvance 500\nkey enter\n";
const SAVED: &str = "settle\nwait 500\n";

fn click(template: &str, choice: &str) -> String {
    cmd("vault.test.card", json!({"template": template, "choice": choice}))
}

/// The view shown, the vault open, `key` selected.
fn opened(key: &str) -> String {
    let select = cmd("vault.test.select", json!({ "key": key }));
    if !cfg!(windows) {
        return format!("{SHOWN}{}{select}settle\nwait 200\n", unlock());
    }
    // Windows: the vault's key is in the test key store; a click on a switch of the locked
    // card only opens it, and asks nothing
    let template = key.trim_start_matches("t:");
    let unlock = click(template, "reads");
    format!("{SHOWN}{select}settle\nwait 200\n{unlock}wait-for 15000 /vault/file/state == \"open\"\nsettle\nwait 200\n")
}

/// A key with one environment, not on for the folder, reads ask.
fn one_key(e: &Env, reads: bool) {
    let t = quick_template("staging-api", &format!("{ORIGIN}/v1"), Auth::Bearer { token: "token".into() }, reads).unwrap();
    seed(e, &[t], &[("staging-api/default", &[("token", "made-up-000000000000")])]);
}

fn go(e: &Env, script: &str) {
    let (code, out) = run(e, script);
    assert_eq!(code, 0, "{out}");
}

fn rows(st: &Value) -> Vec<Value> {
    st["vault"]["tree"]["list"].as_array().cloned().unwrap_or_default()
}

/// What the three switches show: true, false, or the word in a switch's place.
fn switches(e: &Env, name: &str) -> [Value; 3] {
    let st = state(e, name);
    let found: Vec<Value> = rows(&st).iter().filter(|r| r["kind"] == "Choice").map(|r| if r["on"].is_null() { r["text"].clone() } else { r["on"].clone() }).collect();
    found.try_into().unwrap_or_else(|f: Vec<Value>| panic!("three switches: {f:?} in {}", st["vault"]["tree"]["list"]))
}

fn card_text(e: &Env, name: &str) -> String {
    rows(&state(e, name)).iter().filter(|r| r["kind"].as_str().is_some_and(|k| k.starts_with("Card"))).filter_map(|r| r["text"].as_str().map(str::to_string)).collect::<Vec<_>>().join("\n")
}

fn reads_of(e: &Env) -> String {
    connections_json(e)["templates"][0]["environments"][0]["reads"].as_str().unwrap_or("ask").to_string()
}

#[test]
fn each_switch_changes_only_its_own_setting() {
    let e = env();
    one_key(&e, false);
    let s = [
        opened(KEY),
        dump(&e, "0.json"),
        // Agents: turning on asks, as the menu entry does
        click("staging-api", "agents"),
        "wait-for 10000 /modal/buttons/0 == \"Turn On\"\nadvance 500\nkey tab\nkey enter\n".into(),
        SAVED.into(),
        dump(&e, "1.json"),
        // Vault terminals: asks, and Not Now changes nothing
        click("staging-api", "terminals"),
        NO.into(),
        SAVED.into(),
        dump(&e, "2.json"),
        click("staging-api", "terminals"),
        YES.into(),
        SAVED.into(),
        dump(&e, "3.json"),
        // reads: asks, and Cancel changes nothing
        click("staging-api", "reads"),
        NO.into(),
        SAVED.into(),
        dump(&e, "4.json"),
        click("staging-api", "reads"),
        YES.into(),
        SAVED.into(),
        dump(&e, "5.json"),
        // off, one by one, without a question
        click("staging-api", "agents"),
        SAVED.into(),
        dump(&e, "6.json"),
        click("staging-api", "terminals"),
        SAVED.into(),
        dump(&e, "7.json"),
        click("staging-api", "reads"),
        SAVED.into(),
        dump(&e, "8.json"),
    ]
    .concat();
    go(&e, &s);
    let want = [[false, false, false], [true, false, false], [true, false, false], [true, true, false], [true, true, false], [true, true, true], [false, true, true], [false, false, true], [false, false, false]];
    for (n, w) in want.iter().enumerate() {
        assert_eq!(switches(&e, &format!("{n}.json")), w.map(|b| json!(b)), "after step {n}");
        assert_eq!(state(&e, &format!("{n}.json"))["modal"], Value::Null, "after step {n}");
    }
    assert_eq!(reads_of(&e), "ask");
    assert_eq!(state(&e, "8.json")["vault"]["folder"]["on"], json!([]));
    assert!(card_text(&e, "0.json").starts_with("Who may use this key in this folder?"), "{}", card_text(&e, "0.json"));
}

/// Turning Agents on asks every time, as the menu entry does, also where the row's own switch
/// would not ask again.
#[test]
fn agents_asks_again_in_a_folder_that_had_it_on() {
    let e = env();
    one_key(&e, false);
    let s = [opened(KEY), click("staging-api", "agents"), YES.into(), SAVED.into(), click("staging-api", "agents"), SAVED.into(), click("staging-api", "agents"), "wait-for 10000 /modal/buttons/0 == \"Turn On\"\n".into(), dump(&e, "q.json"), "key escape\n".into(), SAVED.into(), dump(&e, "a.json")].concat();
    go(&e, &s);
    assert_eq!(state(&e, "q.json")["vault"]["folder"]["on"], json!([]));
    assert_eq!(state(&e, "a.json")["vault"]["folder"]["on"], json!([]));
}

#[test]
fn the_reads_question_names_what_it_allows_and_leaves_the_rest() {
    let e = env();
    one_key(&e, false);
    let s = [opened(KEY), click("staging-api", "reads"), "wait-for 10000 /modal != null\n".into(), dump(&e, "q.json"), "key escape\n".into(), SAVED.into(), dump(&e, "a.json")].concat();
    go(&e, &s);
    let m = &state(&e, "q.json")["modal"];
    assert_eq!(m["message"], "Let agents read with staging-api without asking?");
    assert_eq!(m["detail"], ferrum::vault::card::ALLOW_DETAIL);
    assert_eq!(m["buttons"], json!(["Allow", "Cancel"]));
    assert_eq!(m["default"], "Cancel");
    assert_eq!(reads_of(&e), "ask");
    assert_eq!(switches(&e, "a.json"), [json!(false), json!(false), json!(false)]);
}

/// A key with `read_posts`: the question and the line name the POST paths too.
#[test]
fn reads_of_a_key_with_read_posts_name_the_post_paths() {
    use ferrum::vault::card::{ALLOW_DETAIL, ALLOW_POSTS_TOO, READS_POSTS_TOO};
    let e = env();
    let mut t = quick_template("staging-api", &format!("{ORIGIN}/v1"), Auth::Bearer { token: "token".into() }, false).unwrap();
    t.read_posts = vec!["/search".into()];
    seed(&e, &[t], &[("staging-api/default", &[("token", "made-up-000000000000")])]);
    let s = [opened(KEY), dump(&e, "0.json"), click("staging-api", "reads"), "wait-for 10000 /modal != null\n".into(), dump(&e, "q.json"), "advance 500\nkey tab\nkey enter\n".into(), SAVED.into(), dump(&e, "1.json")].concat();
    go(&e, &s);
    assert!(!card_text(&e, "0.json").contains(READS_POSTS_TOO), "{}", card_text(&e, "0.json"));
    assert_eq!(state(&e, "q.json")["modal"]["detail"], format!("{ALLOW_DETAIL} {ALLOW_POSTS_TOO}"));
    assert_eq!(switches(&e, "1.json")[2], json!(true));
    // (the dump's first row of a wrapped sentence holds all of it)
    assert!(card_text(&e, "1.json").contains(READS_POSTS_TOO), "{}", card_text(&e, "1.json"));
}

#[test]
fn an_untrusted_folder_changes_nothing() {
    let e = env_untrusted();
    one_key(&e, false);
    let s = [opened(KEY), click("staging-api", "agents"), click("staging-api", "terminals"), click("staging-api", "reads"), SAVED.into(), dump(&e, "a.json")].concat();
    go(&e, &s);
    let st = state(&e, "a.json");
    assert_eq!(st["modal"], Value::Null);
    assert_eq!(switches(&e, "a.json"), [json!(false), json!(false), json!(false)]);
    assert_eq!(st["vault"]["folder"]["on"], json!([]));
    assert_eq!(reads_of(&e), "ask");
    assert!(card_text(&e, "a.json").contains("This folder is in Restricted Mode."), "{}", card_text(&e, "a.json"));
    let said = st["notifications"].to_string();
    assert!(said.contains("Restricted Mode"), "{said}");
}

#[test]
fn several_environments_show_some_and_open_the_form_instead_of_widening() {
    let e = env();
    let mut t = catalogs_template(ORIGIN);
    t.environments[0].reads = Reads::Allow;
    seed(&e, &[t], &[("catalogs/a/stage", &[("public_key", "made-up-public"), ("secret_key", "made-up-secret-0000")])]);
    let before = {
        let s = [opened("t:catalogs"), dump(&e, "0.json"), click("catalogs", "terminals"), SAVED.into(), dump(&e, "1.json")].concat();
        go(&e, &s);
        connections_json(&e)
    };
    assert_eq!(switches(&e, "0.json"), [json!(false), json!(false), json!("some")]);
    assert!(card_text(&e, "0.json").contains("Only for a key with one environment."), "{}", card_text(&e, "0.json"));
    assert!(card_text(&e, "0.json").starts_with("Who may use these keys"));
    assert_eq!(state(&e, "1.json")["modal"], Value::Null, "a switch that cannot be used asks nothing");
    let s = [opened("t:catalogs"), click("catalogs", "reads"), "wait-for 10000 /vault/form != null\nsettle\n".into(), dump(&e, "f.json")].concat();
    go(&e, &s);
    assert_ne!(state(&e, "f.json")["vault"]["form"], Value::Null);
    assert_eq!(state(&e, "f.json")["modal"], Value::Null);
    assert_eq!(connections_json(&e), before, "opening the form changes nothing");
}

#[test]
fn a_grant_from_a_card_shows_as_on_and_a_click_keeps_it() {
    let e = env();
    one_key(&e, false);
    let ws = e.ws.to_string_lossy().into_owned();
    let dir = VaultDir::open(&e.cfg, &ferrum_vault::keystore::MemoryKeyStore::new()).unwrap();
    let mut folders = dir.load_folders().unwrap();
    folders.set_read_grant(&ws, "staging-api/default").unwrap();
    dir.save_folders(&folders).unwrap();
    edit_copy(&e, |copy, folder| {
        let f = copy.folders.entry(folder.to_string()).or_default();
        f.grants.push("staging-api/default".into());
        f.covered.insert("staging-api/default".into(), ["staging-api/default".to_string()].into());
    });
    let s = [opened(KEY), dump(&e, "0.json"), click("staging-api", "reads"), SAVED.into(), dump(&e, "1.json")].concat();
    go(&e, &s);
    for n in ["0.json", "1.json"] {
        assert_eq!(switches(&e, n)[2], json!(true), "{n}");
    }
    assert!(card_text(&e, "0.json").contains(ferrum::vault::card::READS_FROM_CARD), "{}", card_text(&e, "0.json"));
    assert_eq!(state(&e, "1.json")["modal"], Value::Null);
    assert_eq!(reads_of(&e), "ask", "the key's own setting is not widened");
    assert_eq!(dir.load_folders().unwrap(), folders);
}

#[test]
fn a_locked_vault_says_so_and_a_click_on_reads_only_unlocks() {
    let e = env();
    one_key(&e, false);
    let s = [SHOWN.to_string(), cmd("vault.test.select", json!({ "key": KEY })), "settle\nwait 200\n".into(), dump(&e, "0.json"), click("staging-api", "reads"), "wait-for 5000 /quickInput/mode == \"secret\"\n".into(), format!("text {PASS}\nkey enter\nwait-for 15000 /vault/file/state == \"open\"\n"), SAVED.into(), dump(&e, "1.json")].concat();
    if cfg!(windows) {
        return; // the seeded vault there opens without a question
    }
    go(&e, &s);
    assert_eq!(switches(&e, "0.json")[1..], [json!("locked"), json!("locked")]);
    assert_eq!(switches(&e, "1.json"), [json!(false), json!(false), json!(false)]);
    assert_eq!(state(&e, "1.json")["modal"], Value::Null);
    assert_eq!(reads_of(&e), "ask");
}

/// A vault whose key is in the key store is locked until something uses it, and `vault.unlock`
/// asks nothing there. A click on any switch of its card opens it and does nothing else, also
/// after Lock; selecting the key does not open it.
#[test]
fn a_click_on_the_card_of_a_key_store_vault_only_opens_it() {
    use ferrum::vault::card::CLICK_TO_UNLOCK;
    const LOCKED: &str = "settle\nwait-for 15000 /vault/file/state == \"locked\"\nsettle\nwait 200\n";
    const OPEN: &str = "wait-for 15000 /vault/file/state == \"open\"\nsettle\nwait 200\n";
    let e = env();
    let t = quick_template("staging-api", &format!("{ORIGIN}/v1"), Auth::Bearer { token: "token".into() }, true).unwrap();
    seed_key_store(&e, &test_keystore_dir(&e), &[t], &[("staging-api/default", &[("token", "made-up-000000000000")])]);
    let select = cmd("vault.test.select", json!({ "key": KEY }));
    let mut s = vec![SHOWN.to_string(), select, "settle\nwait 500\n".into(), dump(&e, "selected.json")];
    // every switch, from locked: it only opens
    for choice in ["agents", "terminals", "reads"] {
        s.extend([click("staging-api", choice), OPEN.into(), dump(&e, &format!("{choice}.json")), "cmd vault.lock\n".into(), LOCKED.into()]);
    }
    // a switch that is on is not turned off by the click that opens
    s.extend([click("staging-api", "reads"), OPEN.into(), click("staging-api", "agents"), YES.into(), SAVED.into(), "cmd vault.lock\n".into(), LOCKED.into(), dump(&e, "locked-on.json"), click("staging-api", "agents"), OPEN.into(), dump(&e, "open-on.json")]);
    let (code, out) = run_with_store(&e, &s.concat());
    assert_eq!(code, 0, "{out}");

    let first = state(&e, "selected.json");
    assert_eq!(first["vault"]["file"]["state"], "locked", "selecting a key opens nothing");
    assert_eq!(switches(&e, "selected.json")[1..], [json!("locked"), json!("locked")]);
    assert_eq!(card_text(&e, "selected.json").matches(CLICK_TO_UNLOCK).count(), 3, "{}", card_text(&e, "selected.json"));
    for n in ["agents.json", "terminals.json", "reads.json"] {
        assert_eq!(switches(&e, n), [json!(false), json!(false), json!(true)], "{n}");
        let st = state(&e, n);
        assert_eq!(st["modal"], Value::Null, "{n}");
        assert_eq!(st["quickInput"], Value::Null, "{n}");
    }
    assert_eq!(switches(&e, "locked-on.json")[0], json!(true));
    assert_eq!(switches(&e, "open-on.json"), [json!(true), json!(false), json!(true)]);
    assert_eq!(state(&e, "open-on.json")["modal"], Value::Null);
    assert_eq!(reads_of(&e), "allow");
}

/// The row's own lines are not repeated under the card, and no card without a selected key.
#[test]
fn only_the_selected_key_has_a_card() {
    let e = env();
    one_key(&e, true);
    let s = [format!("{SHOWN}{}", unlock()), "settle\nwait 200\n".into(), dump(&e, "0.json"), cmd("vault.test.toggle", json!({ "key": KEY })), cmd("vault.test.select", json!({ "key": KEY })), "settle\nwait 200\n".into(), dump(&e, "1.json")].concat();
    go(&e, &s);
    assert!(card_text(&e, "0.json").is_empty());
    let texts: Vec<String> = rows(&state(&e, "1.json")).iter().filter(|r| r["kind"] == "Detail").filter_map(|r| r["text"].as_str().map(str::to_string)).collect();
    assert!(texts.iter().any(|t| t.starts_with("Address: ")), "{texts:?}");
    assert!(!texts.iter().any(|t| t.starts_with("Reads:") || t.starts_with("Agents here:")), "{texts:?}");
}
