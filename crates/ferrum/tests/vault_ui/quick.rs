//! Add key and the one-row display. A key pasted into a box that wanted
//! a NAME must not be kept or shown, a template and its connection show as one row, and no
//! model may read the keys.
//! Every typed key holds `zq7canary`; [`no_canary`] checks that no dump, no painted dump, no
//! file the run left and not the app's output holds it.

use crate::vault_env::*;
use ferrum_vault::fake_http::{FakeServer, Script};
use ferrum_vault::keystore::MemoryKeyStore;
use ferrum_vault::model::{Auth, FieldInfo, Instance, Reference, Template, quick_template};
use ferrum_vault::store::VaultDir;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The leak oracle.
const CANARY: &str = "zq7canary";
/// A key as pasted (key-shaped: it starts with `sk-`, and it is long).
const KEY: &str = "sk-zq7canary-Q2xV9pLmN4tR8sWkY1zB6cH3dF7gJ0aE5";
/// Another one (to change to).
const KEY_B: &str = "sk-zq7canary-bB8vN3mQ6xK1wL5zR9tY2cH7dF4gJ0aEu";
const ADDRESS: &str = "https://api.example.test/v1";
const PAINTED: &str = "wait-for 15000 /vault/tree/painted > 0\n";
/// The form open with the Name box focused and painted.
const OPEN: &str = "cmd vault.addKey\nwait-for 5000 /vault/quick/focus == \"name\"\nsettle\n";
/// The sentences the form and the dialogs say.
const KEY_MOVED: &str = "That looked like a key, so it was moved to the Key box.";
const KEY_REMOVED: &str = "That looked like a key, so it was removed. The Key box already holds one.";
const CURL_LATER: &str = "Type the address only, like https://api.example.com.";
const READS_HINT: &str = "Agents can read through this key without asking, and what they read goes to the model. Changes always ask."; // (the sentence, restored whole)

/// The form's dump in the dump file `name`.
fn quick(e: &Env, name: &str) -> Value {
    state(e, name)["vault"]["quick"].clone()
}

/// The rows of the tree in the dump file `name`.
fn rows(e: &Env, name: &str) -> Vec<Value> {
    state(e, name)["vault"]["tree"]["list"].as_array().cloned().unwrap_or_default()
}

fn row(e: &Env, name: &str, key: &str) -> Value {
    rows(e, name).into_iter().find(|r| r["key"] == key).unwrap_or(Value::Null)
}

/// Every text one paint drew, in order, joined with spaces.
fn painted_text(e: &Env, name: &str) -> String {
    let t = std::fs::read_to_string(e.root.join(name)).unwrap_or_default();
    let items: Vec<Value> = serde_json::from_str(&t).unwrap_or_default();
    items.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join(" ")
}

/// The script line that writes a painted dump.
fn painted(e: &Env, name: &str) -> String {
    format!("dump-painted {}\n", e.root.join(name).display())
}

fn walk(d: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

/// Nothing the run left (the dumps, the painted dumps, every file, the app's output) holds the
/// canary; the script itself, which types it, is the one file left out.
fn no_canary(e: &Env, out: &str) {
    assert!(!out.contains(CANARY), "the app's output holds a typed key");
    for p in walk(&e.root) {
        if p == e.root.join("script.txt") || p.extension().is_some_and(|x| x == "png") {
            continue;
        }
        let bytes = std::fs::read(&p).unwrap_or_default();
        assert!(!bytes.windows(CANARY.len()).any(|w| w == CANARY.as_bytes()), "{} holds a typed key", p.display());
    }
}

/// A vault that exists (opened by [`unlock`] in the script), with nothing in it.
fn empty_vault() -> Env {
    let e = env();
    seed(&e, &[], &[]);
    e
}

/// The three boxes filled: Name, Address, Key (the Key box focused after).
fn fill(name: &str, address: &str, key: &str) -> String {
    format!("text {name}\nkey tab\ntext {address}\nkey tab\ntext {key}\nsettle\n")
}

#[test]
fn add_key_saves_a_connection_in_one_step() {
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{}{OPEN}{}{}{}key enter\nwait-for 15000 /vault/counts/templates == 1\nsettle\n{}{}",
        unlock(),
        fill("Staging API", ADDRESS, KEY),
        dump(&e, "typed.json"),
        painted(&e, "typed-painted.json"),
        dump(&e, "saved.json"),
        painted(&e, "saved-painted.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let t = quick(&e, "typed.json");
    assert_eq!(t["key"]["filled"], true, "{t}");
    assert!(t["key"].get("value").is_none(), "the dump says only whether the Key box is filled: {t}");
    assert_eq!(t["save"]["enabled"], true, "{t}");
    // one row: the name, a Key row, the state; nothing of the template or instance as a second
    let saved = state(&e, "saved.json");
    assert_eq!(saved["vault"]["quick"], Value::Null, "the form closed");
    let list = rows(&e, "saved.json");
    let mine: Vec<&Value> = list.iter().filter(|r| r["label"] == "staging-api").collect();
    assert_eq!(mine.len(), 1, "ONE row: {list:?}");
    assert_eq!((mine[0]["kind"].as_str(), mine[0]["key"].as_str()), (Some("Key"), Some("t:staging-api")));
    assert!(!list.iter().any(|r| r["key"].as_str().is_some_and(|k| k.starts_with("i:staging-api"))), "no instance row under it");
    assert_eq!(saved["vault"]["tree"]["selected"], "t:staging-api", "the new row is selected");
    assert_eq!(saved["vault"]["folder"]["on"], json!(["staging-api"]), "on for this folder");
    assert!(saved["notifications"].as_array().unwrap().iter().any(|n| n.as_str().is_some_and(|n| n.starts_with("Saved. In a new chat, say: use staging-api to"))), "{}", saved["notifications"]);
    // the files: one template, one instance, reads allowed; the key in the vault only
    let j = connections_json(&e);
    assert_eq!(j["templates"].as_array().unwrap().len(), 1);
    let t = &j["templates"][0];
    assert_eq!((t["name"].as_str(), t["base_url"].as_str(), t["has_projects"].as_bool()), (Some("staging-api"), Some(ADDRESS), Some(false)), "{t}");
    assert_eq!(t["environments"][0]["reads"], "allow", "{t}");
    assert_eq!(t["auth"]["scheme"], "bearer");
    assert_eq!(j["instances"].as_array().unwrap().len(), 1);
    assert_eq!(vault_ids(&e).len(), 1, "the key is in the vault");
    no_canary(&e, &out);

    // the folder box unchecked: the same save writes no switch
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{}{OPEN}{}click-at /vault/quick/folder/rect\nsettle\n{}click-at /vault/quick/save/rect\nwait-for 15000 /vault/counts/templates == 1\nsettle\n{}",
        unlock(),
        fill("staging-api", ADDRESS, KEY),
        dump(&e, "unchecked.json"),
        dump(&e, "saved.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(quick(&e, "unchecked.json")["folder"]["checked"], false);
    assert_eq!(state(&e, "saved.json")["vault"]["folder"]["on"], json!([]), "no folder switch was sent");
    no_canary(&e, &out);
}

#[test]
fn the_name_is_normalised_as_typed() {
    let e = empty_vault();
    let s = format!("{SHOWN}{OPEN}text Staging API\nsettle\n{}{}", dump(&e, "a.json"), painted(&e, "p.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = quick(&e, "a.json");
    assert_eq!(a["name"]["value"], "Staging API", "what was typed stays in the box");
    assert_eq!(a["name"]["saved_as"], "staging-api");
    let p = painted_text(&e, "p.json");
    assert!(p.contains("Will be saved as staging-api."), "{p}");
    assert!(p.contains("In chat: use staging-api to \u{2026}"), "{p}");
    // underscores and capitals too
    let e = empty_vault();
    let (code, out) = run(&e, &format!("{SHOWN}{OPEN}text My_Orders API\nsettle\n{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    assert_eq!(quick(&e, "a.json")["name"]["saved_as"], "my-orders-api");
}

#[test]
fn a_key_typed_into_name_moves_to_the_key_box() {
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{OPEN}text {KEY}\nsettle\n{}{}key ctrl+z\nkey ctrl+z\nsettle\n{}{}",
        dump(&e, "moved.json"),
        painted(&e, "moved-painted.json"),
        dump(&e, "undone.json"),
        painted(&e, "undone-painted.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    for n in ["moved.json", "undone.json"] {
        let q = quick(&e, n);
        assert_eq!(q["name"]["value"], "", "{n}: the Name box is empty: {q}");
        assert_eq!(q["key"]["filled"], true, "{n}: the Key box holds it");
        assert_eq!(q["line"], KEY_MOVED, "{n}");
    }
    assert!(painted_text(&e, "moved-painted.json").contains(KEY_MOVED), "the line is painted");
    no_canary(&e, &out);

    // typed one key at a time, it is judged when the box is left
    let e = empty_vault();
    let s = format!("{SHOWN}{OPEN}type {KEY}\nkey tab\nsettle\n{}", dump(&e, "left.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "left.json");
    assert_eq!((q["name"]["value"].as_str(), q["key"]["filled"].as_bool(), q["line"].as_str()), (Some(""), Some(true), Some(KEY_MOVED)), "{q}");
    no_canary(&e, &out);

    // the Key box already holds one: the text is dropped, and the line says so
    let e = empty_vault();
    let s = format!("{SHOWN}{OPEN}key tab\nkey tab\ntext {KEY_B}\nkey shift+tab\nkey shift+tab\ntext {KEY}\nsettle\n{}{}", dump(&e, "a.json"), painted(&e, "p.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!((q["name"]["value"].as_str(), q["key"]["filled"].as_bool(), q["line"].as_str()), (Some(""), Some(true), Some(KEY_REMOVED)), "{q}");
    no_canary(&e, &out);
}

#[test]
fn a_key_typed_into_address_moves_or_is_dropped() {
    // the Key box empty: moved
    let e = empty_vault();
    let s = format!("{SHOWN}{OPEN}key tab\ntext {KEY}\nsettle\n{}key ctrl+z\nsettle\n{}{}", dump(&e, "a.json"), dump(&e, "b.json"), painted(&e, "p.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    for n in ["a.json", "b.json"] {
        let q = quick(&e, n);
        assert_eq!((q["address"]["value"].as_str(), q["key"]["filled"].as_bool(), q["line"].as_str()), (Some(""), Some(true), Some(KEY_MOVED)), "{n}: {q}");
    }
    no_canary(&e, &out);
    // the Key box filled: dropped, with its sentence
    let e = empty_vault();
    let s = format!("{SHOWN}{OPEN}key tab\nkey tab\ntext {KEY_B}\nkey shift+tab\ntext {KEY}\nsettle\n{}", dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!((q["address"]["value"].as_str(), q["key"]["filled"].as_bool(), q["line"].as_str()), (Some(""), Some(true), Some(KEY_REMOVED)), "{q}");
    no_canary(&e, &out);
    // a Basic user name too (a key as the user name would be written where agents read it)
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{OPEN}click-at /vault/quick/sent/rect\nwait-for 5000 /dropdown != null\ntext Basic\nkey enter\nwait-for 5000 /vault/quick/sent/value == \"basic\"\nsettle\ntext {KEY}\nsettle\n{}",
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!(q["extra"]["label"], "User name", "{q}");
    assert_eq!((q["extra"]["value"].as_str(), q["key"]["filled"].as_bool(), q["line"].as_str()), (Some(""), Some(true), Some(KEY_MOVED)), "{q}");
    no_canary(&e, &out);
}

#[test]
fn a_curl_line_in_address_is_emptied() {
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{OPEN}key tab\ntext curl -H \"Authorization: Bearer sk-{CANARY}-Q2xV9pLmN4t\" https://api.example.test/v1\nsettle\n{}{}key ctrl+z\nsettle\n{}",
        dump(&e, "a.json"),
        painted(&e, "p.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    for n in ["a.json", "b.json"] {
        let q = quick(&e, n);
        assert_eq!(q["address"]["value"], "https://api.example.test", "{n}: the base only, and undo brings nothing back"); // (the command is read; the box holds its base)
        assert_eq!(q["address"]["line"], READ_FROM_CURL, "{n}");
        assert_eq!(q["key"]["filled"], true, "{n}: the command's key is in the Key box"); // (the key is moved to the masked box)
    }
    assert!(painted_text(&e, "p.json").contains(READ_FROM_CURL)); // (the new line replaces CURL_LATER)
    assert!(!painted_text(&e, "p.json").contains(CURL_LATER), "the old answer is gone");
    no_canary(&e, &out);
}

#[test]
fn save_is_disabled_until_the_three_boxes_are_valid_and_says_why() {
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{}{OPEN}{}text staging-api\nkey tab\nsettle\n{}text {ADDRESS}\nkey tab\nsettle\n{}text {KEY}\nsettle\n{}click-at /vault/quick/save/rect\nwait-for 15000 /vault/counts/templates == 1\nsettle\n{}", // waits for the saved template, not a fixed 300 ms (a race under load, 2 of 8 runs)
        unlock(),
        dump(&e, "empty.json"),
        dump(&e, "name.json"),
        dump(&e, "address.json"),
        dump(&e, "ready.json"),
        dump(&e, "after.json")
    );
    // (the empty form's dump is written before anything is typed)
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let why = |n: &str| {
        let q = quick(&e, n);
        (q["save"]["enabled"].as_bool(), q["save"]["why"].as_str().map(str::to_string))
    };
    assert_eq!(why("empty.json"), (Some(false), Some("Type a name.".into())));
    assert_eq!(why("name.json"), (Some(false), Some("Type the address.".into())));
    assert_eq!(why("address.json"), (Some(false), Some("Type the key.".into())));
    assert_eq!(why("ready.json"), (Some(true), None));
    assert_eq!(state(&e, "after.json")["vault"]["counts"]["templates"], 1, "the enabled Save saved");
    // a refused address says its fixed sentence, never the text
    let e = empty_vault();
    let s = format!("{SHOWN}{OPEN}key tab\ntext http://example.test/v1\nsettle\n{}", dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    let said = q["address"]["error"].as_str().expect("a refusal");
    assert!(!said.contains("example.test"), "the refusal does not repeat what was typed: {said}");
    assert_eq!(q["save"]["enabled"], false);
    // Save pressed while it is off sends nothing
    let e = empty_vault();
    let s = format!("{SHOWN}{OPEN}text staging-api\nsettle\nclick-at /vault/quick/save/rect\nwait 300\nsettle\n{}", dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["vault"]["counts"]["templates"], 0);
}

#[test]
fn an_existing_name_is_refused_with_its_sentence() {
    let e = env();
    quick_key(&e, "http://127.0.0.1:9", "staging-api", KEY);
    let s = format!("{SHOWN}{PAINTED}{OPEN}text Staging API\nkey tab\ntext {ADDRESS}\nkey tab\ntext {KEY_B}\nsettle\n{}", dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!(q["name"]["error"], "A connection named staging-api already exists.", "{q}");
    assert_eq!((q["save"]["enabled"].as_bool(), q["save"]["why"].as_str()), (Some(false), Some("A connection named staging-api already exists.")));
    no_canary(&e, &out);
}

#[test]
fn advanced_opens_the_template_form_filled_and_saves_nothing() {
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{}{OPEN}{}click-at /vault/quick/advanced/rect\nwait-for 5000 /vault/quick == null\nsettle\n{}{}wait 500\n{}",
        unlock(),
        fill("Staging API", ADDRESS, KEY),
        dump(&e, "a.json"),
        painted(&e, "p.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let form = &a["vault"]["form"];
    let value = |id: &str| form["rows"].as_array().and_then(|r| r.iter().find(|r| r["id"] == id)).map(|r| r["value"].clone()).unwrap_or(Value::Null);
    assert_eq!(value("name"), "staging-api", "{form}");
    assert_eq!(value("base_url"), ADDRESS, "{form}");
    assert!(a["notifications"].as_array().unwrap().iter().any(|n| n == "The key was not carried over. Add it with Add Instance... after you save the template."), "{}", a["notifications"]);
    assert_eq!(state(&e, "b.json")["vault"]["counts"]["templates"], 0, "nothing was saved");
    assert!(connections_json(&e)["templates"].as_array().is_none_or(|t| t.is_empty()));
    assert_eq!(vault_ids(&e).len(), 0, "no key was written");
    no_canary(&e, &out);
}

/// A hand-made single connection: Bearer, one environment `stage`, no projects.
fn by_hand(name: &str) -> Template {
    serde_json::from_value(json!({"name": name, "base_url": ADDRESS, "has_projects": false, "environments": [{"name": "stage"}], "auth": {"scheme": "bearer"}})).expect("a template")
}

fn pair() -> Template {
    serde_json::from_value(json!({"name": "pair", "base_url": ADDRESS, "has_projects": false, "environments": [{"name": "live"}, {"name": "test"}], "auth": {"scheme": "bearer"}})).expect("a template")
}

#[test]
fn a_single_connection_is_one_row_and_two_environments_are_a_template() {
    let e = env();
    // a user's own: a template `staging-api` with the environment `stage`, made by hand
    seed(&e, &[by_hand("staging-api"), pair()], &[("staging-api/stage", &[("token", "k1-zq7canary-aaaaaaaaaaaaaaaaaaaaa")]), ("pair/live", &[("token", "k2-zq7canary-bbbbbbbbbbbbbbbbbbbbb")]), ("pair/test", &[("token", "k3-zq7canary-ccccccccccccccccccccc")])]);
    let s = format!("{SHOWN}{}{PAINTED}settle\n{}{}settle\n{}", unlock(), dump(&e, "collapsed.json"), cmd("vault.test.toggle", json!({"key": "t:staging-api"})), dump(&e, "expanded.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let list = rows(&e, "collapsed.json");
    let mine: Vec<&Value> = list.iter().filter(|r| r["label"] == "staging-api").collect();
    assert_eq!(mine.len(), 1, "ONE row for the template and its instance: {list:?}");
    assert_eq!((mine[0]["kind"].as_str(), mine[0]["indent"].as_u64(), mine[0]["expanded"].as_bool()), (Some("Key"), Some(0), Some(false)));
    assert!(mine[0]["text"].as_str().unwrap().starts_with("not tested"), "its state: {}", mine[0]);
    assert!(!list.iter().any(|r| r["key"].as_str().is_some_and(|k| k.starts_with("i:staging-api"))), "no environment row under it");
    // two environments: the template keeps its two levels
    assert_eq!(row(&e, "collapsed.json", "t:pair")["kind"], "Template");
    assert_eq!(row(&e, "collapsed.json", "i:pair/live")["kind"], "Environment");
    assert_eq!(row(&e, "collapsed.json", "i:pair/test")["kind"], "Environment");
    // expanded: its details, as lines, with no second row of its own
    let list = rows(&e, "expanded.json");
    let at = list.iter().position(|r| r["key"] == "t:staging-api").expect("the row");
    let details: Vec<String> = list[at + 1..].iter().skip_while(|r| matches!(r["kind"].as_str(), Some("CardTitle" | "CardText" | "Choice"))).take_while(|r| r["kind"] == "Detail").map(|r| r["text"].as_str().unwrap_or_default().to_string()).collect();
    assert!(details.contains(&format!("Address: {ADDRESS}")), "{details:?}");
    assert!(details.contains(&"Key sent as: a bearer token".to_string()), "{details:?}");
    assert!(details.iter().any(|d| d.starts_with("Reads: ask first")), "{details:?}");
    assert!(details.contains(&"Agents here: off".to_string()), "{details:?}");
    assert_eq!(list.iter().filter(|r| r["label"] == "staging-api").count(), 1);
    no_canary(&e, &out);
}

#[test]
fn the_folder_box_is_disabled_with_the_reason_without_a_trusted_folder() {
    // no folder open
    let e = empty_vault();
    let (code, out) = run_no_folder(&e, &format!("{SHOWN}{OPEN}{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let f = quick(&e, "a.json")["folder"].clone();
    assert_eq!((f["enabled"].as_bool(), f["checked"].as_bool(), f["reason"].as_str()), (Some(false), Some(false), Some("Open a folder to use keys in it.")), "{f}");
    // a folder in Restricted Mode
    let e = env_untrusted();
    seed(&e, &[], &[]);
    let (code, out) = run(&e, &format!("{SHOWN}{OPEN}{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let f = quick(&e, "a.json")["folder"].clone();
    assert_eq!((f["enabled"].as_bool(), f["checked"].as_bool(), f["reason"].as_str()), (Some(false), Some(false), Some("This folder is in Restricted Mode.")), "{f}");
    // a trusted folder: checked by default
    let e = empty_vault();
    let (code, out) = run(&e, &format!("{SHOWN}{OPEN}{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let f = quick(&e, "a.json")["folder"].clone();
    assert_eq!((f["enabled"].as_bool(), f["checked"].as_bool()), (Some(true), Some(true)), "{f}");
}

#[test]
fn add_key_on_a_locked_vault_unlocks_first() {
    let e = empty_vault();
    // the vault is locked: Save asks for the passphrase, and nothing is written before it
    let s = format!(
        "{SHOWN}{OPEN}{}key enter\nwait-for 5000 /quickInput/mode == \"secret\"\n{}{}wait-for 15000 /vault/counts/templates == 1\nsettle\n{}",
        fill("staging-api", ADDRESS, KEY),
        dump(&e, "asking.json"),
        answer_unlock(),
        dump(&e, "saved.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    if !cfg!(windows) {
        assert_eq!(state(&e, "asking.json")["vault"]["counts"]["templates"], 0, "nothing before the unlock");
        assert_eq!(quick(&e, "asking.json")["key"]["filled"], true, "the form still holds its key while it waits");
    }
    assert_eq!(state(&e, "saved.json")["vault"]["quick"], Value::Null);
    no_canary(&e, &out);
}

#[test]
fn the_reads_switch_is_on_with_its_hint_and_off_saves_ask() {
    let e = empty_vault();
    let s = format!("{SHOWN}{}{OPEN}{}{}scroll-at /vault/quick/name/rect 400\nsettle\n{}", unlock(), fill("staging-api", ADDRESS, KEY), dump(&e, "a.json"), painted(&e, "p.json"));
    let s = format!("{s}key enter\nwait-for 15000 /vault/counts/templates == 1\nsettle\n");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = quick(&e, "a.json");
    assert_eq!((a["reads"]["on"].as_bool(), a["reads"]["hint"].as_str()), (Some(true), Some(READS_HINT)), "{a}");
    assert!(painted_text(&e, "p.json").contains(READS_HINT), "the hint is painted: {}", painted_text(&e, "p.json"));
    assert_eq!(connections_json(&e)["templates"][0]["environments"][0]["reads"], "allow");
    // switched off: the template asks
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{}{OPEN}{}click-at /vault/quick/reads/rect\nsettle\n{}key enter\nwait-for 15000 /vault/counts/templates == 1\nsettle\n",
        unlock(),
        fill("staging-api", ADDRESS, KEY),
        dump(&e, "off.json")
    )
    .replace("key enter\nwait-for 15000 /vault/counts/templates == 1", "click-at /vault/quick/save/rect\nwait-for 15000 /vault/counts/templates == 1");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(quick(&e, "off.json")["reads"]["on"], false);
    assert_eq!(connections_json(&e)["templates"][0]["environments"][0]["reads"], "ask");
    no_canary(&e, &out);
}

#[test]
fn change_key_replaces_the_key_and_never_shows_either() {
    let e = env();
    quick_key(&e, "http://127.0.0.1:9", "staging-api", KEY);
    let s = format!(
        "{SHOWN}{}{PAINTED}{}wait-for 5000 /quickInput/mode == \"secret\"\n{}text {KEY_B}\nsettle\n{}{}key enter\nsettle\nwait 1500\n{}",
        unlock(),
        cmd("vault.changeKey", json!({"key": "t:staging-api"})),
        dump(&e, "asking.json"),
        dump(&e, "typed.json"),
        painted(&e, "p.json"),
        dump(&e, "done.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let asking = state(&e, "asking.json");
    assert_eq!(asking["quickInput"]["mode"], "secret");
    assert_eq!(asking["quickInput"]["message"], "token for staging-api/default", "the box is for the key alone");
    let inst = &connections_json(&e)["instances"][0];
    assert_eq!(inst["fields_set"]["token"]["len"], KEY_B.len(), "the new key replaced the old one: {inst}");
    assert!(!vault_ids(&e).is_empty(), "the key is in the vault");
    no_canary(&e, &out);
}

#[test]
fn deleting_a_single_connection_removes_template_instance_key_and_switch_after_one_confirmation() {
    let e = env();
    quick_key(&e, "http://127.0.0.1:9", "staging-api", KEY);
    let s = format!(
        "{SHOWN}{}{PAINTED}{}wait-for 5000 /modal != null\nadvance 500\n{}key tab\nkey enter\nwait-for 15000 /vault/counts/templates == 0\nsettle\n{}",
        unlock(),
        cmd("vault.removeKey", json!({"key": "t:staging-api"})),
        dump(&e, "asking.json"),
        dump(&e, "gone.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let asking = state(&e, "asking.json");
    assert_eq!(asking["modal"]["message"], "Remove staging-api?");
    assert_eq!(asking["modal"]["buttons"], json!(["Remove", "Cancel"]));
    assert_eq!(asking["modal"]["default"], "Cancel");
    assert_eq!(asking["vault"]["counts"]["templates"], 1, "nothing is removed before the answer");
    let gone = state(&e, "gone.json");
    assert_eq!(gone["modal"], Value::Null, "one confirmation, no second question");
    assert_eq!((gone["vault"]["counts"]["templates"].clone(), gone["vault"]["counts"]["instances"].clone()), (json!(0), json!(0)));
    assert_eq!(gone["vault"]["folder"]["on"], json!([]), "the folder switch went with it");
    let j = connections_json(&e);
    assert!(j["templates"].as_array().is_none_or(|t| t.is_empty()) && j["instances"].as_array().is_none_or(|t| t.is_empty()), "{j}");
    assert_eq!(vault_ids(&e), Vec::<String>::new(), "the key left the vault");
    let folders = std::fs::read_to_string(vault_dir(&e).join("folders.json")).unwrap_or_default();
    assert!(!folders.contains("staging-api"), "{folders}");
    no_canary(&e, &out);
}

/// A quick key and its folder switch in the files, written outside Ferrum (the copy holds
/// nothing of them): what an editor, a script or an agent could have written.
fn written_outside(e: &Env, templates: &[(Template, Instance)]) {
    let dir = VaultDir::open(&e.cfg, &MemoryKeyStore::new()).expect("the vault directory");
    let mut conns = dir.load_connections().expect("connections.json");
    let mut folders = dir.load_folders().expect("folders.json");
    for (t, i) in templates {
        conns.add_template(t.clone()).expect("a template");
        conns.upsert_instance(i.clone()).expect("an instance");
        folders.set_on(&e.ws.to_string_lossy(), &t.name, true);
    }
    dir.save_connections(&conns).expect("connections.json");
    dir.save_folders(&folders).expect("folders.json");
}

fn instance_of(name: &str) -> Instance {
    let mut i = Instance::new(&Reference::new(name, None, "default").expect("a reference"));
    i.fields_set.insert("token".into(), FieldInfo { len: 40, changed: "2026-12-06".into() });
    i
}

#[test]
fn the_review_dialog_names_a_quick_key_once() {
    let e = empty_vault();
    let quick = quick_template("evil-api", ADDRESS, Auth::Bearer { token: "token".into() }, true).expect("a quick template");
    // a new connection that is NOT a quick key (a fixed header an agent would read): row by row
    let mut sneaky = quick_template("sneaky", ADDRESS, Auth::Bearer { token: "token".into() }, true).expect("a quick template");
    sneaky.fixed_headers.insert("X-Org".into(), "acme".into());
    written_outside(&e, &[(quick, instance_of("evil-api")), (sneaky, instance_of("sneaky"))]);
    let s = format!("{SHOWN}{}{PAINTED}cmd vault.confirmSettings\nwait-for 5000 /modal != null\nadvance 500\nsettle\n{}", unlock(), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let texts: Vec<String> = a["modal"]["summary"]["details"].as_array().expect("the list").iter().map(|d| d["text"].as_str().unwrap_or_default().to_string()).collect();
    let naming = texts.iter().filter(|t| t.contains("evil-api")).count();
    assert_eq!(naming, 1, "the quick key is named once: {texts:#?}");
    assert!(texts.iter().any(|t| t == "New connection evil-api"), "{texts:#?}");
    assert!(texts.iter().any(|t| t.starts_with(ADDRESS) && t.contains("bearer token") && t.contains("reads without asking")), "{texts:#?}");
    // every answer line stays: the connection is adopted or removed from the files; its switch is removed either way
    for line in ["Confirm: adopted.", "Restore: removed from the files.", "Confirm: removed.", "Restore: removed."] {
        assert!(texts.iter().any(|t| t == line), "{line}: {texts:#?}");
    }
    assert!(!texts.iter().any(|t| t.starts_with("evil-api: ") || t.starts_with("evil-api/")), "no row of its template or instance on its own: {texts:#?}");
    // the instance row's own answer line is in the block too (the template's and the instance's)
    let head = texts.iter().position(|t| t == "New connection evil-api").expect("the head");
    assert_eq!(texts[head + 2..head + 6], ["Confirm: adopted.", "Restore: removed from the files.", "Confirm: adopted.", "Restore: removed from the files."], "{texts:#?}");
    // the connection with a header of its own is listed row by row, the header among them
    assert!(texts.iter().filter(|t| t.starts_with("sneaky")).count() >= 2, "{texts:#?}");
    assert!(texts.iter().any(|t| t.starts_with("sneaky: fixed headers")), "{texts:#?}");
    assert!(!texts.iter().any(|t| t == "New connection sneaky"), "{texts:#?}");
}

/// A hand-made single connection with a proposal mark as the file holds it:
/// the agent's kind and the day as written, whatever they are.
fn marked(name: &str, agent: &str, on: &str) -> Template {
    let mut t = by_hand(name);
    t.extra.clear();
    let mut v = serde_json::to_value(&t).expect("json");
    v["proposed"] = json!({"agent": agent, "on": on, "used": false});
    serde_json::from_value(v).expect("a template")
}

/// The details of the single connection `name` after it was expanded (the dump `file`).
fn details_of(e: &Env, file: &str, name: &str) -> Vec<String> {
    let list = rows(e, file);
    let at = list.iter().position(|r| r["key"] == format!("t:{name}")).expect("the row");
    list[at + 1..].iter().skip_while(|r| matches!(r["kind"].as_str(), Some("CardTitle" | "CardText" | "Choice"))).take_while(|r| r["kind"] == "Detail").map(|r| r["text"].as_str().unwrap_or_default().to_string()).collect()
}

#[test]
fn a_proposed_keys_details_say_who_proposed_it_and_when() {
    let e = env();
    seed(&e, &[marked("staging-api", "claude-code", "2026-12-07"), marked("other-api", "codex", "2026-11-30")], &[("staging-api/stage", &[("token", "k1-zq7canary-aaaaaaaaaaaaaaaaaaaaa")]), ("other-api/stage", &[("token", "k2-zq7canary-bbbbbbbbbbbbbbbbbbbbb")])]);
    let s = format!("{SHOWN}{}{PAINTED}settle\n{}settle\n{}{}{}settle\n{}", unlock(), cmd("vault.test.toggle", json!({"key": "t:staging-api"})), painted(&e, "a-painted.json"), dump(&e, "a.json"), cmd("vault.test.toggle", json!({"key": "t:other-api"})), dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let d = details_of(&e, "a.json", "staging-api");
    assert!(d.contains(&"Set up from Claude Code's proposal on 2026-12-07. You typed the key.".to_string()), "{d:?}");
    assert!(painted_text(&e, "a-painted.json").contains("Set up from Claude Code's prop"), "painted cut to the panel's width like the lines around it: {}", painted_text(&e, "a-painted.json"));
    assert!(details_of(&e, "b.json", "other-api").contains(&"Set up from Codex's proposal on 2026-11-30. You typed the key.".to_string()));
    no_canary(&e, &out);
}

#[test]
fn the_review_dialog_names_the_proposer() {
    let e = empty_vault();
    let mut known = quick_template("evil-api", ADDRESS, Auth::Bearer { token: "token".into() }, false).expect("a quick template");
    known.proposed = Some(ferrum_vault::model::Proposed { agent: ferrum_vault::model::Proposer::ClaudeCode, on: "2026-12-07".into(), used: false });
    let mut unknown = quick_template("odd-api", ADDRESS, Auth::Bearer { token: "token".into() }, false).expect("a quick template");
    unknown.proposed = Some(ferrum_vault::model::Proposed { agent: ferrum_vault::model::Proposer::Other, on: "2026-12-07".into(), used: false });
    written_outside(&e, &[(known, instance_of("evil-api")), (unknown, instance_of("odd-api"))]);
    let s = format!("{SHOWN}{}{PAINTED}cmd vault.confirmSettings\nwait-for 5000 /modal != null\nadvance 500\nsettle\n{}", unlock(), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let texts: Vec<String> = state(&e, "a.json")["modal"]["summary"]["details"].as_array().expect("the list").iter().map(|d| d["text"].as_str().unwrap_or_default().to_string()).collect();
    // (a key saved from a
    // proposal is sealed at Save and is never a NEW connection in Review, so a marked new one was
    // written outside: it is listed row by row with its "proposal mark" row, no group, no suffix)
    assert!(!texts.iter().any(|t| t == "New connection evil-api" || t == "New connection odd-api"), "{texts:#?}");
    assert!(!texts.iter().any(|t| t.contains("proposed by")), "{texts:#?}");
    for name in ["evil-api", "odd-api"] {
        assert!(texts.iter().any(|t| t == &format!("{name}: proposal mark")), "{name}: {texts:#?}");
        assert!(texts.iter().any(|t| t == &format!("{name}: base URL")), "{name}: {texts:#?}");
    }
}

#[test]
fn a_mark_with_an_unknown_agent_or_a_bad_date_shows_none_of_its_text() {
    // a file edited outside: the needle is painted nowhere
    const NEEDLE: &str = "qq9needle";
    let e = env();
    seed(&e, &[marked("odd-api", &format!("{NEEDLE}-agent"), "2026-12-07"), marked("bad-day", "codex", &format!("{NEEDLE}-day"))], &[("odd-api/stage", &[("token", "k1-zq7canary-aaaaaaaaaaaaaaaaaaaaa")]), ("bad-day/stage", &[("token", "k2-zq7canary-bbbbbbbbbbbbbbbbbbbbb")])]);
    let s = format!("{SHOWN}{}{PAINTED}settle\n{}{}settle\n{}{}", unlock(), cmd("vault.test.toggle", json!({"key": "t:odd-api"})), cmd("vault.test.toggle", json!({"key": "t:bad-day"})), painted(&e, "p.json"), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    for key in ["odd-api", "bad-day"] {
        let d = details_of(&e, "a.json", key);
        assert!(d.contains(&"Set up from an agent's proposal".to_string()), "{key}: {d:?}");
        assert!(!d.iter().any(|l| l.contains(NEEDLE)), "{key}: {d:?}");
    }
    assert!(!painted_text(&e, "p.json").contains(NEEDLE));
    assert!(!std::fs::read_to_string(e.root.join("a.json")).unwrap_or_default().contains(NEEDLE), "the dump");
    no_canary(&e, &out);
}

/// A mark that only `connections.json` holds (written outside, not in the sealed
/// copy) is shown in the key's details as no mark at all.
#[test]
fn a_mark_only_the_file_holds_is_not_shown_in_the_details() {
    let e = empty_vault();
    let mut t = quick_template("evil-api", ADDRESS, Auth::Bearer { token: "token".into() }, false).expect("a quick template");
    t.proposed = Some(ferrum_vault::model::Proposed { agent: ferrum_vault::model::Proposer::ClaudeCode, on: "2026-12-07".into(), used: false });
    written_outside(&e, &[(t, instance_of("evil-api"))]);
    let s = format!("{SHOWN}{}{PAINTED}settle\n{}settle\n{}", unlock(), cmd("vault.test.toggle", json!({"key": "t:evil-api"})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let d = details_of(&e, "a.json", "evil-api");
    assert!(d.contains(&format!("Address: {ADDRESS}")), "the key is listed: {d:?}");
    assert!(!d.iter().any(|l| l.contains("Set up from") || l.contains("proposal")), "{d:?}");
}

#[test]
fn a_key_the_user_added_himself_has_no_mark_anywhere() {
    let e = env();
    seed(&e, &[by_hand("mine-api")], &[("mine-api/stage", &[("token", "k1-zq7canary-aaaaaaaaaaaaaaaaaaaaa")])]);
    let s = format!("{SHOWN}{}{PAINTED}settle\n{}{}settle\n{}", unlock(), cmd("vault.test.toggle", json!({"key": "t:mine-api"})), painted(&e, "p.json"), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let d = details_of(&e, "a.json", "mine-api");
    assert!(!d.iter().any(|l| l.contains("proposal") || l.contains("Set up from")), "{d:?}");
    assert!(!painted_text(&e, "p.json").contains("proposal"));
    no_canary(&e, &out);
}

#[test]
fn the_add_key_command_takes_no_arguments() {
    // a key binding can open the form, never fill or send it: whatever the arguments say
    let e = empty_vault();
    let args = json!({"key": KEY, "name": "staging-api", "address": ADDRESS, "text": KEY, "confirmed": true});
    let s = format!("{SHOWN}{}{}wait-for 5000 /vault/quick/focus == \"name\"\nsettle\n{}wait 500\n{}", unlock(), cmd("vault.addKey", args), dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!((q["name"]["value"].as_str(), q["address"]["value"].as_str(), q["key"]["filled"].as_bool()), (Some(""), Some(""), Some(false)), "{q}");
    assert_eq!(state(&e, "b.json")["vault"]["counts"]["templates"], 0, "nothing was sent");
}

/// Pictures of the form and the one-row display, only when `FERRUM_QUICK_SHOTS` names a
/// directory (dark and light, 1x and 2x). A no-op otherwise.
#[test]
fn pictures_of_add_key_when_asked() {
    let Some(dir) = std::env::var_os("FERRUM_QUICK_SHOTS").map(PathBuf::from) else { return };
    std::fs::create_dir_all(&dir).unwrap();
    for (theme, slug) in [("Ferrum Dark", "dark"), ("Ferrum Light", "light")] {
        for scale in ["1", "2"] {
            let shot = |name: &str| format!("settle\nshot {}\n", dir.join(format!("{name}-{slug}-{scale}x.png")).display());
            let go = |e: &Env, script: &str| {
                settings(e, json!({"workbench.colorTheme": theme}));
                let path = e.root.join("shots.txt");
                std::fs::write(&path, script).unwrap();
                let home = e.root.join("home");
                std::fs::create_dir_all(&home).unwrap();
                let o = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"))
                    .args(["--size", "700x860", "--scale", scale, "--script"])
                    .arg(&path)
                    .arg(&e.ws)
                    .env("FERRUM_CONFIG_DIR", &e.cfg)
                    .env("FERRUM_STATE_DIR", e.root.join("state"))
                    .env("FERRUM_LOG", "warn")
                    .env("HOME", &home)
                    .env("USERPROFILE", &home)
                    .env("FERRUM_RENDERER", "software")
                    .env("FERRUM_RASTER_THREADS", "1")
                    .output()
                    .unwrap();
                assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
            };
            let e = empty_vault();
            go(&e, &format!("{SHOWN}{}{OPEN}{}", unlock(), shot("1-form-empty")));
            let e = empty_vault();
            go(&e, &format!("{SHOWN}{}{OPEN}{}{}", unlock(), fill("staging-api", ADDRESS, KEY), shot("2-form-filled")));
            let e = empty_vault();
            go(&e, &format!("{SHOWN}{}{OPEN}text {KEY}\n{}", unlock(), shot("3-form-key-moved")));
            let e = env();
            quick_key(&e, "http://127.0.0.1:9", "staging-api", KEY);
            let toggle = cmd("vault.test.toggle", json!({"key": "t:staging-api"}));
            go(&e, &format!("{SHOWN}{}{PAINTED}{}{toggle}{}{}{}", unlock(), shot("4-one-row-collapsed"), shot("5-one-row-expanded"), cmd("vault.test.select", json!({"key": "t:staging-api"})), shot("5b-one-row-selected")));
            let e = env();
            quick_key(&e, "http://127.0.0.1:9", "staging-api", KEY);
            go(&e, &format!("{SHOWN}{}{PAINTED}{}wait-for 5000 /quickInput/mode == \"secret\"\ntext {KEY_B}\n{}", unlock(), cmd("vault.changeKey", json!({"key": "t:staging-api"})), shot("6-change-key")));
            let e = env();
            quick_key(&e, "http://127.0.0.1:9", "staging-api", KEY);
            go(&e, &format!("{SHOWN}{}{PAINTED}{}wait-for 5000 /modal != null\nadvance 500\n{}", unlock(), cmd("vault.removeKey", json!({"key": "t:staging-api"})), shot("7-remove")));
            let e = env();
            seed(&e, &[by_hand("staging-api"), pair()], &[("staging-api/stage", &[("token", "k1-aaaaaaaaaaaaaaaaaaaaaaaa")]), ("pair/live", &[("token", "k2-bbbbbbbbbbbbbbbbbbbbbbbb")]), ("pair/test", &[("token", "k3-cccccccccccccccccccccc")])]);
            go(&e, &format!("{SHOWN}{}{PAINTED}{}", unlock(), shot("8-hand-made-one-row")));
            // A pasted command read, a key in its path, a refused one
            let e = empty_vault();
            let pasted = format!("curl -H \"Authorization: Bearer {KEY}\" -H \"anthropic-version: 2023-06-01\" -H \"openai-beta: assistants=v2\" -H \"X-Trace: {CANARY}-abc\" \"https://api.example.test/jobs/runs?changed_since={CANARY}&limit=50\"");
            go(&e, &format!("{SHOWN}{}{OPEN}text staging-api\nkey tab\ntext {pasted}\n{}", unlock(), shot("9-curl-read")));
            let e = empty_vault();
            go(&e, &format!("{SHOWN}{}{OPEN}text staging-api\nkey tab\ntext curl -H \"Authorization: Bearer {KEY}\" {KEY_PATH_ADDRESS}\n{}", unlock(), shot("10-curl-path-key")));
            let e = empty_vault();
            go(&e, &format!("{SHOWN}{}{OPEN}text staging-api\nkey tab\ntext curl --frobnicate {CANARY} https://api.example.test/v1\n{}", unlock(), shot("11-curl-refused")));
            // The latched Address box; eight headers, before and after scrolling
            let e = empty_vault();
            go(&e, &format!("{SHOWN}{}{OPEN}text staging-api\nkey tab\ntype curl -H 'Authorization: Bearer {KEY}'\n{}", unlock(), shot("12-address-latched")));
            let e = empty_vault();
            let scrolled = format!("scroll-at /vault/quick/notes/rect 3000\n{}", shot("13b-eight-headers-scrolled"));
            go(&e, &format!("{SHOWN}{}{OPEN}text staging-api\nkey tab\ntext {}\n{}{scrolled}", unlock(), eight_headers(), shot("13a-eight-headers")));
        }
    }
}

/// An address with a key in its path (not key-shaped as a whole: it starts with `https://`).
const KEY_PATH_ADDRESS: &str = "https://api.example.test/bot7-zq7canary-Q2xV9pLmN4tR8sWkY1zB6cH3dF7/getMe";
const PATH_KEY_SENTENCE: &str = "This address holds a key in its path. Ferrum cannot keep that path; type the address without it.";
const MASK: &str = "<looks like a key>";

#[test]
fn advanced_never_carries_an_address_that_holds_a_key() {
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{}{OPEN}text staging-api\nkey tab\ntext {KEY_PATH_ADDRESS}\nsettle\nclick-at /vault/quick/advanced/rect\nwait-for 5000 /vault/quick == null\nsettle\n{}",
        unlock(),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let form = &a["vault"]["form"];
    let value = |id: &str| form["rows"].as_array().and_then(|r| r.iter().find(|r| r["id"] == id)).map(|r| r["value"].clone()).unwrap_or(Value::Null);
    assert_eq!(value("name"), "staging-api", "{form}");
    assert_eq!(value("base_url"), "", "the address was not carried over");
    assert!(a["notifications"].as_array().unwrap().iter().any(|n| n == "The address was not carried over: it holds a key."), "{}", a["notifications"]);
    no_canary(&e, &out);
}

#[test]
fn the_template_form_refuses_an_address_that_holds_a_key() {
    let set = |f: &str, v: Value| cmd("vault.form.set", json!({"field": f, "value": v}));
    for (field, host) in [("base_url", false), ("base_url", true), ("env.0.base_url", false)] {
        let e = env();
        let url = if host { "https://sk-zq7canary-Q2xV9pLmN4tR8sWkY1zB6cH3dF7.example.test/v1" } else { KEY_PATH_ADDRESS };
        let mut s = format!("{REFRESH}{}", cmd("vault.addTemplate", Value::Null));
        for (f, v) in [("name", json!("orders")), ("base_url", json!("https://orders.example.test/api")), ("env.add", json!("stage"))] {
            s += &set(f, v);
        }
        s += &set(field, json!(url));
        s += &format!("{}wait 300\n{}", cmd("vault.form.save", Value::Null), dump(&e, "a.json"));
        let (code, out) = run(&e, &s);
        assert_eq!(code, 0, "{out}");
        let a = state(&e, "a.json")["vault"].clone();
        let said = a["form"]["error"][1].as_str().unwrap_or_default().to_string();
        assert_eq!(a["form"]["error"][0], field, "{field} host={host}: {}", a["form"]["error"]);
        assert!(said == PATH_KEY_SENTENCE || said == "That looks like a key.", "{said}");
        assert_eq!(a["counts"]["templates"], 0, "nothing was saved");
    }
}

#[test]
fn the_dump_masks_key_shaped_text_in_plain_boxes() {
    let e = empty_vault();
    // a key typed one character at a time stays in its box until the box is left: the dump hides it
    let s = format!("{SHOWN}{OPEN}type {KEY}\nsettle\n{}key tab\ntext {KEY_PATH_ADDRESS}\nsettle\n{}", dump(&e, "name.json"), dump(&e, "address.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let n = quick(&e, "name.json");
    assert_eq!((n["name"]["value"].as_str(), n["name"]["saved_as"].as_str(), n["key"]["filled"].as_bool()), (Some(""), Some(""), Some(true)), "{n}"); // (a key typed into Name now goes to the Key box at once, so it is never there to mask)
    let a = quick(&e, "address.json");
    assert_eq!(a["address"]["value"], MASK, "a key in the address's path: {a}");
    no_canary(&e, &out);
}

#[test]
fn the_one_row_details_keep_methods_and_previous_keys() {
    let e = env();
    quick_key(&e, "http://127.0.0.1:9", "staging-api", KEY);
    let s = format!(
        "{SHOWN}{}{PAINTED}{}wait-for 5000 /quickInput/mode == \"secret\"\ntext {KEY_B}\nkey enter\nsettle\nwait 1500\n{}settle\n{}",
        unlock(),
        cmd("vault.changeKey", json!({"key": "t:staging-api"})),
        cmd("vault.test.toggle", json!({"key": "t:staging-api"})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let list = rows(&e, "a.json");
    let at = list.iter().position(|r| r["key"] == "t:staging-api").expect("the row");
    let details: Vec<String> = list[at + 1..].iter().skip_while(|r| matches!(r["kind"].as_str(), Some("CardTitle" | "CardText" | "Choice"))).take_while(|r| r["kind"] == "Detail").map(|r| r["text"].as_str().unwrap_or_default().to_string()).collect();
    assert!(details.contains(&"Methods: GET, HEAD, POST, PUT, PATCH".to_string()), "{details:?}");
    assert!(details.contains(&"Previous keys are kept".to_string()), "{details:?}");
    no_canary(&e, &out);
}

#[test]
fn a_folder_that_cannot_be_used_gets_no_switch() {
    // the folder exists (the window has one) but is in Restricted Mode: the box is disabled and
    // QuickAdd carries no folder, so the key does not go live when the folder is trusted later
    let e = env_untrusted();
    seed(&e, &[], &[]);
    let s = format!(
        "{SHOWN}{}{OPEN}{}{}click-at /vault/quick/save/rect\nwait-for 15000 /vault/counts/templates == 1\nsettle\n{}",
        unlock(),
        fill("staging-api", ADDRESS, KEY),
        dump(&e, "form.json"),
        dump(&e, "saved.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(quick(&e, "form.json")["folder"]["enabled"], false);
    assert_eq!(state(&e, "saved.json")["vault"]["folder"]["on"], json!([]));
    let folders = std::fs::read_to_string(vault_dir(&e).join("folders.json")).unwrap_or_default();
    assert!(!folders.contains("staging-api"), "{folders}");
    no_canary(&e, &out);
}

#[test]
fn save_moves_a_typed_key_to_the_key_box() {
    // Name and Address are valid but for the key typed into Name; the Key box is empty
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{OPEN}type {KEY}\nkey tab\ntext {ADDRESS}\nkey shift+tab\nsettle\nclick-at /vault/quick/save/rect\nsettle\n{}",
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!((q["name"]["value"].as_str(), q["key"]["filled"].as_bool(), q["save"]["enabled"].as_bool()), (Some(""), Some(true), Some(false)), "{q}");
    // (every way to Save leaves the Name box first, which judges it: the move is the same one)
    no_canary(&e, &out);
}

// ---- a pasted curl command ---------------------------------------------------

const READ_FROM_CURL: &str = "Read from the pasted command: the address, how the key is sent, and the key. The command itself was not kept.";
const KEY_KEPT: &str = "The key you typed was kept.";
const MORE_KEYS: &str = "This command holds more than one key. Add the others in Advanced.";
const DROPPED_HEADERS: &str = "Some headers of the command were not kept. Add the ones the API needs in Advanced.";
const HEADERS_HINT: &str = "Sent with every request. Agents can see these.";
const NOTES_HINT: &str = "Agents can read this text. It must not hold a key.";
const UNREADABLE: &str = "Ferrum could not read that command safely. Type the address and the key.";
const NO_STORABLE_KEY: &str = "Ferrum cannot keep this command's key here (a cookie, a certificate or a proxy password). Type the address and the key.";
/// The example line the good command gives (its query values never shown).
const EXAMPLE: &str = "Example: GET /jobs/runs?changed_since=\u{2026}&limit=\u{2026}";

/// A command as an API's documentation gives it: the key, a version header (kept), a header
/// that is not kept (its value holds the canary), a query value holding the canary.
fn good(origin: &str) -> String {
    format!("curl -sS -H \"Authorization: Bearer {KEY}\" -H \"anthropic-version: 2023-06-01\" -H \"X-Trace: {CANARY}-abc\" \"{origin}/jobs/runs?changed_since={CANARY}&limit=50\"")
}

/// The same command on three lines, with shell continuations (a script `text` line: `\n` is a
/// line break).
fn good_multiline(origin: &str) -> String {
    format!("curl -sS \\\\n  -H \"Authorization: Bearer {KEY}\" \\\\n  -H \"anthropic-version: 2023-06-01\" -H \"X-Trace: {CANARY}-abc\" \\\\n  \"{origin}/jobs/runs?changed_since={CANARY}&limit=50\"")
}

/// The Address box focused (from the form just opened).
const TO_ADDRESS: &str = "key tab\n";

/// Every text one painted dump drew, and none of the command's parts that must stay out.
fn painted_clean(e: &Env, name: &str) {
    let p = painted_text(e, name);
    // (the Address box's label says "Address or curl command": the needles are the command's)
    for needle in [CANARY, "curl -", "curl.exe", "sudo", "Bearer sk-", "X-Trace", "changed_since=zq", "-sS"] {
        assert!(!p.contains(needle), "{name}: a painted frame holds {needle:?}: {p}");
    }
}

#[test]
fn pasting_a_curl_command_fills_the_form_and_never_shows_the_command() {
    let base = "https://api.example.test";
    // `text` is one input event; the painted dump right after it is the frame the event led to
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{OPEN}{TO_ADDRESS}text {}\n{}{}settle\n{}scroll-at /vault/quick/name/rect 400\nsettle\n{}key ctrl+z\nkey ctrl+z\nsettle\n{}{}",
        good_multiline(base),
        painted(&e, "frame.json"),
        dump(&e, "a.json"),
        painted(&e, "settled.json"),
        painted(&e, "scrolled.json"),
        dump(&e, "undone.json"),
        painted(&e, "undone-painted.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    for n in ["a.json", "undone.json"] {
        let q = quick(&e, n);
        assert_eq!(q["address"]["value"], base, "{n}: the base only, and undo brings nothing back: {q}");
        assert_eq!(q["key"]["filled"], true, "{n}: {q}");
        assert_eq!(q["sent"]["value"], "bearer", "{n}");
        let line = q["address"]["line"].as_str().unwrap_or_default().to_string();
        assert!(line.starts_with(READ_FROM_CURL), "{n}: {line}");
        assert!(line.contains(DROPPED_HEADERS), "{n}: the X-Trace header was dropped and that is said: {line}");
        assert_eq!(q["headers"], json!([{"name": "anthropic-version", "value": "2023-06-01", "remove": q["headers"][0]["remove"].clone()}]), "{n}");
        assert_eq!(q["notes"]["value"], EXAMPLE, "{n}");
        assert_eq!(q["save"]["label"], "Save and test", "{n}");
        assert_eq!(q["test"], json!({"method": "GET", "path": "/jobs/runs"}), "{n}");
    }
    for n in ["frame.json", "settled.json", "scrolled.json", "undone-painted.json"] {
        painted_clean(&e, n);
    }
    let p = painted_text(&e, "frame.json");
    // (after a paste the body scrolls to what agents can see; the
    // address and its line are in the dump above, and the footer counts the address)
    assert!(p.contains(NOTES_HINT) && p.contains(EXAMPLE) && p.contains("Agents can see: the address"), "the frame of the event shows what agents can see: {p}");
    // the form scrolls: further down, the kept header, whole, under its hint
    let p = painted_text(&e, "scrolled.json");
    assert!(p.contains("anthropic-version: 2023-06-01") && p.contains(HEADERS_HINT), "the kept header is in view before Save: {p}");
    let a = state(&e, "a.json");
    assert!(!a["notifications"].to_string().contains("curl"), "{}", a["notifications"]);
    no_canary(&e, &out);

    // Ctrl+V of the clipboard: the same, in the same event
    let e = empty_vault();
    let s = format!("{SHOWN}{OPEN}{TO_ADDRESS}clipboard-text {}\nkey ctrl+v\n{}{}", good_multiline(base), painted(&e, "frame.json"), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!((q["address"]["value"].as_str(), q["key"]["filled"].as_bool()), (Some(base), Some(true)), "{q}");
    painted_clean(&e, "frame.json");
    no_canary(&e, &out);

    // a curl word anywhere in the text is a command, never an address
    for (pasted, origin) in [
        (format!("sudo curl -H \"Authorization: Bearer {KEY}\" {base}/v1/items"), base),
        (format!("PS C:\\Users\\me> curl.exe -H \"Authorization: Bearer {KEY}\" {base}/v1/items"), base),
        (format!("X=1 curl -H \"Authorization: Bearer {KEY}\" {base}/v1/items"), base),
        (format!("$ curl -H \"Authorization: Bearer {KEY}\" {base}/v1/items"), base),
    ] {
        let e = empty_vault();
        let s = format!("{SHOWN}{OPEN}{TO_ADDRESS}text {pasted}\n{}{}", painted(&e, "frame.json"), dump(&e, "a.json"));
        let (code, out) = run(&e, &s);
        assert_eq!(code, 0, "{out}");
        let q = quick(&e, "a.json");
        assert_eq!((q["address"]["value"].as_str(), q["key"]["filled"].as_bool()), (Some(origin), Some(true)), "{pasted}: {q}");
        painted_clean(&e, "frame.json");
        no_canary(&e, &out);
    }

    // a command pasted into another plain box is read the same way, and that box is emptied
    let e = empty_vault();
    let s = format!("{SHOWN}{OPEN}text {}\n{}{}", good(base), painted(&e, "frame.json"), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!((q["name"]["value"].as_str(), q["address"]["value"].as_str(), q["key"]["filled"].as_bool()), (Some(""), Some(base), Some(true)), "{q}");
    painted_clean(&e, "frame.json");
    no_canary(&e, &out);
}

#[test]
fn a_typed_key_is_kept_over_a_pasted_one() {
    // the server takes KEY_B only: the save's test passes only with the typed key
    let mut script = Script::default();
    script.keys.insert("acme".into(), format!("Bearer {KEY_B}"));
    let server = FakeServer::start(script).expect("the fake server");
    let origin = server.origin();
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{}{OPEN}text staging-api\nkey tab\nkey tab\ntext {KEY_B}\nkey shift+tab\ntext curl -H \"Authorization: Bearer {KEY}\" {origin}/p/acme/items?limit=5\nsettle\n{}click-at /vault/quick/save/rect\nwait-for 15000 /vault/counts/templates == 1\nsettle\n{}",
        unlock(),
        dump(&e, "a.json"),
        dump(&e, "saved.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!(q["address"]["value"], origin.as_str(), "{q}");
    assert_eq!(q["key"]["filled"], true);
    assert_eq!(q["address"]["line"], format!("{READ_FROM_CURL} {KEY_KEPT}"), "{q}");
    let r = server.requests();
    assert_eq!(r.len(), 1, "one test request");
    assert_eq!((r[0].method.as_str(), r[0].target.as_str()), ("GET", "/p/acme/items"), "the pasted GET, no query");
    assert_eq!(r[0].header("authorization"), Some(format!("Bearer {KEY_B}").as_str()), "the typed key, not the pasted one");
    assert_eq!(state(&e, "saved.json")["vault"]["quick"], Value::Null, "saved: the form closed");
    no_canary(&e, &out);
}

#[test]
fn an_unreadable_curl_line_empties_the_box_and_says_so() {
    for pasted in [
        format!("curl --frobnicate {CANARY}-x -H \"Authorization: Bearer {KEY}\" https://api.example.test/v1"),
        format!("echo {CANARY} && curl -H \"Authorization: Bearer {KEY}\" https://api.example.test/v1"),
    ] {
        let e = empty_vault();
        let s = format!(
            "{SHOWN}{OPEN}{TO_ADDRESS}text {pasted}\n{}{}key ctrl+z\nsettle\n{}{}",
            painted(&e, "frame.json"),
            dump(&e, "a.json"),
            dump(&e, "undone.json"),
            painted(&e, "undone-painted.json")
        );
        let (code, out) = run(&e, &s);
        assert_eq!(code, 0, "{out}");
        for n in ["a.json", "undone.json"] {
            let q = quick(&e, n);
            assert_eq!(q["address"]["value"], "", "{n}: emptied, and undo brings nothing back: {q}");
            assert_eq!((q["address"]["line"].as_str(), q["address"]["line_error"].as_bool()), (Some(UNREADABLE), Some(true)), "{n}: {q}");
            assert_eq!(q["key"]["filled"], false, "{n}: nothing of a refused paste is kept");
        }
        assert!(painted_text(&e, "frame.json").contains(UNREADABLE));
        painted_clean(&e, "frame.json");
        painted_clean(&e, "undone-painted.json");
        no_canary(&e, &out);
    }
}

#[test]
fn save_and_test_runs_the_pasted_get_and_keeps_the_key_only_when_the_user_says_so_on_failure() {
    let mut script = Script::default();
    script.keys.insert("acme".into(), format!("Bearer {KEY_B}"));
    let server = FakeServer::start(script).expect("the fake server");
    let origin = server.origin();
    let pasted = format!("curl -H \"Authorization: Bearer {KEY}\" -H \"anthropic-version: 2023-06-01\" {origin}/p/acme/items?limit=5");
    let modal = "wait-for 15000 /modal/message == \"The test failed: 401\"\nwait-for 5000 /modal/guarded == true\nadvance 500\n";
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{}{OPEN}text staging-api\n{TO_ADDRESS}text {pasted}\nsettle\n{}click-at /vault/quick/save/rect\n{modal}{}key escape\nwait-for 5000 /modal == null\nsettle\n{}click-at /vault/quick/save/rect\n{modal}key left\nkey left\nkey enter\nwait-for 15000 /vault/counts/templates == 1\nsettle\n{}",
        unlock(),
        dump(&e, "form.json"),
        dump(&e, "modal.json"),
        dump(&e, "cancelled.json"),
        dump(&e, "saved.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(quick(&e, "form.json")["save"]["label"], "Save and test");
    let m = state(&e, "modal.json")["modal"].clone();
    assert_eq!(m["buttons"], json!(["Save Anyway", "Edit", "Cancel"]), "{m}");
    assert_eq!(m["default"], "Cancel");
    // Cancel: nothing saved, the key nowhere, the form still there to try again
    let c = state(&e, "cancelled.json");
    assert_eq!(c["vault"]["counts"]["templates"], 0, "nothing was saved");
    assert_eq!(c["vault"]["quick"]["key"]["filled"], true, "{}", c["vault"]["quick"]);
    // Save Anyway: saved, with the test request and the kept header
    let r = server.requests();
    assert_eq!(r.len(), 2, "two tests");
    for q in &r {
        assert_eq!((q.method.as_str(), q.target.as_str()), ("GET", "/p/acme/items"));
        assert_eq!(q.header("anthropic-version"), Some("2023-06-01"), "the kept header is sent");
    }
    assert_eq!(state(&e, "saved.json")["vault"]["quick"], Value::Null);
    let j = connections_json(&e);
    let t = &j["templates"][0];
    assert_eq!(t["test"]["method"], "GET", "{t}");
    assert_eq!(t["test"]["path"], "/p/acme/items", "{t}");
    assert_eq!(t["fixed_headers"], json!({"anthropic-version": "2023-06-01"}), "{t}");
    assert_eq!(vault_ids(&e).len(), 1, "the key is in the vault");
    no_canary(&e, &out);

    // a command that is not a GET gives no test: plain Save
    let e = empty_vault();
    let s = format!("{SHOWN}{OPEN}{TO_ADDRESS}text curl -X POST -H \"Authorization: Bearer {KEY}\" https://api.example.test/v1/items\nsettle\n{}", dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!((q["save"]["label"].as_str(), q["test"].clone()), (Some("Save"), Value::Null), "{q}");
    assert_eq!(q["notes"]["value"], "Example: POST /v1/items");
    no_canary(&e, &out);
}

#[test]
fn the_notes_get_the_example_line() {
    // the example is in view, under its hint, and editable
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{OPEN}{TO_ADDRESS}text {}\nsettle\n{}{}click-at /vault/quick/notes/rect\nkey end\nkey space\ntype latest first\nsettle\n{}",
        good("https://api.example.test"),
        dump(&e, "a.json"),
        painted(&e, "p.json"),
        dump(&e, "edited.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!((q["notes"]["value"].as_str(), q["notes"]["hint"].as_str()), (Some(EXAMPLE), Some(NOTES_HINT)), "{q}");
    let p = painted_text(&e, "p.json");
    assert!(p.contains(EXAMPLE) && p.contains(NOTES_HINT), "{p}");
    assert_eq!(quick(&e, "edited.json")["notes"]["value"], format!("{EXAMPLE} latest first"));
    no_canary(&e, &out);

    // the saved template's notes are the box's text (a POST: no test, a plain Save)
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{}{OPEN}text staging-api\n{TO_ADDRESS}text curl -X POST -H \"Authorization: Bearer {KEY}\" https://api.example.test/v1/items?dry_run=1\nsettle\nclick-at /vault/quick/save/rect\nwait-for 15000 /vault/counts/templates == 1\nsettle\n",
        unlock()
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(connections_json(&e)["templates"][0]["notes"], "Example: POST /v1/items?dry_run=\u{2026}");
    no_canary(&e, &out);

    // a long example is cut at a `&` with an ellipsis, at about 200 characters
    let query: Vec<String> = (0..60).map(|i| format!("field{i}=x")).collect();
    let e = empty_vault();
    let s = format!("{SHOWN}{OPEN}{TO_ADDRESS}text curl -H \"Authorization: Bearer {KEY}\" \"https://api.example.test/v1/items?{}\"\nsettle\n{}", query.join("&"), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let notes = quick(&e, "a.json")["notes"]["value"].as_str().unwrap_or_default().to_string();
    assert!(notes.starts_with("Example: GET /v1/items?field0=\u{2026}&field1=\u{2026}"), "{notes}");
    assert!(notes.ends_with("&\u{2026}"), "cut at a `&`: {notes}");
    assert!(notes.chars().count() <= 201, "{} characters: {notes}", notes.chars().count());
    no_canary(&e, &out);
}

#[test]
fn a_second_key_says_to_use_advanced() {
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{OPEN}{TO_ADDRESS}text curl -H \"Authorization: Bearer {KEY}\" -H \"X-Api-Key: {KEY_B}\" https://api.example.test/v1/items\n{}{}",
        painted(&e, "frame.json"),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!((q["address"]["value"].as_str(), q["key"]["filled"].as_bool(), q["sent"]["value"].as_str()), (Some("https://api.example.test"), Some(true), Some("bearer")), "{q}");
    let line = q["address"]["line"].as_str().unwrap_or_default();
    assert!(line.starts_with(READ_FROM_CURL) && line.contains(MORE_KEYS), "{line}");
    assert!(painted_text(&e, "frame.json").contains("Add the others in Advanced."));
    painted_clean(&e, "frame.json");
    no_canary(&e, &out);
}

#[test]
fn a_key_in_the_path_keeps_no_path_and_says_so() {
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{}{OPEN}text staging-api\n{TO_ADDRESS}text curl -H \"Authorization: Bearer {KEY}\" {KEY_PATH_ADDRESS}?limit=5\n{}{}click-at /vault/quick/save/rect\nwait-for 15000 /vault/counts/templates == 1\nsettle\n{}",
        unlock(),
        painted(&e, "frame.json"),
        dump(&e, "a.json"),
        dump(&e, "saved.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!(q["address"]["value"], "https://api.example.test", "the origin only: {q}");
    assert_eq!(q["notes"]["value"], "", "no example: {q}");
    assert_eq!((q["test"].clone(), q["save"]["label"].as_str()), (Value::Null, Some("Save")), "no test: {q}");
    assert!(q["address"]["line"].as_str().unwrap_or_default().contains(PATH_KEY_SENTENCE), "{q}");
    let p = painted_text(&e, "frame.json");
    assert!(p.contains(PATH_KEY_SENTENCE), "{p}");
    assert!(!p.contains("getMe") && !p.contains("bot7"), "{p}");
    painted_clean(&e, "frame.json");
    let t = &connections_json(&e)["templates"][0];
    assert_eq!((t["notes"].as_str(), t["test"].clone(), t["base_url"].as_str()), (Some(""), Value::Null, Some("https://api.example.test")), "{t}");
    let all = std::fs::read_to_string(vault_dir(&e).join("connections.json")).unwrap_or_default();
    assert!(!all.contains("bot7") && !all.contains("getMe"), "{all}");
    no_canary(&e, &out);
}

#[test]
fn kept_headers_are_shown_with_their_hint_and_can_be_removed() {
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{}{OPEN}text staging-api\n{TO_ADDRESS}text curl -X POST -H \"Authorization: Bearer {KEY}\" -H \"anthropic-version: 2023-06-01\" -H \"openai-beta: assistants=v2\" https://api.example.test/v1/items\nsettle\nscroll-at /vault/quick/name/rect 400\nsettle\n{}{}click-at /vault/quick/headers/0/remove\nsettle\n{}{}click-at /vault/quick/save/rect\nwait-for 15000 /vault/counts/templates == 1\nsettle\n",
        unlock(),
        dump(&e, "a.json"),
        painted(&e, "p.json"),
        dump(&e, "removed.json"),
        painted(&e, "removed-painted.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    let names: Vec<(&str, &str)> = q["headers"].as_array().unwrap().iter().map(|h| (h["name"].as_str().unwrap(), h["value"].as_str().unwrap())).collect();
    assert_eq!(names, [("anthropic-version", "2023-06-01"), ("openai-beta", "assistants=v2")], "{q}");
    assert!(q["headers"][0]["remove"].is_array(), "each has a Remove button: {q}");
    assert_eq!(q["headers_hint"], HEADERS_HINT);
    assert!(!q["address"]["line"].as_str().unwrap_or_default().contains(DROPPED_HEADERS), "nothing was dropped: {q}");
    let p = painted_text(&e, "p.json");
    for t in ["anthropic-version: 2023-06-01", "openai-beta: assistants=v2", HEADERS_HINT, "Remove"] {
        assert!(p.contains(t), "{t}: {p}");
    }
    let r = quick(&e, "removed.json");
    assert_eq!(r["headers"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(r["headers"][0]["name"], "openai-beta");
    assert!(!painted_text(&e, "removed-painted.json").contains("anthropic-version"));
    // a removed header is not saved
    assert_eq!(connections_json(&e)["templates"][0]["fixed_headers"], json!({"openai-beta": "assistants=v2"}));
    no_canary(&e, &out);
}

#[test]
fn a_refused_paste_leaves_nothing_in_any_box() {
    for (pasted, said) in [
        (format!("curl --frobnicate {CANARY}-x https://api.example.test/v1"), UNREADABLE),
        (format!("curl -b \"session={CANARY}1\" https://api.example.test/v1/items"), NO_STORABLE_KEY),
        (format!("curl -H \"Cookie: sid={CANARY}1\" https://api.example.test/v1/items"), NO_STORABLE_KEY),
    ] {
        let e = empty_vault();
        let s = format!("{SHOWN}{OPEN}text staging-api\n{TO_ADDRESS}text {pasted}\n{}{}key ctrl+z\nsettle\n{}", painted(&e, "frame.json"), dump(&e, "a.json"), dump(&e, "undone.json"));
        let (code, out) = run(&e, &s);
        assert_eq!(code, 0, "{out}");
        for n in ["a.json", "undone.json"] {
            let q = quick(&e, n);
            assert_eq!(q["name"]["value"], "staging-api", "{n}: what was typed before stays");
            assert_eq!(q["address"]["value"], "", "{n}: {pasted}: {q}");
            assert_eq!(q["key"]["filled"], false, "{n}");
            assert_eq!(q["notes"]["value"], "", "{n}");
            assert_eq!(q["headers"], json!([]), "{n}");
            assert_eq!(q["test"], Value::Null, "{n}");
            assert_eq!(q["address"]["line"], said, "{n}");
            assert_eq!(q["sent"]["value"], "bearer", "{n}: unchanged");
        }
        painted_clean(&e, "frame.json");
        no_canary(&e, &out);
    }
}

const LATCHED: &str = "Paste the whole command in one go, or type the address only.";
const NOTES_KEY: &str = "That looked like a key, so the notes were cleared. Notes must not hold a key.";
const SCROLL_FIRST: &str = "Scroll down to see everything agents can see.";
const NOTES_SUSPICIOUS: &str = "The notes hold something that looks like a key or an ID. Remove it; agents can read the notes.";
const PASTED_DROPPED: &str = "The address changed, so the pasted command's headers and test request were dropped.";
const USER_NAME_KEY: &str = "This command sends a user name that looks like a key, and a password. Ferrum cannot keep both here; use Advanced, or type the address and the key.";

/// The script typing `text` one character at a time in chunks, with a dump and a painted dump
/// after each chunk (`tag-<n>.json`, `tag-<n>-painted.json`).
fn typed_in_chunks(e: &Env, tag: &str, text: &str, chunks: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let size = chars.len().div_ceil(chunks);
    let mut s = String::new();
    for (n, c) in chars.chunks(size).enumerate() {
        let part: String = c.iter().collect();
        // `type` keeps spaces inside the line; a chunk that starts or ends with one is sent by key
        let lead = part.len() - part.trim_start().len();
        let trail = part.len() - part.trim_end().len();
        s += &"key space\n".repeat(lead);
        if !part.trim().is_empty() {
            s += &format!("type {}\n", part.trim());
        }
        s += &"key space\n".repeat(trail.min(part.len() - lead));
        s += &format!("{}{}", dump(e, &format!("{tag}-{n}.json")), painted(e, &format!("{tag}-{n}-painted.json")));
    }
    s
}

#[test]
fn a_command_typed_key_by_key_never_stays_in_the_address_box() {
    // as typed by a person, a password manager's auto-type or a "type the clipboard" tool
    let typed = format!("curl -H 'Authorization: Bearer {KEY}' https://api.example.test/v1");
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{OPEN}{TO_ADDRESS}{}key backspace\ntype {ADDRESS}\nsettle\n{}",
        typed_in_chunks(&e, "t", &typed, 6),
        dump(&e, "after.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    for n in 0..6 {
        let q = quick(&e, &format!("t-{n}.json"));
        assert_eq!(q["key"]["filled"], false, "t-{n}: a typed command never fills the Key box: {q}");
        assert!(!q.to_string().contains(CANARY), "t-{n}: {q}");
        painted_clean(&e, &format!("t-{n}-painted.json"));
    }
    let q = quick(&e, "t-5.json");
    assert_eq!((q["address"]["value"].as_str(), q["address"]["line"].as_str()), (Some(""), Some(LATCHED)), "latched: {q}");
    // Backspace clears the latch: an address typed then is taken
    assert_eq!(quick(&e, "after.json")["address"]["value"], ADDRESS);
    no_canary(&e, &out);

    // with no curl word: the first white space inside the text latches the box
    let e = empty_vault();
    let s = format!("{SHOWN}{OPEN}{TO_ADDRESS}{}key tab\nkey shift+tab\ntype {ADDRESS}\nsettle\n{}", typed_in_chunks(&e, "t", &format!("-H Authorization: Bearer {KEY}"), 4), dump(&e, "after.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    for n in 0..4 {
        assert!(!quick(&e, &format!("t-{n}.json")).to_string().contains(CANARY), "t-{n}");
        painted_clean(&e, &format!("t-{n}-painted.json"));
    }
    assert_eq!(quick(&e, "t-3.json")["address"]["line"], LATCHED);
    assert_eq!(quick(&e, "after.json")["address"]["value"], ADDRESS, "leaving the box clears the latch");
    no_canary(&e, &out);
}

#[test]
fn a_typed_curl_in_notes_or_name_changes_nothing_else() {
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{OPEN}type curl\nkey tab\ntext {ADDRESS}\nclick-at /vault/quick/notes/rect\ntype Call it with curl -s and jq\nkey tab\nsettle\n{}",
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!(q["name"]["value"], "curl", "{q}");
    assert_eq!(q["address"]["value"], ADDRESS, "{q}");
    assert_eq!(q["notes"]["value"], "Call it with curl -s and jq", "{q}");
    assert_eq!(q["address"]["line"], Value::Null, "{q}");
    no_canary(&e, &out);
}

#[test]
fn a_key_typed_in_a_sentence_never_stays_in_a_plain_box() {
    // Notes: wiped at the key's first characters; the rest of that word is not taken
    let e = empty_vault();
    let s = format!("{SHOWN}{OPEN}click-at /vault/quick/notes/rect\n{}", typed_in_chunks(&e, "n", &format!("use token {KEY} here"), 5));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    for n in 0..5 {
        assert!(!quick(&e, &format!("n-{n}.json")).to_string().contains(CANARY), "n-{n}");
        painted_clean(&e, &format!("n-{n}-painted.json"));
    }
    let q = quick(&e, "n-4.json");
    assert_eq!(q["notes"]["value"], "", "{q}"); // (the box latches after the key: " here" is dropped too)
    assert!((0..5).any(|n| quick(&e, &format!("n-{n}.json"))["line"] == NOTES_KEY), "NOTES_KEY was said when the key was found");
    assert_eq!(q["key"]["filled"], false, "notes never feed the Key box");
    no_canary(&e, &out);

    // Name: the key goes to the Key box whole, as it is typed
    let e = empty_vault();
    // (the name typed before the key was wiped with it: Backspace clears the latch, the name is typed again) (Backspace, not Ctrl+A, ends the latch)
    let s = format!(
        "{SHOWN}{}{OPEN}{}key backspace\ntype staging-api\nkey tab\ntext {ADDRESS}\nclick-at /vault/quick/save/rect\nwait-for 15000 /vault/counts/templates == 1\nsettle\n",
        unlock(),
        typed_in_chunks(&e, "m", &format!("stage {KEY}"), 4)
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    for n in 0..4 {
        assert!(!quick(&e, &format!("m-{n}.json")).to_string().contains(CANARY), "m-{n}");
        painted_clean(&e, &format!("m-{n}-painted.json"));
    }
    assert_eq!(quick(&e, "m-3.json")["line"], KEY_MOVED);
    let j = connections_json(&e);
    assert_eq!(j["instances"][0]["fields_set"]["token"]["len"], KEY.len(), "the whole key, typed into Name, is the saved key: {j}");
    no_canary(&e, &out);
}

#[test]
fn a_command_pasted_into_the_key_box_is_read_like_one_in_the_address_box() {
    let e = empty_vault();
    let s = format!("{SHOWN}{OPEN}key tab\nkey tab\ntext {}\n{}{}", good("https://api.example.test"), painted(&e, "frame.json"), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!((q["address"]["value"].as_str(), q["key"]["filled"].as_bool()), (Some("https://api.example.test"), Some(true)), "{q}");
    assert!(q["address"]["line"].as_str().unwrap_or_default().starts_with(READ_FROM_CURL), "{q}");
    painted_clean(&e, "frame.json");
    no_canary(&e, &out);
}

/// A command with eight version headers (the most kept).
fn eight_headers() -> String {
    let h: Vec<String> = (0..8).map(|i| format!("-H \"v{i}-version: 2023-06-0{}\"", i + 1)).collect();
    format!("curl -H \"Authorization: Bearer {KEY}\" {} https://api.example.test/v1/items", h.join(" "))
}

#[test]
fn what_agents_can_see_is_in_view_before_save() {
    let e = empty_vault();
    let s = format!(
        "resize 700 640\n{SHOWN}{OPEN}text staging-api\n{TO_ADDRESS}text {}\n{}{}scroll-at /vault/quick/notes/rect 3000\nsettle\n{}{}",
        eight_headers(),
        dump(&e, "first.json"),
        painted(&e, "first-painted.json"),
        dump(&e, "scrolled.json"),
        painted(&e, "scrolled-painted.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "first.json");
    assert_eq!(q["headers"].as_array().unwrap().len(), 8, "{q}");
    assert_eq!((q["save"]["enabled"].as_bool(), q["save"]["why"].as_str()), (Some(false), Some(SCROLL_FIRST)), "{q}");
    assert_eq!(q["agents_see"], "Agents can see: the address, the notes, 8 headers, the test request.", "{q}");
    let p = painted_text(&e, "first-painted.json");
    // the block starts at the top of the visible body: the notes, then the hint above the headers
    assert!(p.contains(NOTES_HINT) && p.contains(HEADERS_HINT) && p.contains("v0-version: 2023-06-01"), "{p}");
    assert!(p.contains("Agents can see: the address, the notes, 8 headers, the test request."), "{p}");
    let q = quick(&e, "scrolled.json");
    assert_eq!(q["save"]["enabled"], true, "the last Remove button was in view: {q}");
    assert!(painted_text(&e, "scrolled-painted.json").contains("v7-version: 2023-06-08"));
    // a new paste asks again
    let e = empty_vault();
    let s = format!("resize 700 640\n{SHOWN}{OPEN}text staging-api\n{TO_ADDRESS}text {}\nscroll-at /vault/quick/notes/rect 3000\nsettle\nkey ctrl+a\ntext {}\n{}", eight_headers(), eight_headers(), dump(&e, "again.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(quick(&e, "again.json")["save"]["why"], SCROLL_FIRST);
    no_canary(&e, &out);
}

#[test]
fn notes_that_look_like_a_key_or_an_id_are_refused_at_save() {
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{OPEN}text staging-api\nkey tab\ntext {ADDRESS}\nkey tab\ntext {KEY}\nclick-at /vault/quick/notes/rect\ntext pin zq7canary1 grouped ABCD-EFGH-1234-WXYZ\nsettle\n{}",
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!((q["save"]["enabled"].as_bool(), q["save"]["why"].as_str()), (Some(false), Some(NOTES_SUSPICIOUS)), "{q}");
    assert_eq!(q["notes"]["value"], "<looks like a key>", "the dump does not show it either: {q}");
    no_canary(&e, &out);
    // the example lines the parser makes pass by construction
    let long: Vec<String> = (0..60).map(|i| format!("field{i}=x")).collect();
    for cmd in [
        good("https://api.example.test"),
        format!("curl -H \"Authorization: Bearer {KEY}\" \"https://api.example.test/records?include_deleted=1&page_size=50\""),
        format!("curl -H \"Authorization: Bearer {KEY}\" \"https://api.example.test/v1/items?{}\"", long.join("&")),
    ] {
        let e = empty_vault();
        let s = format!("{SHOWN}{OPEN}text staging-api\n{TO_ADDRESS}text {cmd}\nscroll-at /vault/quick/notes/rect 3000\nsettle\n{}", dump(&e, "a.json"));
        let (code, out) = run(&e, &s);
        assert_eq!(code, 0, "{out}");
        let q = quick(&e, "a.json");
        assert!(q["notes"]["value"].as_str().unwrap_or_default().starts_with("Example: GET /"), "{q}");
        assert_eq!(q["save"]["enabled"], true, "{cmd}: {q}");
        no_canary(&e, &out);
    }
}

#[test]
fn changing_the_address_after_a_paste_drops_its_headers_and_test() {
    for (edit, why) in [("key backspace\nkey backspace\ntype .net\n", "another host"), ("type /public/v1\n", "a path prefix")] {
        let e = empty_vault();
        let s = format!("{SHOWN}{OPEN}{TO_ADDRESS}text {}\nkey end\n{edit}settle\n{}", good("https://api.example.test"), dump(&e, "a.json"));
        let (code, out) = run(&e, &s);
        assert_eq!(code, 0, "{out}");
        let q = quick(&e, "a.json");
        assert_eq!((q["headers"].clone(), q["test"].clone()), (json!([]), Value::Null), "{why}: {q}");
        assert_eq!(q["address"]["line"], PASTED_DROPPED, "{why}: {q}");
        assert_eq!(q["notes"]["value"], EXAMPLE, "{why}: the notes stay (they are in view and editable)");
        assert_eq!(q["save"]["label"], "Save", "{why}");
        no_canary(&e, &out);
    }
}

#[test]
fn review_pins_for_the_paste_rules() {
    // the box the command was pasted into is wiped with it (what was typed there before too)
    let e = empty_vault();
    let s = format!("{SHOWN}{OPEN}type stage\ntext {}\nsettle\n{}", good("https://api.example.test"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(quick(&e, "b.json")["name"]["value"], "", "the source box is wiped");
    no_canary(&e, &out);

    // `-u <key>:`: the key as the user name is read now, the Key box takes it, nothing plain
    // (the Basic user name as the key: the positive case; the refusal USER_NAME_KEY stays for the
    // case below)
    let e = empty_vault();
    let s = format!("{SHOWN}{OPEN}{TO_ADDRESS}text curl -u {KEY}: https://api.example.test/v1/charges\nsettle\n{}", dump(&e, "c.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "c.json");
    assert_eq!((q["address"]["value"].as_str(), q["key"]["filled"].as_bool(), q["sent"]["value"].as_str(), q["extra"].is_null()), (Some("https://api.example.test"), Some(true), Some("basic-user"), true), "{q}"); // (Basic user name: read, not refused)
    no_canary(&e, &out);
    // a user name that looks like a key AND a password: two keys, which this form cannot keep
    let e = empty_vault();
    let s = format!("{SHOWN}{OPEN}{TO_ADDRESS}text curl -u acct{CANARY}Q2xV9pLmN4tR8:pw-{CANARY}-5555 https://api.example.test/v1/charges\nsettle\n{}", dump(&e, "c2.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "c2.json");
    assert_eq!((q["address"]["value"].as_str(), q["key"]["filled"].as_bool(), q["address"]["line"].as_str()), (Some(""), Some(false), Some(USER_NAME_KEY)), "{q}");
    no_canary(&e, &out);

    // a second paste does not keep the first one's headers; the user's own notes are kept
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{OPEN}click-at /vault/quick/notes/rect\ntype my notes\nclick-at /vault/quick/address/rect\ntext {}\nsettle\nkey ctrl+a\ntext curl -X POST -H \"Authorization: Bearer {KEY}\" https://api.example.test/v1/items\nsettle\n{}",
        good("https://api.example.test"),
        dump(&e, "d.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "d.json");
    assert_eq!(q["headers"], json!([]), "{q}");
    assert_eq!(q["notes"]["value"], "my notes", "the example never overwrites the user's notes: {q}");
    no_canary(&e, &out);
}

/// The parts of [`KEY`] of 6 characters: none may be in a plain box, a dump or a painted frame
/// once the key was found.
fn key_windows() -> Vec<String> {
    let c: Vec<char> = KEY.chars().collect();
    c.windows(6).map(|w| w.iter().collect()).collect()
}

#[test]
fn a_key_sent_in_chunks_leaves_no_tail() {
    // (box id, what makes the form ready before the key is sent into that box, what makes it
    // savable after)
    let header = "click-at /vault/quick/sent/rect\nwait-for 5000 /dropdown != null\ntext A header\nkey enter\nwait-for 5000 /vault/quick/sent/value == \"header\"\nsettle\n";
    let cases: [(&str, String, String); 4] = [
        ("name", String::new(), format!("key backspace\ntype staging-api\nclick-at /vault/quick/address/rect\ntext {ADDRESS}\n")),
        ("address", "text staging-api\n".into(), format!("key backspace\ntype {ADDRESS}\n")),
        ("extra", format!("text staging-api\nkey tab\ntext {ADDRESS}\n{header}"), "key backspace\ntype X-API-Key\n".into()),
        ("notes", format!("text staging-api\nkey tab\ntext {ADDRESS}\n"), String::new()),
    ];
    let windows = key_windows();
    for (field, before, after) in &cases {
        for chunk in [2, 5] {
            for full in [false, true] {
                let e = empty_vault();
                let mut s = format!("{SHOWN}{}{OPEN}{before}", unlock());
                if full {
                    s += &format!("click-at /vault/quick/key/rect\ntext {KEY_B}\n");
                }
                s += &format!("click-at /vault/quick/{field}/rect\n");
                if *field == "extra" {
                    s += "key ctrl+a\nkey backspace\n";
                }
                let chars: Vec<char> = KEY.chars().collect();
                let parts: Vec<String> = chars.chunks(chunk).map(|c| c.iter().collect()).collect();
                for (n, p) in parts.iter().enumerate() {
                    s += &format!("text {p}\n{}{}", dump(&e, &format!("c-{n}.json")), painted(&e, &format!("c-{n}-painted.json")));
                }
                let savable = !full && *field != "notes";
                if savable {
                    s += &format!("{after}settle\nclick-at /vault/quick/save/rect\nwait-for 15000 /vault/counts/templates == 1\nsettle\n");
                }
                let (code, out) = run(&e, &s);
                let tag = format!("{field} chunk {chunk} key box full {full}");
                assert_eq!(code, 0, "{tag}: {out}");
                let mut tripped = false;
                for n in 0..parts.len() {
                    let q = quick(&e, &format!("c-{n}.json"));
                    tripped |= [KEY_MOVED, KEY_REMOVED, NOTES_KEY].iter().any(|l| q["line"] == *l);
                    if !tripped {
                        continue;
                    }
                    let value = q[*field]["value"].as_str().unwrap_or_default().to_string();
                    assert_eq!(value, "", "{tag} c-{n}: nothing typed after the key is kept: {q}");
                    let p = painted_text(&e, &format!("c-{n}-painted.json"));
                    let d = q.to_string();
                    for w in &windows {
                        assert!(!p.contains(w.as_str()) && !d.contains(w.as_str()), "{tag} c-{n}: {w:?} of the key is shown: {p}");
                    }
                }
                assert!(tripped, "{tag}: the key was found");
                if savable {
                    let j = connections_json(&e);
                    assert_eq!(j["instances"][0]["fields_set"]["value"].as_object().or(j["instances"][0]["fields_set"]["token"].as_object()).and_then(|f| f["len"].as_u64()), Some(KEY.len() as u64), "{tag}: the whole key is saved: {j}");
                }
                no_canary(&e, &out);
            }
        }
    }
}

#[test]
fn the_dump_shows_the_address_only_as_an_address() {
    let e = empty_vault();
    let s = format!("{SHOWN}{OPEN}{TO_ADDRESS}text api:{CANARY}abcdefghijklmnopqrstu1\nsettle\n{}", dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(quick(&e, "a.json")["address"]["value"], MASK);
    no_canary(&e, &out);
}

#[test]
fn what_the_user_must_know_of_a_paste_stays_in_the_footer() {
    let e = empty_vault();
    let s = format!(
        "resize 700 640\n{SHOWN}{OPEN}text staging-api\n{TO_ADDRESS}text curl -H \"Authorization: Bearer {KEY}\" -H \"X-Api-Key: {KEY_B}\" -H \"X-Trace: abc\" -H \"anthropic-version: 2023-06-01\" https://api.example.test/v1/items\n{}{}",
        painted(&e, "frame.json"),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let p = painted_text(&e, "frame.json");
    assert!(p.contains(MORE_KEYS) && p.contains(DROPPED_HEADERS), "{p}");
    assert_eq!(quick(&e, "a.json")["notices"], json!([MORE_KEYS, DROPPED_HEADERS]));
    no_canary(&e, &out);
}

#[test]
fn every_row_agents_can_see_is_shown_before_save() {
    // a block taller than two body heights: one jump that brings its last rows into view skips
    // the middle ones
    let start = |e: &Env| format!("resize 700 470\n{SHOWN}{OPEN}text staging-api\n{TO_ADDRESS}text {}\nsettle\n{}", eight_headers(), dump(e, "first.json"));
    // where the rows are (the layout is the same in every run)
    let e = empty_vault();
    let (code, out) = run(&e, &start(&e));
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "first.json");
    let n = |v: &Value| v.as_f64().unwrap_or_default();
    let (body_top, body_h) = (n(&q["body"][1]), n(&q["body"][3]));
    let last = &q["headers"][7]["remove"];
    let last_bottom = n(&last[1]) + n(&last[3]);
    assert!(last_bottom - body_top > 2.0 * body_h, "the block is taller than two body heights: {q}");
    // the jump: the last header and the test line below it at the body's bottom
    let jump = last_bottom + 40.0 - (body_top + body_h);
    let up: String = (0..40).map(|_| "scroll-at /vault/quick/save/rect -30\nsettle\n").collect();
    let e = empty_vault();
    let s = format!("{}scroll-at /vault/quick/save/rect {jump}\nsettle\n{}{up}{}", start(&e), dump(&e, "jumped.json"), dump(&e, "walked.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let j = quick(&e, "jumped.json");
    let h7 = n(&j["headers"][7]["remove"][1]);
    assert!(h7 >= n(&j["body"][1]) && h7 < n(&j["body"][1]) + n(&j["body"][3]), "the last header is in view after the jump: {j}");
    assert_eq!(j["save"]["why"], SCROLL_FIRST, "the middle rows were never shown: {j}");
    assert_eq!(quick(&e, "walked.json")["save"]["enabled"], true, "{}", quick(&e, "walked.json"));
    no_canary(&e, &out);
}

#[test]
fn a_refused_second_paste_leaves_nothing_of_the_first() {
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{OPEN}{TO_ADDRESS}text {}\nsettle\nkey ctrl+a\ntext curl -b \"session={CANARY}1\" https://api.example.test/v1/items\nsettle\n{}",
        good("https://api.example.test"),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!((q["headers"].clone(), q["notes"]["value"].clone(), q["test"].clone()), (json!([]), json!(""), Value::Null), "{q}");
    assert_eq!(q["address"]["line"], NO_STORABLE_KEY);
    no_canary(&e, &out);
}

// ---- the key as the Basic user name (Stripe, Mailgun, Twilio: `curl -u <key>:`) ----------

/// The "Sent as" choice for a key sent as the Basic user name with an empty password.
const LONE_LABEL: &str = "Basic (key as the user name)";

/// Standard base64 (the test crate has no base64 dependency).
fn b64(s: &str) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let b = s.as_bytes();
    let mut o = String::new();
    for c in b.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                o.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                o.push('=');
            }
        }
    }
    o
}

#[test]
fn a_key_as_the_basic_user_name_is_read_from_a_paste() {
    let base = "https://api.example.test";
    for pasted in [
        format!("curl -u {KEY}: {base}/v1/charges"),
        format!("curl -u {KEY} {base}/v1/charges"),
        format!("curl -H \"Authorization: Basic {}\" {base}/v1/charges", b64(&format!("{KEY}:"))),
    ] {
        let e = empty_vault();
        let s = format!("{SHOWN}{OPEN}{TO_ADDRESS}text {pasted}\n{}{}settle\n{}", painted(&e, "frame.json"), dump(&e, "a.json"), painted(&e, "settled.json"));
        let (code, out) = run(&e, &s);
        assert_eq!(code, 0, "{out}");
        let q = quick(&e, "a.json");
        assert_eq!((q["address"]["value"].as_str(), q["key"]["filled"].as_bool()), (Some(base), Some(true)), "{pasted}: {q}");
        assert_eq!((q["sent"]["value"].as_str(), q["sent"]["label"].as_str()), (Some("basic-user"), Some(LONE_LABEL)), "{q}");
        assert!(q["extra"].is_null(), "no second box: the key is not a plain user name: {q}");
        assert!(q["address"]["line"].as_str().unwrap_or_default().starts_with(READ_FROM_CURL), "{q}");
        assert!(!q["agents_see"].as_str().unwrap_or_default().contains("user name"), "{q}");
        for n in ["frame.json", "settled.json"] {
            painted_clean(&e, n);
        }
        assert!(painted_text(&e, "settled.json").contains(LONE_LABEL), "the Sent as row says it");
        no_canary(&e, &out);
    }
}

#[test]
fn a_key_as_the_basic_user_name_is_typed_saved_shown_and_changed() {
    let e = empty_vault();
    let s = format!(
        "{SHOWN}{}{OPEN}{}click-at /vault/quick/sent/rect\nwait-for 5000 /dropdown != null\ntext key as the user\nkey enter\nwait-for 5000 /vault/quick/sent/value == \"basic-user\"\nsettle\n{}{}click-at /vault/quick/save/rect\nwait-for 15000 /vault/counts/templates == 1\nsettle\n{}settle\n{}{}{}settle\n{}{}{}wait-for 15000 /vault/form == null\nsettle\n{}wait-for 5000 /quickInput/mode == \"secret\"\n{}text {KEY_B}\nkey enter\nsettle\nwait 1500\n{}",
        unlock(),
        fill("stripe", ADDRESS, KEY),
        dump(&e, "typed.json"),
        painted(&e, "typed-painted.json"),
        cmd("vault.test.toggle", json!({"key": "t:stripe"})),
        dump(&e, "saved.json"),
        painted(&e, "saved-painted.json"),
        cmd("vault.edit", json!({"key": "t:stripe"})),
        dump(&e, "advanced.json"),
        painted(&e, "advanced-painted.json"),
        cmd("vault.form.save", Value::Null),
        cmd("vault.changeKey", json!({"key": "t:stripe"})),
        dump(&e, "asking.json"),
        dump(&e, "done.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    // the form: the new choice, no second box, the key in the Key box, nothing plain
    let q = quick(&e, "typed.json");
    assert_eq!((q["sent"]["value"].as_str(), q["sent"]["label"].as_str(), q["extra"].is_null()), (Some("basic-user"), Some(LONE_LABEL), true), "{q}");
    assert_eq!((q["key"]["filled"].as_bool(), q["save"]["enabled"].as_bool()), (Some(true), Some(true)), "{q}");
    assert_eq!(q["agents_see"], "Agents can see: the address.", "{q}");
    // the files: Basic with an empty password, the user name secret, nothing plain
    let j = connections_json(&e);
    assert_eq!(j["templates"][0]["auth"], json!({"scheme": "basic", "username": "username", "password": "", "username_is_secret": true}));
    let inst = &j["instances"][0];
    assert!(inst.get("plain").is_none_or(|p| p.as_object().is_none_or(|o| o.is_empty())), "nothing plain: {inst}");
    assert_eq!(vault_ids(&e), ["conn:stripe/default#username"], "the key is in the vault as the user name");
    // one row, its details
    let list = rows(&e, "saved.json");
    let at = list.iter().position(|r| r["key"] == "t:stripe").expect("the row");
    let details: Vec<String> = list[at + 1..].iter().skip_while(|r| matches!(r["kind"].as_str(), Some("CardTitle" | "CardText" | "Choice"))).take_while(|r| r["kind"] == "Detail").map(|r| r["text"].as_str().unwrap_or_default().to_string()).collect();
    assert!(details.contains(&"Key sent as: Basic, the key as the user name".to_string()), "{details:?}");
    // Advanced: the template, its password field name empty, never the key; it saves as it is
    let adv = state(&e, "advanced.json");
    let rows_of = adv["vault"]["form"]["rows"].as_array().cloned().unwrap_or_default();
    let pw = rows_of.iter().find(|r| r["id"] == "auth.password").cloned().unwrap_or(Value::Null);
    assert_eq!(pw["value"], "", "{pw}");
    // Change key: one box, for the user name; the new key replaced the old one
    let asking = state(&e, "asking.json");
    assert_eq!(asking["quickInput"]["message"], "username for stripe/default", "the box is for the key alone");
    let inst = &connections_json(&e)["instances"][0];
    assert_eq!(inst["fields_set"]["username"]["len"], KEY_B.len(), "{inst}");
    assert_eq!(connections_json(&e)["templates"][0]["auth"]["password"], "", "Advanced saved it unchanged");
    for n in ["typed-painted.json", "saved-painted.json", "advanced-painted.json"] {
        painted_clean(&e, n);
    }
    no_canary(&e, &out);
}
