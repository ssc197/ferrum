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
