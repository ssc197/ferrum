//! Instances: Add Instance through the Quick Input (the secret prompts), Save and
//! Test with Save Anyway / Edit / Cancel, Edit, Replace Keys, Restore and Forget Previous
//! Keys. Every typed value holds `zq7canary`; [`no_file_holds_a_value`] checks that no dump,
//! no file the run left and not the app's output holds it.

use crate::connections_env::*;
use ferrum_connections::fake_http::{FakeServer, Script};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const KEY: &str = "i:catalogs/catalog/stage";
const PAINTED: &str = "wait-for 15000 /connections/tree/painted > 0\n";
/// The pairs the fake server wants (the values hold the leak marker).
const CSV: &str = "project,env,public_key,secret_key\nCatalog,stage,pk-zq7canary-stage-0001,sk-zq7canary-stage-0001\nCatalog,tst,pk-zq7canary-tst-0001,sk-zq7canary-tst-0001\n";
const PK: &str = "pk-zq7canary-stage-0001";
const SK: &str = "sk-zq7canary-stage-0001";
const TST_PK: &str = "pk-zq7canary-tst-0001";
const TST_SK: &str = "sk-zq7canary-tst-0001";
const WRONG: &str = "sk-zq7canary-wrong-0001";
/// What no file may hold.
const MARK: &str = "zq7canary";
/// Waits for the run a `connections.test` started to end.
const ENDED: &str = "wait-for 60000 /connections/tests/running == false\nsettle\nwait 200\n";

/// The fake server and an environment with the catalogs template (no instance yet unless
/// `keys`); the vault exists (a passphrase vault outside Windows).
fn setup(keys: &[(&str, &[(&str, &str)])]) -> (Env, FakeServer) {
    let server = FakeServer::start(Script::catalogs(CSV).0).expect("the fake server");
    let e = env();
    seed(&e, &[catalogs_template(&server.origin())], keys);
    (e, server)
}

/// Waits for the secret step that asks for `field` of `reference`.
fn asks(field: &str, reference: &str) -> String {
    format!("wait-for 5000 /quickInput/mode == \"secret\"\nwait-for 5000 /quickInput/message == \"{field} for {reference}\"\n")
}

/// Waits for a pick and chooses the item `typed` filters to.
fn pick(typed: &str) -> String {
    format!("wait-for 5000 /quickInput/mode == \"pick\"\ntext {typed}\nkey enter\n")
}

/// Add Instance on catalogs up to the secret steps: a new project "Catalog", stage.
fn add_to_stage() -> String {
    format!(
        "{}{}wait-for 5000 /quickInput/mode == \"prompt\"\ntext Catalog\nkey enter\n{}",
        cmd("connections.addInstance", json!({"key": "t:catalogs"})),
        pick("New project"),
        pick("stage")
    )
}

/// Types the two keys of catalog/stage (`secret` as the secret key).
fn keys(secret: &str) -> String {
    format!("{}text {PK}\nkey enter\n{}text {secret}\nkey enter\n", asks("public_key", "catalogs/catalog/stage"), asks("secret_key", "catalogs/catalog/stage"))
}

/// The row `key` of the tree in the dump `name`.
fn row(e: &Env, name: &str, key: &str) -> Value {
    state(e, name)["connections"]["tree"]["list"].as_array().into_iter().flatten().find(|r| r["key"] == key).cloned().unwrap_or(Value::Null)
}

/// The detail lines under the selected row `key` in the dump `name`.
fn details(e: &Env, name: &str, key: &str) -> Vec<String> {
    let st = state(e, name);
    let list = st["connections"]["tree"]["list"].as_array().cloned().unwrap_or_default();
    let Some(at) = list.iter().position(|r| r["key"] == key) else { return Vec::new() };
    list[at + 1..].iter().take_while(|r| r["kind"] == "Detail").map(|r| r["text"].as_str().unwrap_or_default().to_string()).collect()
}

/// The instance `reference` in `connections.json`.
fn instance(e: &Env, project: &str, environment: &str) -> Value {
    connections_json(e)["instances"].as_array().into_iter().flatten().find(|i| i["project"] == project && i["environment"] == environment).cloned().unwrap_or(Value::Null)
}

/// Every file below `d`.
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

/// Security: no dump of the run, no file it left (config, connections files, state,
/// logs) and not its output holds a typed value (any part with [`MARK`]); `skip`: the
/// directories that hold what the user typed into a document. Returns the dumps read.
fn no_file_holds_a_value(e: &Env, out: &str, skip: &[PathBuf]) -> usize {
    let mut dumps = 0;
    for p in walk(&e.root) {
        if p == e.root.join("script.txt") || skip.iter().any(|s| p.starts_with(s)) {
            continue;
        }
        let bytes = std::fs::read(&p).unwrap();
        assert!(!bytes.windows(MARK.len()).any(|w| w == MARK.as_bytes()), "{} holds a typed value", p.display());
        if p.parent() == Some(e.root.as_path()) && p.extension().is_some_and(|x| x == "json") {
            dumps += 1;
        }
    }
    assert!(dumps > 0, "the dumps were read");
    assert!(!out.contains(MARK), "the app's output holds a typed value");
    dumps
}

#[test]
fn an_instance_is_added_through_quick_input() {
    let (e, server) = setup(&[]);
    let s = format!(
        "{SHOWN}{}{PAINTED}{}{}text {PK}\n{}key enter\n{}text {SK}\n{}key enter\n{}{}wait-for 15000 /connections/counts/instances == 1\n{}{}settle\nwait 200\n{}",
        unlock(),
        add_to_stage(),
        asks("public_key", "catalogs/catalog/stage"),
        dump(&e, "typed.json"),
        asks("secret_key", "catalogs/catalog/stage"),
        dump(&e, "typed2.json"),
        dump(&e, "final.json"),
        pick("Save and Test"),
        cmd("connections.test.toggle", json!({"key": "p:catalogs/catalog"})),
        cmd("connections.test.select", json!({"key": KEY})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = state(&e, "typed.json")["quickInput"].clone();
    assert_eq!((q["mode"].clone(), q["len"].clone()), (json!("secret"), json!(PK.len())), "{q}");
    let f = state(&e, "final.json")["quickInput"].clone();
    assert_eq!(f["items"], json!(["Save and Test", "Save", "Cancel"]), "{f}");
    let r = row(&e, "a.json", KEY);
    assert_eq!(r["state"], "ok", "{r}");
    assert!(r["text"].as_str().unwrap().contains("200"), "{r}");
    assert_eq!(server.requests().len(), 1, "one test");
    let d = details(&e, "a.json", KEY);
    assert!(d.iter().any(|l| l.starts_with(&format!("secret_key: set \u{b7} {} characters", SK.len()))), "{d:?}");
    assert!(d.iter().any(|l| l.starts_with(&format!("public_key: set \u{b7} {} characters", PK.len()))), "{d:?}");
    assert_eq!(row(&e, "a.json", "p:catalogs/catalog")["label"], "Catalog");
    let i = instance(&e, "catalog", "stage");
    assert_eq!(i["label"], "Catalog");
    assert_eq!(i["last_test"]["ok"], true, "Save and Test records the test: {i}");
    no_file_holds_a_value(&e, &out, &[]);
}

#[test]
fn a_short_value_is_refused_in_the_prompt() {
    let (e, _server) = setup(&[]);
    let s = format!("{SHOWN}{}{PAINTED}{}{}text short\nkey enter\nwait 100\n{}", unlock(), add_to_stage(), asks("public_key", "catalogs/catalog/stage"), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = state(&e, "a.json")["quickInput"].clone();
    assert_eq!(q["mode"], "secret", "the prompt stays: {q}");
    assert!(q["message"].as_str().unwrap_or_default().contains("too short to be kept out of responses safely"), "{q}");
    assert_eq!(q["len"], 5, "the value stays to be fixed");
}

#[test]
fn a_failed_test_offers_save_anyway_edit_cancel_and_cancel_saves_nothing() {
    let (e, server) = setup(&[]);
    let modal = "wait-for 15000 /modal/message == \"The test failed: 401\"\n";
    let s = format!(
        "{SHOWN}{}{PAINTED}{}{}{}{modal}{}wait-for 5000 /modal/guarded == true\nadvance 500\nkey left\nkey enter\n{}{}{}{}{modal}{}wait-for 5000 /modal/guarded == true\nadvance 500\nkey escape\nwait 500\n{}",
        unlock(),
        add_to_stage(),
        keys(WRONG),
        pick("Save and Test"),
        dump(&e, "modal.json"),
        // Edit: the flow again from the keys, the project and the environment kept
        asks("public_key", "catalogs/catalog/stage"),
        dump(&e, "edit.json"),
        keys_rest(WRONG),
        pick("Save and Test"),
        dump(&e, "modal2.json"),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let m = state(&e, "modal.json")["modal"].clone();
    assert_eq!(m["buttons"], json!(["Save Anyway", "Edit", "Cancel"]), "{m}");
    assert_eq!(m["default"], "Cancel");
    assert!(m.to_string().contains("Nothing was saved yet."), "{m}");
    assert_eq!(state(&e, "edit.json")["modal"], Value::Null);
    assert_eq!(server.requests().len(), 2, "two tests");
    let a = state(&e, "a.json");
    assert_eq!(a["modal"], Value::Null);
    assert_eq!(a["connections"]["counts"]["instances"], 0, "nothing was saved");
    assert_eq!(connections_json(&e)["instances"], json!([]));
    no_file_holds_a_value(&e, &out, &[]);
}

/// The keys after the public key's step is up (for a step [`asks`] already waited for).
fn keys_rest(secret: &str) -> String {
    format!("text {PK}\nkey enter\n{}text {secret}\nkey enter\n", asks("secret_key", "catalogs/catalog/stage"))
}

#[test]
fn save_anyway_saves_and_the_row_shows_the_failure() {
    let (e, _server) = setup(&[]);
    let s = format!(
        "{SHOWN}{}{PAINTED}{}{}{}wait-for 15000 /modal/message == \"The test failed: 401\"\n{}wait-for 5000 /modal/guarded == true\nadvance 500\nkey left\nkey left\nkey enter\nwait-for 15000 /connections/counts/instances == 1\n{}settle\nwait 200\n{}",
        unlock(),
        add_to_stage(),
        keys(WRONG),
        pick("Save and Test"),
        dump(&e, "modal.json"),
        cmd("connections.test.toggle", json!({"key": "p:catalogs/catalog"})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let r = row(&e, "a.json", KEY);
    assert_eq!(r["state"], "failed", "{r}");
    assert!(r["text"].as_str().unwrap().contains("401"), "{r}");
    let i = instance(&e, "catalog", "stage");
    assert_eq!((i["last_test"]["ok"].clone(), i["last_test"]["status"].clone()), (json!(false), json!(401)), "{i}");
    assert_eq!(i["fields_set"]["secret_key"]["len"], WRONG.len());
    no_file_holds_a_value(&e, &out, &[]);
}

#[test]
fn replace_keys_keeps_the_old_ones_as_previous_and_restore_swaps_back() {
    let (e, server) = setup(&[("catalogs/catalog/stage", &[("public_key", PK), ("secret_key", SK)])]);
    let note = "Restored the previous keys of 1 instance.";
    let s = format!(
        "{SHOWN}{}{PAINTED}{}{}{}{}{}{}{ENDED}{}{}wait-for 5000 /agent/customize/progress/notes/connections.note:i:catalogs~1catalog~1stage/text == \"{note}\"\n{}{ENDED}{}",
        unlock(),
        cmd("connections.test.toggle", json!({"key": "p:catalogs/catalog"})),
        cmd("connections.test.select", json!({"key": KEY})),
        cmd("connections.replaceKeys", json!({"key": KEY})),
        keys(WRONG),
        dump(&e, "replaced.json"),
        cmd("connections.test", json!({"key": KEY})),
        dump(&e, "a.json"),
        cmd("connections.restorePrevious", json!({"key": KEY})),
        cmd("connections.test", json!({"key": KEY})),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = row(&e, "a.json", KEY);
    assert_eq!(a["state"], "failed", "the new key fails: {a}");
    assert!(a["text"].as_str().unwrap().contains("401"), "{a}");
    assert!(details(&e, "a.json", KEY).iter().any(|l| l == "Previous keys are kept"), "{:?}", details(&e, "a.json", KEY));
    let b = row(&e, "b.json", KEY);
    assert_eq!(b["state"], "ok", "the old keys are back: {b}");
    assert!(b["text"].as_str().unwrap().contains("200"), "{b}");
    assert_eq!(details(&e, "b.json", KEY).first().map(String::as_str), Some(note), "the note under the row");
    assert_eq!(server.requests().len(), 2);
    no_file_holds_a_value(&e, &out, &[]);
}

#[test]
fn replace_keys_of_a_project_does_its_environments_one_after_another_and_forget_drops_the_previous() {
    let (e, server) = setup(&[("catalogs/catalog/stage", &[("public_key", PK), ("secret_key", WRONG)]), ("catalogs/catalog/tst", &[("public_key", TST_PK), ("secret_key", WRONG)])]);
    let tst = "catalogs/catalog/tst";
    let s = format!(
        "{SHOWN}{}{PAINTED}{}{}{}{}{}{}{}text {TST_PK}\nkey enter\n{}text {TST_SK}\nkey enter\n{}{}{}{ENDED}{}{}{}settle\nwait 500\n{}",
        unlock(),
        cmd("connections.test.toggle", json!({"key": "p:catalogs/catalog"})),
        cmd("connections.replaceKeys", json!({"key": "p:catalogs/catalog"})),
        dump(&e, "envs.json"),
        pick("stage"),
        keys(SK),
        pick("tst"),
        asks("public_key", tst),
        asks("secret_key", tst),
        // the pick again: Done ends
        dump(&e, "again.json"),
        pick("Done"),
        cmd("connections.test", json!({"key": "p:catalogs/catalog"})),
        dump(&e, "a.json"),
        cmd("connections.forgetPrevious", json!({"key": "p:catalogs/catalog"})),
        cmd("connections.test.select", json!({"key": KEY})),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = state(&e, "envs.json")["quickInput"].clone();
    assert_eq!(q["items"], json!(["stage", "tst", "prod", "Done"]), "{q}");
    assert_eq!(q["descriptions"], json!(["has keys", "has keys", "", ""]), "{q}");
    assert_eq!(state(&e, "again.json")["quickInput"]["mode"], "pick", "the environments again");
    for k in [KEY, "i:catalogs/catalog/tst"] {
        assert_eq!(row(&e, "a.json", k)["state"], "ok", "{k}: {}", row(&e, "a.json", k));
    }
    assert_eq!(server.requests().len(), 2);
    let d = details(&e, "b.json", KEY);
    assert!(d.iter().any(|l| l.starts_with("secret_key: set")), "{d:?}");
    assert!(!d.iter().any(|l| l == "Previous keys are kept"), "forgotten: {d:?}");
    no_file_holds_a_value(&e, &out, &[]);
}

#[test]
fn edit_changes_a_variable_and_keeps_the_keys() {
    let server = FakeServer::start(Script::catalogs(CSV).0).expect("the fake server");
    let e = env();
    let mut t = catalogs_template(&server.origin());
    t.vars = vec!["region".into()];
    seed(&e, &[t], &[("catalogs/catalog/stage", &[("public_key", PK), ("secret_key", SK)])]);
    let s = format!(
        "{SHOWN}{}{PAINTED}{}{}{}wait-for 5000 /quickInput/mode == \"prompt\"\ntext eu-west\nkey enter\n{}{}{}{ENDED}{}",
        unlock(),
        cmd("connections.edit", json!({"key": KEY})),
        dump(&e, "pick.json"),
        pick("region"),
        pick("Done"),
        cmd("connections.test.toggle", json!({"key": "p:catalogs/catalog"})),
        cmd("connections.test", json!({"key": KEY})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = state(&e, "pick.json")["quickInput"].clone();
    assert_eq!(q["items"], json!(["Label", "Base URL for this instance", "region", "Done"]), "{q}");
    assert_eq!(q["descriptions"], json!(["not set", "the template's", "not set", ""]), "{q}");
    let i = instance(&e, "catalog", "stage");
    assert_eq!(i["vars"], json!({"region": "eu-west"}), "{i}");
    assert_eq!(i["fields_set"]["secret_key"]["len"], SK.len(), "the keys stay: {i}");
    assert_eq!(i["fields_set"]["public_key"]["len"], PK.len());
    let r = row(&e, "a.json", KEY);
    assert_eq!(r["state"], "ok", "{r}");
    assert_eq!(server.requests().len(), 1);
    no_file_holds_a_value(&e, &out, &[]);
}

#[test]
fn a_pasted_key_with_a_newline_is_accepted() {
    let (e, server) = setup(&[]);
    // the key copied from a document with its line break; the document emptied after
    let s = format!(
        "{SHOWN}{}{PAINTED}cmd workbench.action.files.newUntitledFile\ntype {SK}\nkey enter\nkey ctrl+a\nkey ctrl+c\nkey backspace\nsettle\n{}{}text {PK}\nkey enter\n{}key ctrl+v\n{}key enter\n{}wait-for 15000 /connections/counts/instances == 1\n{}{}settle\nwait 200\n{}",
        unlock(),
        add_to_stage(),
        asks("public_key", "catalogs/catalog/stage"),
        asks("secret_key", "catalogs/catalog/stage"),
        dump(&e, "pasted.json"),
        pick("Save and Test"),
        cmd("connections.test.toggle", json!({"key": "p:catalogs/catalog"})),
        cmd("connections.test.select", json!({"key": KEY})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "pasted.json")["quickInput"]["len"], SK.len(), "the line break is not part of the key");
    let r = row(&e, "a.json", KEY);
    assert_eq!(r["state"], "ok", "{r}");
    assert!(r["text"].as_str().unwrap().contains("200"), "{r}");
    assert_eq!(server.requests().len(), 1);
    assert_eq!(instance(&e, "catalog", "stage")["fields_set"]["secret_key"]["len"], SK.len());
    // the document the user typed the key into is theirs: its journal is not checked
    no_file_holds_a_value(&e, &out, &[e.root.join("state")]);
}
