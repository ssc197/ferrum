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

// ------------------------------------------------------------------ painting and input

/// The form's dump `name` (`/connections/form`).
fn form(e: &Env, name: &str) -> Value {
    state(e, name)["connections"]["form"].clone()
}

/// The ids of the rows a new template's form shows, in order (none is read-only).
fn new_rows(e: &Env, name: &str) -> Vec<String> {
    form(e, name)["rows"].as_array().unwrap().iter().filter(|r| r["readOnly"] == false).map(|r| r["id"].as_str().unwrap().to_string()).collect()
}

/// The `[x, y, w, h]` of a dumped rect.
fn rect(v: &Value) -> [f64; 4] {
    let a = v.as_array().unwrap_or_else(|| panic!("not a rect: {v}"));
    [a[0].as_f64().unwrap(), a[1].as_f64().unwrap(), a[2].as_f64().unwrap(), a[3].as_f64().unwrap()]
}

#[test]
fn a_template_is_added_by_clicking_and_typing() {
    let e = env();
    let mut s = format!("{REFRESH}{}", cmd("connections.addTemplate", Value::Null));
    s += &format!("dump-painted {}\n", e.root.join("p.json").display());
    s += &dump(&e, "a.json");
    s += "click-at /connections/form/rows/0/rect\ntype orders\nkey tab\ntype Orders API\nkey tab\ntext https://orders.example/api\n";
    s += &dump(&e, "b.json");
    // the Add environment row (rows: name, description, base URL, projects, env.add)
    s += "click-at /connections/form/rows/4/rect\ntype prod\nkey enter\n";
    s += &dump(&e, "c.json");
    s += "click-at /connections/form/save\n";
    s += &format!("wait-for 15000 /connections/counts/templates == 1\n{SAVED}{}", dump(&e, "d.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = form(&e, "a.json");
    assert!(a["rows"][0]["rect"].is_array(), "rows have their rects: {}", a["rows"][0]);
    assert!(a["save"].is_array() && a["cancel"].is_array(), "{a}");
    let painted: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(e.root.join("p.json")).unwrap()).unwrap();
    assert!(painted.iter().any(|p| p["text"] == "New connection template"), "the title is painted");
    let b = form(&e, "b.json");
    assert_eq!(b["focus"], "base_url", "{b}");
    assert_eq!(row(&e, "b.json", "name")["value"], "orders");
    assert_eq!(row(&e, "b.json", "description")["value"], "Orders API");
    assert_eq!(row(&e, "b.json", "base_url")["value"], "https://orders.example/api");
    assert_eq!(row(&e, "c.json", "env.0.name")["value"], "prod", "Enter adds the environment");
    assert_eq!(row(&e, "c.json", "env.add")["value"], "");
    assert_eq!(form(&e, "c.json")["focus"], "env.add", "the focus stays on Add environment");
    assert_eq!(state(&e, "d.json")["connections"]["counts"]["templates"], 1);
    let j = connections_json(&e);
    let t = &j["templates"][0];
    assert_eq!((t["name"].as_str(), t["description"].as_str(), t["base_url"].as_str()), (Some("orders"), Some("Orders API"), Some("https://orders.example/api")));
    assert_eq!(t["environments"][0]["name"], "prod");
}

#[test]
fn tab_walks_every_row_then_the_buttons() {
    let e = env();
    let mut s = format!("{REFRESH}{}", cmd("connections.addTemplate", Value::Null));
    s += "click-at /connections/form/rows/0/rect\n";
    s += &dump(&e, "start.json");
    for k in 0..24 {
        s += "key tab\n";
        s += &dump(&e, &format!("t{k}.json"));
    }
    s += "key shift+tab\n";
    s += &dump(&e, "back.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let mut stops = new_rows(&e, "start.json");
    stops.extend(["save".to_string(), "cancel".to_string()]);
    assert_eq!(form(&e, "start.json")["focus"], "name");
    for k in 0..24 {
        assert_eq!(form(&e, &format!("t{k}.json"))["focus"], stops[(k + 1) % stops.len()], "tab {}", k + 1);
    }
    assert_eq!(form(&e, "back.json")["focus"], stops[23 % stops.len()], "shift+tab goes back");
}

#[test]
fn space_toggles_a_switch_and_a_method_check() {
    let e = env();
    let mut s = format!("{REFRESH}{}", cmd("connections.addTemplate", Value::Null));
    s += "click-at /connections/form/rows/0/rect\n";
    s += &dump(&e, "a.json");
    s += "key tab tab tab\nkey space\n";
    s += &dump(&e, "b.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let rows = new_rows(&e, "a.json");
    let to_delete = rows.iter().position(|r| r == "methods.DELETE").unwrap() - rows.iter().position(|r| r == "has_projects").unwrap();
    assert_eq!(form(&e, "b.json")["focus"], "has_projects");
    assert_eq!(row(&e, "b.json", "has_projects")["value"], "false", "Space turned the switch off");
    let mut s = format!("{REFRESH}{}", cmd("connections.addTemplate", Value::Null));
    s += "click-at /connections/form/rows/0/rect\nkey tab tab tab\n";
    s += &"key tab\n".repeat(to_delete);
    s += "key space\n";
    s += &dump(&e, "c.json");
    s += "key space\n";
    s += &dump(&e, "d.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(form(&e, "c.json")["focus"], "methods.DELETE");
    assert_eq!(row(&e, "c.json", "methods.DELETE")["value"], "true", "Space checked DELETE");
    assert_eq!(row(&e, "d.json", "methods.DELETE")["value"], "false", "and unchecked it");
}

#[test]
fn the_error_is_painted_under_its_field() {
    let e = env();
    let mut s = format!("{REFRESH}{}", cmd("connections.addTemplate", Value::Null));
    s += "click-at /connections/form/rows/0/rect\ntype Ferrum\nclick-at /connections/form/save\n";
    s += &dump(&e, "a.json");
    s += &format!("dump-painted {}\n", e.root.join("p.json").display());
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let f = form(&e, "a.json");
    assert_eq!(f["error"][0], "name", "{f}");
    let message = f["error"][1].as_str().unwrap();
    let name = rect(&row(&e, "a.json", "name")["rect"]);
    let next = rect(&row(&e, "a.json", "description")["rect"]);
    let painted: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(e.root.join("p.json")).unwrap()).unwrap();
    let lines: Vec<&Value> = painted
        .iter()
        .filter(|p| p["kind"] == "text" && p["text"].as_str().is_some_and(|t| !t.is_empty() && message.contains(t.trim())))
        .filter(|p| p["x"].as_f64().unwrap() >= name[0] - 0.5 && p["y"].as_f64().unwrap() >= name[1] + name[3] - 0.5)
        .collect();
    assert!(!lines.is_empty(), "the message {message:?} is painted");
    let first = lines[0];
    assert!(message.starts_with(first["text"].as_str().unwrap().trim()), "{first}");
    let y = first["y"].as_f64().unwrap();
    assert!(y >= name[1] + name[3] - 0.5 && y < next[1], "under the name row ({name:?}) and above the next ({next:?}): {first}");
    let joined: String = lines.iter().map(|p| p["text"].as_str().unwrap().trim()).collect::<Vec<_>>().join(" ");
    assert_eq!(joined, message, "the whole message, wrapped");
}

#[test]
fn the_notes_area_takes_many_lines_up_to_32_kib() {
    let e = env();
    let lines: Vec<String> = (1..=40).map(|i| format!("line{i}")).collect();
    let mut s = format!("{REFRESH}{}", cmd("connections.addTemplate", Value::Null));
    s += "click-at /connections/form/rows/0/rect\n";
    s += &dump(&e, "a.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let to_notes = new_rows(&e, "a.json").iter().position(|r| r == "notes").unwrap();
    let mut s = format!("{REFRESH}{}", cmd("connections.addTemplate", Value::Null));
    s += "click-at /connections/form/rows/0/rect\n";
    s += &"key tab\n".repeat(to_notes);
    s += &format!("type {}\n", lines.join("\\n"));
    s += &dump(&e, "b.json");
    s += &format!("text {}\n", "x".repeat(33 * 1024));
    s += &dump(&e, "c.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(form(&e, "b.json")["focus"], "notes");
    assert_eq!(row(&e, "b.json", "notes")["value"], lines.join("\n"), "the draft has the 40 lines");
    let c = form(&e, "c.json");
    assert_eq!(c["error"], json!(["notes", "Notes are limited to 32 KiB."]));
    assert_eq!(row(&e, "c.json", "notes")["value"], lines.join("\n"), "the paste is refused");
}

#[test]
fn opening_the_template_form_closes_the_mcp_form() {
    let e = env();
    let mut s = format!("{REFRESH}{}", cmd("workbench.mcp.addConfiguration", json!({"paste": "npx -y some-mcp-server"})));
    s += &dump(&e, "a.json");
    s += &cmd("connections.addTemplate", Value::Null);
    s += &dump(&e, "b.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert!(a["agent"]["customize"]["form"].is_object(), "the MCP form is open: {}", a["agent"]["customize"]["form"]);
    let b = state(&e, "b.json");
    assert_eq!(b["agent"]["customize"]["form"], Value::Null, "the MCP form closed");
    assert!(b["connections"]["form"].is_object());
}

#[test]
fn opening_the_mcp_form_closes_the_template_form() {
    let e = env();
    let mcp = cmd("workbench.mcp.addConfiguration", json!({"paste": "npx -y some-mcp-server"}));
    // unchanged: closed without a question
    let mut s = format!("{REFRESH}{}{mcp}", cmd("connections.addTemplate", Value::Null));
    s += &dump(&e, "a.json");
    // asked first; Cancel keeps it, Discard closes it and opens the MCP form
    s += &cmd("connections.addTemplate", Value::Null);
    s += &set("name", json!("orders"));
    s += &format!("{mcp}wait-for 5000 /modal != null\n{}", dump(&e, "b.json"));
    s += "advance 500\nkey escape\nwait 200\n";
    s += &dump(&e, "c.json");
    s += &format!("{mcp}wait-for 5000 /modal/guarded == true\nadvance 500\nkey left\nkey enter\nwait 200\n{}", dump(&e, "d.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["connections"]["form"], Value::Null, "the template form closed");
    assert!(a["agent"]["customize"]["form"].is_object());
    assert_eq!(a["modal"], Value::Null);
    let b = state(&e, "b.json");
    assert_eq!(b["modal"]["message"], "Discard the new template?");
    assert_eq!(b["modal"]["buttons"], json!(["Discard", "Cancel"]));
    assert_eq!(b["modal"]["default"], "Cancel");
    assert_eq!(b["agent"]["customize"]["form"], Value::Null, "nothing opened while asking");
    let c = state(&e, "c.json");
    assert_eq!(c["connections"]["form"]["rows"][0]["value"], "orders", "Cancel keeps the draft");
    assert_eq!(c["agent"]["customize"]["form"], Value::Null);
    let d = state(&e, "d.json");
    assert_eq!(d["connections"]["form"], Value::Null, "Discard closed it");
    assert!(d["agent"]["customize"]["form"].is_object(), "and opened the MCP form");
}

#[test]
fn a_second_escape_cancels_the_form_and_asks_when_it_changed() {
    let e = env();
    let mut s = format!("{REFRESH}{}", cmd("connections.addTemplate", Value::Null));
    s += "click-at /connections/form/rows/1/rect\nkey escape\n";
    s += &dump(&e, "a.json");
    s += "key escape\n";
    s += &dump(&e, "b.json");
    s += &cmd("connections.addTemplate", Value::Null);
    s += "click-at /connections/form/rows/1/rect\ntype Orders\nkey escape\nkey escape\nwait-for 5000 /modal != null\n";
    s += &dump(&e, "c.json");
    s += "advance 500\nkey left\nkey enter\nwait 200\n";
    s += &dump(&e, "d.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = form(&e, "a.json");
    assert_eq!(a["focus"], Value::Null, "the first Escape leaves the field");
    assert!(a.is_object(), "the form stays open");
    assert_eq!(form(&e, "b.json"), Value::Null, "the second cancels it (no changes, no question)");
    let c = state(&e, "c.json");
    assert_eq!(c["modal"]["message"], "Discard the new template?");
    assert_eq!(c["connections"]["form"]["rows"][1]["value"], "Orders");
    assert_eq!(form(&e, "d.json"), Value::Null, "Discard closed it");
}

/// The customize view's own dump (`/sidebarViews/<i>`) in the dump `name`.
fn custom_view(e: &Env, name: &str) -> Value {
    state(e, name)["sidebarViews"].as_array().unwrap().iter().find(|v| v["id"] == "workbench.view.agentCustomizations").map(|v| v["state"].clone()).expect("the view")
}

#[test]
fn an_environments_controls_do_not_overlap_in_a_narrow_side_bar() {
    let e = env();
    let mut s = format!("{REFRESH}{}", cmd("connections.addTemplate", Value::Null));
    s += &set("env.add", json!("stage"));
    s += &set("env.add", json!("prod"));
    // the side bar starts at x 60, 248 wide; its sash is 4 px right of it
    let mut cur = 248.0;
    let widths = [170.0, 200.0, 240.0, 320.0];
    for w in widths {
        s += &format!("drag {} 400 {} 400\n", 60.0 + cur + 4.0, 60.0 + w + 4.0);
        cur = w;
        s += &dump(&e, &format!("w{w}.json"));
    }
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    for w in widths {
        let name = format!("w{w}.json");
        let side = rect(&state(&e, &name)["layout"]["sidebar"]);
        assert!((side[2] - w).abs() < 1.0, "the side bar is {w} wide: {side:?}");
        for i in 0..2 {
            let ids: Vec<String> = ["name", "protected", "reads", "base_url", "up", "down", "remove"].iter().map(|p| format!("env.{i}.{p}")).collect();
            let rects: Vec<(String, [f64; 4])> = ids.iter().map(|id| (id.clone(), rect(&row(&e, &name, id)["rect"]))).collect();
            for (a, ra) in &rects {
                assert!(ra[0] >= side[0] - 0.5 && ra[0] + ra[2] <= side[0] + side[2] + 0.5, "{a} inside the side bar at {w}: {ra:?} {side:?}");
                for (b, rb) in &rects {
                    let overlap = a != b && ra[0] < rb[0] + rb[2] && rb[0] < ra[0] + ra[2] && ra[1] < rb[1] + rb[3] && rb[1] < ra[1] + ra[3];
                    assert!(!overlap, "at {w}: {a} {ra:?} overlaps {b} {rb:?}");
                }
            }
        }
    }
}

#[test]
fn the_cancel_button_asks_when_the_draft_changed() {
    let e = env();
    let mut s = format!("{REFRESH}{}", cmd("connections.addTemplate", Value::Null));
    s += "click-at /connections/form/cancel\n";
    s += &dump(&e, "a.json");
    s += &cmd("connections.addTemplate", Value::Null);
    s += &set("name", json!("orders"));
    s += "click-at /connections/form/cancel\nwait-for 5000 /modal != null\n";
    s += &dump(&e, "b.json");
    s += "advance 500\nkey escape\nwait 200\n";
    s += &dump(&e, "c.json");
    // the keyboard: Cancel focused, Enter
    s += "click-at /connections/form/rows/0/rect\nkey shift+tab\nkey enter\nwait-for 5000 /modal/guarded == true\nadvance 500\nkey left\nkey enter\nwait 200\n";
    s += &dump(&e, "d.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(form(&e, "a.json"), Value::Null, "no changes: closed at once");
    assert_eq!(state(&e, "a.json")["modal"], Value::Null);
    let b = state(&e, "b.json");
    assert_eq!(b["modal"]["message"], "Discard the new template?");
    assert!(b["connections"]["form"].is_object(), "open while asking");
    assert_eq!(row(&e, "c.json", "name")["value"], "orders", "Cancel in the question keeps it");
    assert_eq!(form(&e, "d.json"), Value::Null, "Discard closed it");
}

#[test]
fn up_and_down_stay_in_the_form() {
    let e = env();
    let mut second = catalogs_template("http://127.0.0.1:9");
    second.name = "catalogs-b".into();
    seed(&e, &[catalogs_template("http://127.0.0.1:9"), second], &[]);
    let mut s = format!("{REFRESH}{}", cmd("connections.addTemplate", Value::Null));
    // the first template's row selected (the filter keeps the Connections rows in view)
    s += &cmd("agentCustomizations.filter", json!({"text": "catalogs"}));
    // (selected by command: the row's middle is its inline actions' place, Add Instance first)
    s += "wait-for 15000 /connections/tree/painted > 0\n";
    s += &cmd("connections.test.select", json!({"key": "t:catalogs"}));
    s += "settle\n";
    s += &dump(&e, "s.json");
    s += "click-at /connections/form/rows/0/rect\nkey down\nkey down\nkey up\n";
    s += &dump(&e, "a.json");
    // a switch row too
    s += "key tab tab tab\nkey down\n";
    s += &dump(&e, "b.json");
    // the check that the list does take Down once the form lets go (Escape leaves the field)
    s += "key escape\nkey down\n";
    s += &dump(&e, "c.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let selected = custom_view(&e, "s.json")["selected"].clone();
    assert_eq!(selected, "t:catalogs", "{}", custom_view(&e, "s.json"));
    assert_eq!(form(&e, "a.json")["focus"], "name");
    assert_eq!(custom_view(&e, "a.json")["selected"], selected, "the list selection did not move");
    assert_eq!(form(&e, "b.json")["focus"], "has_projects");
    assert_eq!(custom_view(&e, "b.json")["selected"], selected);
    assert_ne!(custom_view(&e, "c.json")["selected"], selected, "outside the form Down moves the list");
}
