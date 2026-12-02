use crate::connections_env::*;
use ferrum_connections::fake_http::{FakeServer, Script};
use serde_json::{Value, json};

fn set(field: &str, value: Value) -> String {
    cmd("connections.form.set", json!({"field": field, "value": value}))
}

/// The form's row `id` in the dump `name` (null when it is not shown).
fn row(e: &Env, name: &str, id: &str) -> Value {
    let st = state(e, name);
    st["connections"]["form"]["rows"].as_array().and_then(|r| r.iter().find(|r| r["id"] == id).cloned()).unwrap_or(Value::Null)
}

const SAVED: &str = "wait-for 15000 /connections/form == null\n";

#[test]
fn a_template_is_added_through_the_forms_commands() {
    let e = env();
    let server = FakeServer::start(Script::default()).expect("the fake server");
    let origin = server.origin();
    let mut s = format!("{REFRESH}{}", cmd("connections.addTemplate", Value::Null));
    s += &dump(&e, "a.json");
    for (f, v) in [
        ("name", json!("orders")),
        ("description", json!("Order service")),
        ("base_url", json!(format!("{origin}/p/{{project}}/{{env}}"))),
        ("env.add", json!("stage")),
        ("env.add", json!("tst")),
        ("env.add", json!("prod")),
        ("env.2.protected", json!(true)),
        ("auth.scheme", json!("basic")),
        ("test.method", json!("GET")),
        ("test.path", json!("/echo")),
    ] {
        s += &set(f, v);
    }
    s += &cmd("connections.form.save", Value::Null);
    s += &format!("wait-for 15000 /connections/counts/templates == 1\n{SAVED}wait 300\n{}", dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = &state(&e, "a.json")["connections"]["form"];
    assert_eq!(a["editing"], Value::Null, "a new template: {a}");
    assert_eq!(a["rows"][0]["id"], "name");
    let b = &state(&e, "b.json")["connections"];
    assert_eq!(b["counts"]["templates"], 1);
    assert_eq!(b["form"], Value::Null, "the form closed");
    let j = connections_json(&e);
    let t = &j["templates"][0];
    assert_eq!(t["name"], "orders");
    assert_eq!(t["description"], "Order service");
    assert_eq!(t["methods"], json!(["GET", "HEAD", "POST", "PUT", "PATCH"]), "DELETE is off: {t}");
    assert_eq!(t["environments"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect::<Vec<_>>(), ["stage", "tst", "prod"]);
    assert_eq!(t["environments"][2]["protected"], true);
    assert_eq!(t["auth"], json!({"scheme": "basic", "username": "username", "password": "password", "username_is_secret": true}));
    assert_eq!(t["test"], json!({"method": "GET", "path": "/echo", "expect": "200-299"}));
    assert!(server.requests().is_empty(), "nothing was sent to the network");
}

#[test]
fn an_invalid_form_stays_open_with_the_error_on_its_field() {
    let e = env();
    let mut s = format!("{REFRESH}{}", cmd("connections.addTemplate", Value::Null));
    s += &set("name", json!("orders"));
    s += &set("base_url", json!("http://example.com"));
    s += &cmd("connections.form.save", Value::Null);
    s += &format!("wait 300\n{}", dump(&e, "a.json"));
    s += &set("base_url", json!("https://orders.example"));
    s += &cmd("connections.form.save", Value::Null);
    s += &format!("wait 300\n{}", dump(&e, "b.json"));
    // a refused value of a field is its error too
    s += &set("limits.per_second", json!("many"));
    s += &dump(&e, "c.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = &state(&e, "a.json")["connections"];
    assert_eq!(a["form"]["error"][0], "base_url", "{}", a["form"]);
    assert!(a["form"]["error"][1].as_str().unwrap().contains("https"), "{}", a["form"]["error"]);
    assert_eq!(a["form"]["saving"], false);
    assert_eq!(a["counts"]["templates"], 0);
    let b = &state(&e, "b.json")["connections"];
    assert_eq!(b["form"]["error"], json!(["env.add", "Add at least one environment."]));
    assert_eq!(row(&e, "b.json", "base_url")["value"], "https://orders.example", "the draft is kept");
    let c = &state(&e, "c.json")["connections"];
    assert_eq!(c["form"]["error"][0], "limits.per_second");
    assert_eq!(row(&e, "c.json", "limits.per_second")["value"], "5", "the draft is unchanged");
    assert!(!conn_dir(&e).join("connections.json").exists() || connections_json(&e)["templates"].as_array().is_none_or(|t| t.is_empty()));
}

#[test]
fn plain_http_needs_the_deliberate_dialog() {
    let e = env();
    let mut s = format!("{REFRESH}{}", cmd("connections.addTemplate", Value::Null));
    s += &set("name", json!("orders"));
    s += &set("more", json!(true));
    s += &set("allow_http", json!(true));
    s += &format!("wait-for 5000 /modal/message == \"Allow plain HTTP for orders?\"\n{}", dump(&e, "a.json"));
    s += "advance 500\nkey escape\nwait 200\n";
    s += &dump(&e, "b.json");
    // Allow (the modal's guard over, Allow chosen) turns it on
    s += &set("allow_http", json!(true));
    s += "wait-for 5000 /modal/guarded == true\nadvance 500\nkey left\nkey enter\nwait 200\n";
    s += &dump(&e, "c.json");
    // off needs no dialog; "confirmed" skips it
    s += &set("allow_http", json!(false));
    s += &cmd("connections.form.set", json!({"field": "allow_http", "value": true, "confirmed": true}));
    s += &dump(&e, "d.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let m = &a["modal"];
    assert_eq!(m["message"], "Allow plain HTTP for orders?");
    assert_eq!(m["detail"], "Keys are sent unencrypted. Use only on a network you trust.");
    assert_eq!(m["buttons"], json!(["Allow", "Cancel"]));
    assert_eq!(m["default"], "Cancel");
    assert_eq!(m["irreversible"], json!(["Allow"]));
    assert_eq!(row(&e, "a.json", "allow_http")["value"], "false", "unchanged while asking");
    assert_eq!(state(&e, "b.json")["modal"], Value::Null);
    assert_eq!(row(&e, "b.json", "allow_http")["value"], "false", "Cancel changes nothing");
    assert_eq!(state(&e, "c.json")["modal"], Value::Null);
    assert_eq!(row(&e, "c.json", "allow_http")["value"], "true", "Allow turns it on");
    assert_eq!(state(&e, "d.json")["modal"], Value::Null, "confirmed: no dialog");
    assert_eq!(row(&e, "d.json", "allow_http")["value"], "true");
}

#[test]
fn editing_keeps_unknown_fields_and_the_name_is_read_only() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[]);
    let mut j = connections_json(&e);
    j["templates"][0]["x_future"] = json!(1);
    write_connections_json(&e, &j);
    let mut s = format!("{REFRESH}{}", cmd("connections.edit", json!({"key": "t:catalogs"})));
    s += &dump(&e, "a.json");
    s += &set("name", json!("other"));
    s += &set("description", json!("Catalog services, edited"));
    s += &dump(&e, "b.json");
    s += &cmd("connections.form.save", Value::Null);
    s += &format!("{SAVED}{}", dump(&e, "c.json"));
    s += &cmd("connections.openNotes", json!({"key": "t:catalogs"}));
    s += &dump(&e, "d.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = &state(&e, "a.json")["connections"]["form"];
    assert_eq!(a["editing"], "catalogs");
    let name = row(&e, "a.json", "name");
    assert_eq!((name["value"].as_str(), name["readOnly"].as_bool()), (Some("catalogs"), Some(true)));
    assert_eq!(row(&e, "a.json", "auth.username")["value"], "public_key", "field names, not values");
    let b = &state(&e, "b.json")["connections"]["form"];
    assert_eq!(b["error"], json!(["name", "Use Rename... to rename a template."]));
    assert_eq!(row(&e, "b.json", "name")["value"], "catalogs");
    assert_eq!(state(&e, "c.json")["connections"]["form"], Value::Null);
    let j = connections_json(&e);
    let t = &j["templates"][0];
    assert_eq!(t["name"], "catalogs");
    assert_eq!(t["description"], "Catalog services, edited");
    assert_eq!(t["x_future"], 1, "the unknown field survived: {t}");
    let d = &state(&e, "d.json")["connections"]["form"];
    assert_eq!((d["editing"].as_str(), d["focus"].as_str()), (Some("catalogs"), Some("notes")));
}

#[test]
fn plain_http_as_text_needs_the_dialog_too() {
    let e = env();
    let mut s = format!("{REFRESH}{}", cmd("connections.addTemplate", Value::Null));
    s += &set("name", json!("orders"));
    s += &set("more", json!(true));
    s += &set("allow_http", json!("true"));
    s += &format!("wait 200\n{}", dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["modal"]["message"], "Allow plain HTTP for orders?");
    assert_eq!(row(&e, "a.json", "allow_http")["value"], "false");
}

#[test]
fn allow_changes_only_the_form_it_was_asked_for() {
    let e = env();
    let mut s = format!("{REFRESH}{}", cmd("connections.addTemplate", Value::Null));
    s += &set("more", json!(true));
    s += &set("allow_http", json!(true));
    s += "wait-for 5000 /modal/message == \"Allow plain HTTP for this template?\"\n";
    // the form is cancelled and a new one opened while the dialog is up
    s += &cmd("connections.form.cancel", Value::Null);
    s += &cmd("connections.addTemplate", Value::Null);
    s += &set("more", json!(true));
    s += "advance 500\nkey left\nkey enter\nwait 200\n";
    s += &dump(&e, "a.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["modal"], Value::Null, "Allow was chosen");
    assert_eq!(row(&e, "a.json", "allow_http")["value"], "false", "the new form is not changed");
}

#[test]
fn opening_another_form_asks_before_discarding_changes() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[]);
    let add = cmd("connections.addTemplate", Value::Null);
    let edit = cmd("connections.edit", json!({"key": "t:catalogs"}));
    // no changes: no question
    let mut s = format!("{REFRESH}{add}{edit}wait 200\n{}", dump(&e, "a.json"));
    // a changed template being edited
    s += &set("description", json!("changed"));
    s += &format!("{add}wait 200\n{}", dump(&e, "b.json"));
    s += "advance 500\nkey escape\nwait 200\n";
    s += &dump(&e, "c.json");
    // Discard opens the new form; a changed new one asks too
    s += &format!("{add}wait-for 5000 /modal/guarded == true\nadvance 500\nkey left\nkey enter\nwait 200\n{}", dump(&e, "d.json"));
    s += &set("name", json!("orders"));
    s += &format!("{edit}wait 200\n{}", dump(&e, "e.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["modal"], Value::Null, "nothing to discard");
    assert_eq!(a["connections"]["form"]["editing"], "catalogs");
    let b = state(&e, "b.json");
    assert_eq!(b["modal"]["message"], "Discard changes to catalogs?");
    assert_eq!(b["modal"]["buttons"], json!(["Discard", "Cancel"]));
    assert_eq!(b["modal"]["default"], "Cancel");
    assert_eq!(b["connections"]["form"]["editing"], "catalogs", "nothing replaced while asking");
    let c = state(&e, "c.json");
    assert_eq!(c["connections"]["form"]["editing"], "catalogs", "Cancel keeps the changes");
    assert_eq!(row(&e, "c.json", "description")["value"], "changed");
    let d = state(&e, "d.json");
    assert_eq!(d["modal"], Value::Null);
    assert_eq!(d["connections"]["form"]["editing"], Value::Null, "Discard opened the new form");
    assert_eq!(state(&e, "e.json")["modal"]["message"], "Discard the new template?");
}

#[test]
fn save_before_the_first_snapshot_says_it_is_loading() {
    let e = env();
    let s = format!("{}{}{}", cmd("connections.addTemplate", Value::Null), cmd("connections.form.save", Value::Null), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let f = &state(&e, "a.json")["connections"]["form"];
    assert_eq!(f["error"], json!(["save", "Loading connections..."]), "{f}");
    assert_eq!(f["saving"], false);
}
