//! The path rules of a key in its form: the rows that add, change and remove a rule, what
//! the form says about a rule, and that a rule that is not one is refused on its row with
//! nothing saved. A key's menu opens the form at these rows.

use crate::vault_env::*;
use serde_json::{Value, json};

const NAME: &str = "staging-api";
const SAVED: &str = "wait-for 15000 /vault/form == null\n";
const NO_RULES: &str = "No rules: every read follows 'Reads' above.";
const WITH_RULES: &str = "A read that no rule allows asks.";
const UNDER_ALLOW: &str =
    "An allow rule also covers this path; spellings of it that Ferrum does not recognise would run without asking. List the allowed paths specifically if this matters.";
const WRITES_ONLY: &str = "Reads of this path are not covered; use * to cover them.";

fn set(field: &str, value: Value) -> String {
    cmd("vault.form.set", json!({"field": field, "value": value}))
}

fn open_rules() -> String {
    cmd("vault.pathRules", json!({"key": format!("t:{NAME}")}))
}

fn form(e: &Env, name: &str) -> Value {
    state(e, name)["vault"]["form"].clone()
}

fn row(e: &Env, name: &str, id: &str) -> Value {
    form(e, name)["rows"].as_array().and_then(|r| r.iter().find(|r| r["id"] == id).cloned()).unwrap_or(Value::Null)
}

/// The rules the form of dump `name` shows: (method, pattern, decision) per rule.
fn shown(e: &Env, name: &str) -> Vec<(String, String, String)> {
    let v = |id: String| row(e, name, &id)["value"].as_str().map(str::to_string);
    (0..).map_while(|i| Some((v(format!("path_rules.{i}.method"))?, v(format!("path_rules.{i}.path"))?, v(format!("path_rules.{i}.then"))?))).collect()
}

fn rule(m: &str, p: &str, t: &str) -> (String, String, String) {
    (m.to_string(), p.to_string(), t.to_string())
}

fn saved_rules(e: &Env) -> Value {
    connections_json(e)["templates"][0].get("path_rules").cloned().unwrap_or(Value::Null)
}

#[test]
fn a_keys_menu_opens_its_form_at_the_path_rules() {
    let e = env();
    quick_key(&e, "http://127.0.0.1:9", NAME, "k-menu-0123456789");
    let s = format!("{REFRESH}{}{}wait-for 5000 /vault/form/editing == \"{NAME}\"\n{}", unlock(), open_rules(), dump(&e, "a.json"));
    let (code, out) = run_rendered(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = form(&e, "a.json");
    assert_eq!((a["editing"].as_str(), a["focus"].as_str()), (Some(NAME), Some("path_rules.add")), "{a}");
    let add = row(&e, "a.json", "path_rules.add");
    assert_eq!((add["label"].as_str(), add["kind"].as_str(), add["readOnly"].as_bool()), (Some("Add rule"), Some("text"), Some(false)), "{add}");
    assert!(add["hint"].as_str().unwrap().starts_with(NO_RULES), "{add}");
    assert!(add["rect"].is_array(), "the row is painted, and in view: {add}");
    assert!(shown(&e, "a.json").is_empty());
}

#[test]
fn rules_are_added_changed_removed_saved_and_shown_again() {
    let e = env();
    quick_key(&e, "http://127.0.0.1:9", NAME, "k-rules-0123456789");
    let mut s = format!("{REFRESH}{}{}", unlock(), open_rules());
    s += &set("path_rules.add", json!("/customers/*"));
    s += &set("path_rules.add", json!("/admin"));
    s += &set("path_rules.add", json!("/tmp"));
    s += &set("path_rules.add", json!("/reports/daily"));
    s += &dump(&e, "a.json");
    // a decision changed: the method nobody chose follows it
    s += &set("path_rules.1.then", json!("block"));
    s += &set("path_rules.2.remove", Value::Null);
    s += &set("path_rules.2.path", json!("/reports/*"));
    s += &set("path_rules.2.method", json!("HEAD"));
    s += &format!("settle\n{}", dump(&e, "b.json"));
    s += &cmd("vault.form.save", Value::Null);
    s += &format!("{SAVED}wait 300\n{}", dump(&e, "c.json"));
    s += &open_rules();
    s += &format!("wait-for 5000 /vault/form/editing == \"{NAME}\"\n{}", dump(&e, "d.json"));
    let (code, out) = run_rendered(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(shown(&e, "a.json"), [rule("GET", "/customers/*", "allow"), rule("GET", "/admin", "allow"), rule("GET", "/tmp", "allow"), rule("GET", "/reports/daily", "allow")]);
    assert!(row(&e, "a.json", "path_rules.add")["hint"].as_str().unwrap().starts_with(WITH_RULES));
    let want = [rule("GET", "/customers/*", "allow"), rule("*", "/admin", "block"), rule("HEAD", "/reports/*", "allow")];
    assert_eq!(shown(&e, "b.json"), want);
    // each part of a rule is painted, and has its Remove
    for id in ["path_rules.0.method", "path_rules.0.path", "path_rules.0.then", "path_rules.0.remove", "path_rules.2.path"] {
        assert!(row(&e, "b.json", id)["rect"].is_array(), "{id}: {}", row(&e, "b.json", id));
    }
    assert_eq!(row(&e, "b.json", "path_rules.0.method")["options"], json!(["*", "GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"]));
    assert_eq!(row(&e, "b.json", "path_rules.0.then")["options"], json!(["allow", "ask", "block"]));
    assert_eq!(form(&e, "b.json")["error"], Value::Null);
    // saved: the file holds them, and nothing waits for a review (the confirmed settings hold them too)
    assert_eq!(saved_rules(&e), json!([{"method": "GET", "path": "/customers/*", "then": "allow"}, {"method": "*", "path": "/admin", "then": "block"}, {"method": "HEAD", "path": "/reports/*", "then": "allow"}]));
    let c = state(&e, "c.json");
    assert_eq!(c["vault"]["drift"], json!([]), "{}", c["vault"]["drift"]);
    assert_eq!(shown(&e, "d.json"), want, "the form opened again shows them");
}

#[test]
fn a_rule_that_is_not_one_is_refused_on_its_row_and_warnings_refuse_nothing() {
    let e = env();
    quick_key(&e, "http://127.0.0.1:9", NAME, "k-warn-0123456789");
    let mut s = format!("{REFRESH}{}{}", unlock(), open_rules());
    s += &set("path_rules.add", json!("/a*b"));
    s += &dump(&e, "a.json");
    s += &set("path_rules.add", json!("/reports/*"));
    s += &set("path_rules.add", json!("/reports/export"));
    s += &set("path_rules.1.then", json!("ask"));
    s += &set("path_rules.add", json!("/v1/**"));
    s += &set("path_rules.add", json!("/jobs"));
    s += &set("path_rules.3.method", json!("DELETE"));
    s += &set("path_rules.3.then", json!("block"));
    s += &dump(&e, "b.json");
    // an edit that is not a pattern: taken as typed, refused at Save on its row
    s += &set("path_rules.0.path", json!("reports"));
    s += &cmd("vault.form.save", Value::Null);
    s += &format!("wait 300\nsettle\n{}", dump(&e, "c.json"));
    s += &set("path_rules.0.path", json!("/reports/*"));
    s += &cmd("vault.form.save", Value::Null);
    s += &format!("{SAVED}wait 300\n{}", dump(&e, "d.json"));
    let (code, out) = run_rendered(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = form(&e, "a.json");
    assert_eq!(a["error"][0], "path_rules.add", "{a}");
    assert!(a["error"][1].as_str().unwrap().contains("* stands for one whole segment"), "{}", a["error"]);
    assert!(shown(&e, "a.json").is_empty(), "nothing was added");
    assert_eq!(shown(&e, "b.json"), [rule("GET", "/reports/*", "allow"), rule("*", "/reports/export", "ask"), rule("GET", "/v1/**", "allow"), rule("DELETE", "/jobs", "block")]);
    let hint = |id: &str| row(&e, "b.json", id)["hint"].as_str().unwrap_or("?").to_string();
    assert_eq!(hint("path_rules.0.path"), "");
    assert_eq!(hint("path_rules.1.path"), UNDER_ALLOW);
    assert_eq!(hint("path_rules.2.path"), "Allows every path under /v1.");
    assert_eq!(hint("path_rules.3.path"), WRITES_ONLY);
    assert_eq!(form(&e, "b.json")["error"], Value::Null, "a warning is not a refusal");
    let c = form(&e, "c.json");
    assert_eq!(c["error"], json!(["path_rules.0.path", "A path rule's pattern must start with / and be at most 512 bytes."]), "{c}");
    assert_eq!(c["saving"], false);
    assert_eq!(form(&e, "d.json"), Value::Null, "the corrected form saved and closed");
    assert_eq!(saved_rules(&e).as_array().map(Vec::len), Some(4), "{}", saved_rules(&e));
}

/// The file between the refused save and the corrected one holds no rule.
#[test]
fn a_refused_save_writes_no_rule() {
    let e = env();
    quick_key(&e, "http://127.0.0.1:9", NAME, "k-none-0123456789");
    let mut s = format!("{REFRESH}{}{}", unlock(), open_rules());
    s += &set("path_rules.add", json!("/customers/*"));
    s += &set("path_rules.add", json!("/ok"));
    s += &set("path_rules.1.path", json!("/a/**/b"));
    s += &cmd("vault.form.save", Value::Null);
    s += &format!("wait 500\nsettle\n{}", dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(form(&e, "a.json")["error"][0], "path_rules.1.path");
    assert_eq!(saved_rules(&e), Value::Null, "nothing was saved, the valid rule neither");
}
