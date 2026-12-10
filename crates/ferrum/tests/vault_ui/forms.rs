use crate::vault_env::*;
use ferrum_vault::fake_http::{FakeServer, Script};
use serde_json::{Value, json};

fn set(field: &str, value: Value) -> String {
    cmd("vault.form.set", json!({"field": field, "value": value}))
}

/// The form's row `id` in the dump `name` (null when it is not shown).
fn row(e: &Env, name: &str, id: &str) -> Value {
    let st = state(e, name);
    st["vault"]["form"]["rows"].as_array().and_then(|r| r.iter().find(|r| r["id"] == id).cloned()).unwrap_or(Value::Null)
}

const SAVED: &str = "wait-for 15000 /vault/form == null\n";

#[test]
fn a_template_is_added_through_the_forms_commands() {
    let e = env();
    let server = FakeServer::start(Script::default()).expect("the fake server");
    let origin = server.origin();
    let mut s = format!("{REFRESH}{}", cmd("vault.addTemplate", Value::Null));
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
    s += &cmd("vault.form.save", Value::Null);
    s += &format!("wait-for 15000 /vault/counts/templates == 1\n{SAVED}wait 300\n{}", dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = &state(&e, "a.json")["vault"]["form"];
    assert_eq!(a["editing"], Value::Null, "a new template: {a}");
    assert_eq!(a["rows"][0]["id"], "name");
    let b = &state(&e, "b.json")["vault"];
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
    let mut s = format!("{REFRESH}{}", cmd("vault.addTemplate", Value::Null));
    s += &set("name", json!("orders"));
    s += &set("base_url", json!("http://example.com"));
    s += &cmd("vault.form.save", Value::Null);
    s += &format!("wait 300\n{}", dump(&e, "a.json"));
    s += &set("base_url", json!("https://orders.example"));
    s += &cmd("vault.form.save", Value::Null);
    s += &format!("wait 300\n{}", dump(&e, "b.json"));
    // a refused value of a field is its error too
    s += &set("limits.per_second", json!("many"));
    s += &dump(&e, "c.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = &state(&e, "a.json")["vault"];
    assert_eq!(a["form"]["error"][0], "base_url", "{}", a["form"]);
    assert!(a["form"]["error"][1].as_str().unwrap().contains("https"), "{}", a["form"]["error"]);
    assert_eq!(a["form"]["saving"], false);
    assert_eq!(a["counts"]["templates"], 0);
    let b = &state(&e, "b.json")["vault"];
    assert_eq!(b["form"]["error"], json!(["env.add", "Add at least one environment."]));
    assert_eq!(row(&e, "b.json", "base_url")["value"], "https://orders.example", "the draft is kept");
    let c = &state(&e, "c.json")["vault"];
    assert_eq!(c["form"]["error"][0], "limits.per_second");
    assert_eq!(row(&e, "c.json", "limits.per_second")["value"], "5", "the draft is unchanged");
    assert!(!vault_dir(&e).join("connections.json").exists() || connections_json(&e)["templates"].as_array().is_none_or(|t| t.is_empty()));
}

#[test]
fn plain_http_needs_the_deliberate_dialog() {
    let e = env();
    let mut s = format!("{REFRESH}{}", cmd("vault.addTemplate", Value::Null));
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
    // Only the test-only wrapper lets the arguments answer the question
    s += &cmd("vault.test.confirmed", json!({"command": "vault.form.set", "args": {"field": "allow_http", "value": true, "confirmed": true}}));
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
    // Unlock first: saving a template changes the sealed copy, which needs the vault open
    //.
    let mut s = format!("{REFRESH}{}{}", unlock(), cmd("vault.edit", json!({"key": "t:catalogs"})));
    s += &dump(&e, "a.json");
    s += &set("name", json!("other"));
    s += &set("description", json!("Catalog services, edited"));
    s += &dump(&e, "b.json");
    s += &cmd("vault.form.save", Value::Null);
    s += &format!("{SAVED}{}", dump(&e, "c.json"));
    s += &cmd("vault.openNotes", json!({"key": "t:catalogs"}));
    s += &dump(&e, "d.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = &state(&e, "a.json")["vault"]["form"];
    assert_eq!(a["editing"], "catalogs");
    let name = row(&e, "a.json", "name");
    assert_eq!((name["value"].as_str(), name["readOnly"].as_bool()), (Some("catalogs"), Some(true)));
    assert_eq!(row(&e, "a.json", "auth.username")["value"], "public_key", "field names, not values");
    let b = &state(&e, "b.json")["vault"]["form"];
    assert_eq!(b["error"], json!(["name", "Use Rename... to rename a template."]));
    assert_eq!(row(&e, "b.json", "name")["value"], "catalogs");
    assert_eq!(state(&e, "c.json")["vault"]["form"], Value::Null);
    let j = connections_json(&e);
    let t = &j["templates"][0];
    assert_eq!(t["name"], "catalogs");
    assert_eq!(t["description"], "Catalog services, edited");
    assert_eq!(t["x_future"], 1, "the unknown field survived: {t}");
    let d = &state(&e, "d.json")["vault"]["form"];
    assert_eq!((d["editing"].as_str(), d["focus"].as_str()), (Some("catalogs"), Some("notes")));
}

#[test]
fn plain_http_as_text_needs_the_dialog_too() {
    let e = env();
    let mut s = format!("{REFRESH}{}", cmd("vault.addTemplate", Value::Null));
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
    let mut s = format!("{REFRESH}{}", cmd("vault.addTemplate", Value::Null));
    s += &set("more", json!(true));
    s += &set("allow_http", json!(true));
    s += "wait-for 5000 /modal/message == \"Allow plain HTTP for this template?\"\n";
    // the form is cancelled and a new one opened while the dialog is up
    s += &cmd("vault.form.cancel", Value::Null);
    s += &cmd("vault.addTemplate", Value::Null);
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
    let add = cmd("vault.addTemplate", Value::Null);
    let edit = cmd("vault.edit", json!({"key": "t:catalogs"}));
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
    assert_eq!(a["vault"]["form"]["editing"], "catalogs");
    let b = state(&e, "b.json");
    assert_eq!(b["modal"]["message"], "Discard changes to catalogs?");
    assert_eq!(b["modal"]["buttons"], json!(["Discard", "Cancel"]));
    assert_eq!(b["modal"]["default"], "Cancel");
    assert_eq!(b["vault"]["form"]["editing"], "catalogs", "nothing replaced while asking");
    let c = state(&e, "c.json");
    assert_eq!(c["vault"]["form"]["editing"], "catalogs", "Cancel keeps the changes");
    assert_eq!(row(&e, "c.json", "description")["value"], "changed");
    let d = state(&e, "d.json");
    assert_eq!(d["modal"], Value::Null);
    assert_eq!(d["vault"]["form"]["editing"], Value::Null, "Discard opened the new form");
    assert_eq!(state(&e, "e.json")["modal"]["message"], "Discard the new template?");
}

#[test]
fn save_before_the_first_snapshot_says_it_is_loading() {
    let e = env();
    let s = format!("{}{}{}", cmd("vault.addTemplate", Value::Null), cmd("vault.form.save", Value::Null), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let f = &state(&e, "a.json")["vault"]["form"];
    assert_eq!(f["error"], json!(["save", "Loading connections..."]), "{f}");
    assert_eq!(f["saving"], false);
}

// ------------------------------------------------------------------ painting and input

/// The form's dump `name` (`/vault/form`).
fn form(e: &Env, name: &str) -> Value {
    state(e, name)["vault"]["form"].clone()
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
    let mut s = format!("{REFRESH}{}", cmd("vault.addTemplate", Value::Null));
    s += &format!("dump-painted {}\n", e.root.join("p.json").display());
    s += &dump(&e, "a.json");
    s += "click-at /vault/form/rows/0/rect\ntype orders\nkey tab\ntype Orders API\nkey tab\ntext https://orders.example/api\n";
    s += &dump(&e, "b.json");
    // the Add environment row (rows: name, description, base URL, projects, env.add)
    s += "click-at /vault/form/rows/4/rect\ntype prod\nkey enter\n";
    s += &dump(&e, "c.json");
    s += "click-at /vault/form/save\n";
    s += &format!("wait-for 15000 /vault/counts/templates == 1\n{SAVED}{}", dump(&e, "d.json"));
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
    assert_eq!(state(&e, "d.json")["vault"]["counts"]["templates"], 1);
    let j = connections_json(&e);
    let t = &j["templates"][0];
    assert_eq!((t["name"].as_str(), t["description"].as_str(), t["base_url"].as_str()), (Some("orders"), Some("Orders API"), Some("https://orders.example/api")));
    assert_eq!(t["environments"][0]["name"], "prod");
}

#[test]
fn tab_walks_every_row_then_the_buttons() {
    let e = env();
    let mut s = format!("{REFRESH}{}", cmd("vault.addTemplate", Value::Null));
    s += "click-at /vault/form/rows/0/rect\n";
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
    let mut s = format!("{REFRESH}{}", cmd("vault.addTemplate", Value::Null));
    s += "click-at /vault/form/rows/0/rect\n";
    s += &dump(&e, "a.json");
    s += "key tab tab tab\nkey space\n";
    s += &dump(&e, "b.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let rows = new_rows(&e, "a.json");
    let to_delete = rows.iter().position(|r| r == "methods.DELETE").unwrap() - rows.iter().position(|r| r == "has_projects").unwrap();
    assert_eq!(form(&e, "b.json")["focus"], "has_projects");
    assert_eq!(row(&e, "b.json", "has_projects")["value"], "false", "Space turned the switch off");
    let mut s = format!("{REFRESH}{}", cmd("vault.addTemplate", Value::Null));
    s += "click-at /vault/form/rows/0/rect\nkey tab tab tab\n";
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
    let mut s = format!("{REFRESH}{}", cmd("vault.addTemplate", Value::Null));
    s += "click-at /vault/form/rows/0/rect\ntype Ferrum\nclick-at /vault/form/save\n";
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
    let mut s = format!("{REFRESH}{}", cmd("vault.addTemplate", Value::Null));
    s += "click-at /vault/form/rows/0/rect\n";
    s += &dump(&e, "a.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let to_notes = new_rows(&e, "a.json").iter().position(|r| r == "notes").unwrap();
    let mut s = format!("{REFRESH}{}", cmd("vault.addTemplate", Value::Null));
    s += "click-at /vault/form/rows/0/rect\n";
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
    s += &cmd("vault.addTemplate", Value::Null);
    s += &dump(&e, "b.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert!(a["agent"]["customize"]["form"].is_object(), "the MCP form is open: {}", a["agent"]["customize"]["form"]);
    let b = state(&e, "b.json");
    assert_eq!(b["agent"]["customize"]["form"], Value::Null, "the MCP form closed");
    assert!(b["vault"]["form"].is_object());
}

#[test]
fn opening_the_mcp_form_closes_the_template_form() {
    let e = env();
    let mcp = cmd("workbench.mcp.addConfiguration", json!({"paste": "npx -y some-mcp-server"}));
    // unchanged: closed without a question
    let mut s = format!("{REFRESH}{}{mcp}", cmd("vault.addTemplate", Value::Null));
    s += &dump(&e, "a.json");
    // asked first; Cancel keeps it, Discard closes it and opens the MCP form
    s += &cmd("vault.addTemplate", Value::Null);
    s += &set("name", json!("orders"));
    s += &format!("{mcp}wait-for 5000 /modal != null\n{}", dump(&e, "b.json"));
    s += "advance 500\nkey escape\nwait 200\n";
    s += &dump(&e, "c.json");
    s += &format!("{mcp}wait-for 5000 /modal/guarded == true\nadvance 500\nkey left\nkey enter\nwait 200\n{}", dump(&e, "d.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["form"], Value::Null, "the template form closed");
    assert!(a["agent"]["customize"]["form"].is_object());
    assert_eq!(a["modal"], Value::Null);
    let b = state(&e, "b.json");
    assert_eq!(b["modal"]["message"], "Discard the new template?");
    assert_eq!(b["modal"]["buttons"], json!(["Discard", "Cancel"]));
    assert_eq!(b["modal"]["default"], "Cancel");
    assert_eq!(b["agent"]["customize"]["form"], Value::Null, "nothing opened while asking");
    let c = state(&e, "c.json");
    assert_eq!(c["vault"]["form"]["rows"][0]["value"], "orders", "Cancel keeps the draft");
    assert_eq!(c["agent"]["customize"]["form"], Value::Null);
    let d = state(&e, "d.json");
    assert_eq!(d["vault"]["form"], Value::Null, "Discard closed it");
    assert!(d["agent"]["customize"]["form"].is_object(), "and opened the MCP form");
}

#[test]
fn a_second_escape_cancels_the_form_and_asks_when_it_changed() {
    let e = env();
    let mut s = format!("{REFRESH}{}", cmd("vault.addTemplate", Value::Null));
    s += "click-at /vault/form/rows/1/rect\nkey escape\n";
    s += &dump(&e, "a.json");
    s += "key escape\n";
    s += &dump(&e, "b.json");
    s += &cmd("vault.addTemplate", Value::Null);
    s += "click-at /vault/form/rows/1/rect\ntype Orders\nkey escape\nkey escape\nwait-for 5000 /modal != null\n";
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
    assert_eq!(c["vault"]["form"]["rows"][1]["value"], "Orders");
    assert_eq!(form(&e, "d.json"), Value::Null, "Discard closed it");
}

/// The customize view's own dump (`/sidebarViews/<i>`) in the dump `name`.
fn custom_view(e: &Env, name: &str) -> Value {
    state(e, name)["sidebarViews"].as_array().unwrap().iter().find(|v| v["id"] == "workbench.view.vault").map(|v| v["state"].clone()).expect("the view")
}

#[test]
fn an_environments_controls_do_not_overlap_in_a_narrow_side_bar() {
    let e = env();
    let mut s = format!("{REFRESH}{}", cmd("vault.addTemplate", Value::Null));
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
    let mut s = format!("{REFRESH}{}", cmd("vault.addTemplate", Value::Null));
    s += "click-at /vault/form/cancel\n";
    s += &dump(&e, "a.json");
    s += &cmd("vault.addTemplate", Value::Null);
    s += &set("name", json!("orders"));
    s += "click-at /vault/form/cancel\nwait-for 5000 /modal != null\n";
    s += &dump(&e, "b.json");
    s += "advance 500\nkey escape\nwait 200\n";
    s += &dump(&e, "c.json");
    // the keyboard: Cancel focused, Enter
    s += "click-at /vault/form/rows/0/rect\nkey shift+tab\nkey enter\nwait-for 5000 /modal/guarded == true\nadvance 500\nkey left\nkey enter\nwait 200\n";
    s += &dump(&e, "d.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(form(&e, "a.json"), Value::Null, "no changes: closed at once");
    assert_eq!(state(&e, "a.json")["modal"], Value::Null);
    let b = state(&e, "b.json");
    assert_eq!(b["modal"]["message"], "Discard the new template?");
    assert!(b["vault"]["form"].is_object(), "open while asking");
    assert_eq!(row(&e, "c.json", "name")["value"], "orders", "Cancel in the question keeps it");
    assert_eq!(form(&e, "d.json"), Value::Null, "Discard closed it");
}

#[test]
fn up_and_down_stay_in_the_form() {
    let e = env();
    let mut second = catalogs_template("http://127.0.0.1:9");
    second.name = "catalogs-b".into();
    seed(&e, &[catalogs_template("http://127.0.0.1:9"), second], &[]);
    let mut s = format!("{REFRESH}{}", cmd("vault.addTemplate", Value::Null));
    // the first template's row selected (the filter keeps the Vault rows in view)
    s += &cmd("vault.filter", json!({"text": "catalogs"}));
    // (selected by command: the row's middle is its inline actions' place, Add Instance first)
    s += "wait-for 15000 /vault/tree/painted > 0\n";
    s += &cmd("vault.test.select", json!({"key": "t:catalogs"}));
    s += "settle\n";
    s += &dump(&e, "s.json");
    s += "click-at /vault/form/rows/0/rect\nkey down\nkey down\nkey up\n";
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

// ------------------------------------------------------------------ the OpenAPI row, the CA digest

/// A two-operation OpenAPI 3 document in JSON.
const DOC: &str = r#"{"openapi":"3.0.3","info":{"title":"Orders","version":"1"},"paths":{"/a":{"get":{"summary":"List a","responses":{"200":{"description":"ok"}}}},"/b":{"post":{"summary":"Make b","responses":{"201":{"description":"made"}}}}}}"#;

/// The edit form of `catalogs`, the vault open.
fn edit_catalogs() -> String {
    format!("{REFRESH}{}{}settle\n", unlock(), cmd("vault.edit", json!({"key": "t:catalogs"})))
}

/// `command` run under the test-only wrapper (its arguments skip the dialogs).
fn confirmed(command: &str, args: Value) -> String {
    cmd("vault.test.confirmed", json!({"command": command, "args": args}))
}

/// Waits for the OpenAPI document's read (started by the line before) to end.
const READ: &str = "wait-for 15000 /vault/form/doc/busy == false\nsettle\n";

/// The ids of the form's rows in the dump `name`.
fn ids(e: &Env, name: &str) -> Vec<String> {
    form(e, name)["rows"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap().to_string()).collect()
}

/// The index of row `id` in the dump `name`.
fn index(e: &Env, name: &str, id: &str) -> usize {
    ids(e, name).iter().position(|i| i == id).unwrap_or_else(|| panic!("no row {id}"))
}

/// The script lines that bring row `id` of the edit form into view: Description clicked,
/// then Tab to `id` (the form scrolls to its focus). `name`: a dump of that form.
fn focus_row(e: &Env, name: &str, id: &str) -> String {
    let stops: Vec<String> = form(e, name)["rows"].as_array().unwrap().iter().filter(|r| r["readOnly"] == false).map(|r| r["id"].as_str().unwrap().to_string()).collect();
    let from = stops.iter().position(|s| s == "description").unwrap();
    let to = stops.iter().position(|s| s == id).unwrap_or_else(|| panic!("{id} is not a stop"));
    format!("click-at /vault/form/rows/1/rect\n{}settle\n", "key tab\n".repeat(to - from))
}

/// The vault's sealed copy (opened with the library after the run; outside Windows).
#[cfg(not(windows))]
fn sealed_copy(e: &Env) -> ferrum_vault::seal::Sealed {
    use ferrum_vault::secret::SecretValue;
    use ferrum_vault::store::VaultDir;
    use ferrum_vault::vault_file::{Unlock, VaultFile};
    let dir = VaultDir::open(&e.cfg, &ferrum_vault::keystore::MemoryKeyStore::new()).expect("the vault directory");
    let pass = SecretValue::from_str_copy(PASS);
    VaultFile::open(dir.root(), Unlock::Passphrase(&pass)).expect("open the vault").sealed().cloned().expect("a copy")
}

#[test]
fn the_openapi_row_follows_the_notes() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[]);
    let open = format!("{REFRESH}{}settle\n", cmd("vault.edit", json!({"key": "t:catalogs"})));
    let (code, out) = run(&e, &format!("{open}{}", dump(&e, "z.json")));
    assert_eq!(code, 0, "{out}");
    // (the row is far down the form: Tab brings its first button into view)
    let mut s = format!("{open}{}", focus_row(&e, "z.json", "openapi.file"));
    s += &dump(&e, "a.json");
    s += &format!("dump-painted {}\n", e.root.join("p.json").display());
    s += &cmd("vault.addTemplate", Value::Null);
    s += &dump(&e, "b.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let got = ids(&e, "a.json");
    let at = got.iter().position(|i| i == "notes").unwrap();
    assert_eq!(&got[at..at + 7], ["notes", "openapi", "openapi.file", "openapi.url", "openapi.refresh", "openapi.remove", "more"]);
    let doc = row(&e, "a.json", "openapi");
    assert_eq!((doc["label"].as_str(), doc["value"].as_str(), doc["readOnly"].as_bool()), (Some("OpenAPI document"), Some("none"), Some(true)));
    let labels: Vec<(String, bool)> = got[at + 2..at + 6].iter().map(|i| {
        let r = row(&e, "a.json", i);
        (r["label"].as_str().unwrap().to_string(), r["readOnly"].as_bool().unwrap())
    }).collect();
    assert_eq!(labels, [("Choose File...".to_string(), false), ("From URL...".to_string(), false), ("Refresh".to_string(), true), ("Remove".to_string(), true)], "no document: nothing to refresh or remove");
    let painted: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(e.root.join("p.json")).unwrap()).unwrap();
    for t in ["OpenAPI document", "Choose File...", "From URL..."] {
        assert!(painted.iter().any(|p| p["text"] == t), "{t} is painted");
    }
    // the buttons sit under the row, each inside the side bar, none over another
    let rects: Vec<[f64; 4]> = got[at + 2..at + 6].iter().map(|i| rect(&row(&e, "a.json", i)["rect"])).collect();
    let notes = rect(&row(&e, "a.json", "notes")["rect"]);
    for (k, a) in rects.iter().enumerate() {
        assert!(a[1] > notes[1] + notes[3] - 0.5, "under the notes: {a:?}");
        for b in &rects[k + 1..] {
            assert!(!(a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]), "{a:?} overlaps {b:?}");
        }
    }
    // a new template has no document yet (nothing to attach it to before the first Save)
    assert!(!ids(&e, "b.json").iter().any(|i| i.starts_with("openapi")), "{:?}", ids(&e, "b.json"));
}

#[test]
fn choose_file_attaches_and_shows_the_count() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[]);
    let file = e.root.join("orders-api.json");
    std::fs::write(&file, DOC).unwrap();
    let (code, out) = run(&e, &format!("{}{}", edit_catalogs(), dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let i = index(&e, "a.json", "openapi.file");
    // the button opens the system dialog; its answer goes to the service as a path
    let mut s = edit_catalogs();
    s += &focus_row(&e, "a.json", "openapi.file");
    s += &format!("click-at /vault/form/rows/{i}/rect\nwait-for 5000 /dialog/purpose != null\n");
    s += &dump(&e, "b.json");
    s += &format!("dialog pick {}\n{READ}", file.display());
    s += &dump(&e, "c.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert_eq!(b["dialog"]["purpose"], "openApiDocument", "{}", b["dialog"]);
    let value = row(&e, "c.json", "openapi")["value"].as_str().unwrap().to_string();
    assert!(value.starts_with("orders-api.json \u{b7} 2 operations \u{b7} fetched 20"), "{value}");
    assert!(!value.contains(e.root.to_str().unwrap()), "the file's name, not its folder: {value}");
    assert_eq!(form(&e, "c.json")["error"], Value::Null);
    assert_eq!(row(&e, "c.json", "openapi.refresh")["readOnly"], false);
    assert_eq!(row(&e, "c.json", "openapi.remove")["readOnly"], false);
    let j = connections_json(&e);
    assert_eq!(j["templates"][0]["openapi"]["operations"], 2, "{}", j["templates"][0]);
    assert!(vault_dir(&e).join("openapi").join("catalogs.json").exists());
}

#[test]
fn saving_the_form_keeps_the_attached_document() {
    // The form opened before the attach; Save must not clear it
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[]);
    let file = e.root.join("api.json");
    std::fs::write(&file, DOC).unwrap();
    let mut s = edit_catalogs();
    s += &confirmed("vault.openApi.chooseFile", json!({"template": "catalogs", "path": file.display().to_string()}));
    s += READ;
    s += &set("description", json!("Catalog services, edited"));
    s += &cmd("vault.form.save", Value::Null);
    s += SAVED;
    // a second edit and Save: still there
    s += &cmd("vault.edit", json!({"key": "t:catalogs"}));
    s += &set("description", json!("Edited twice"));
    s += &cmd("vault.form.save", Value::Null);
    s += SAVED;
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let j = connections_json(&e);
    let t = &j["templates"][0];
    assert_eq!(t["description"], "Edited twice");
    assert_eq!(t["openapi"]["operations"], 2, "the document is still attached: {t}");
    let sha = t["openapi"]["sha256"].as_str().expect("its digest").to_string();
    #[cfg(not(windows))]
    {
        let copy = sealed_copy(&e);
        assert_eq!(copy.templates["catalogs"].openapi.as_ref().and_then(|o| o.sha256.clone()).as_deref(), Some(sha.as_str()), "the copy keeps its digest");
    }
    let _ = sha;
}

#[test]
fn from_url_offers_keys_only_under_the_base() {
    let e = env();
    // the stage instance's Basic pair (pk-orders-1:sk-orders-1) is what the fake wants there
    let mut script = Script::default();
    script.keys.insert("catalog/stage".into(), "Basic cGstb3JkZXJzLTE6c2stb3JkZXJzLTE=".into());
    let server = FakeServer::start(script).expect("the fake server");
    let origin = server.origin();
    seed(&e, &[catalogs_template(&origin)], &[("catalogs/catalog/stage", &[("public_key", "pk-orders-1"), ("secret_key", "sk-orders-1")])]);
    let (code, out) = run(&e, &format!("{}{}", edit_catalogs(), dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let i = index(&e, "a.json", "openapi.url");
    let under = format!("{origin}/p/catalog/stage/openapi.json");
    let other = format!("{origin}/openapi.json");
    let mut s = edit_catalogs();
    s += &focus_row(&e, "a.json", "openapi.url");
    s += &format!("click-at /vault/form/rows/{i}/rect\nwait-for 5000 /quickInput/mode == \"prompt\"\ntext {under}\nkey enter\nwait-for 5000 /dropdown != null\nsettle\n");
    s += &dump(&e, "b.json");
    // Use the keys of the stage instance
    s += &format!("key down\nkey enter\n{READ}");
    s += &dump(&e, "c.json");
    // a URL outside every base: no question, no key
    // (the keyboard this time: the button keeps the focus, Enter presses it)
    s += &format!("key enter\nwait-for 5000 /quickInput/mode == \"prompt\"\ntext {other}\nkey enter\nwait 100\n");
    s += &dump(&e, "d.json");
    s += READ;
    s += &dump(&e, "f.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    let d = &b["dropdown"];
    let labels: Vec<&str> = d["rows"].as_array().unwrap().iter().map(|r| r["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["Without keys", "Use the keys of catalogs/catalog/stage"], "{d}");
    assert_eq!(rect(&d["anchor"]), rect(&row(&e, "b.json", "openapi.url")["rect"]), "the pick opens at the button");
    assert!(form(&e, "c.json")["error"].is_null(), "{}", form(&e, "c.json"));
    assert!(row(&e, "c.json", "openapi")["value"].as_str().unwrap().contains("2 operations"));
    assert_eq!(state(&e, "d.json")["dropdown"], Value::Null, "nothing to choose outside the base");
    assert!(row(&e, "f.json", "openapi")["value"].as_str().unwrap().starts_with(&format!("{other} \u{b7} 2 operations")), "{}", row(&e, "f.json", "openapi"));
    let got = server.requests();
    let keyed: Vec<_> = got.iter().filter(|r| r.target == "/p/catalog/stage/openapi.json").collect();
    assert_eq!(keyed.len(), 1, "{got:?}");
    assert_eq!(keyed[0].header("authorization"), Some("Basic cGstb3JkZXJzLTE6c2stb3JkZXJzLTE="), "the keys went under the base");
    let plain: Vec<_> = got.iter().filter(|r| r.target == "/openapi.json").collect();
    assert_eq!(plain.len(), 1, "{got:?}");
    assert!(plain[0].header("authorization").is_none(), "no key outside the base");
}

#[test]
fn a_yaml_document_shows_the_reason() {
    let e = env();
    let server = FakeServer::start(Script::default()).expect("the fake server");
    let origin = server.origin();
    seed(&e, &[catalogs_template(&origin)], &[]);
    let mut s = edit_catalogs();
    s += &confirmed("vault.openApi.fromUrl", json!({"template": "catalogs", "url": format!("{origin}/openapi.yaml"), "keys": null}));
    s += READ;
    s += &dump(&e, "a.json");
    // a document with long descriptions: attached, and what was cut is said on the row
    s += &confirmed("vault.openApi.fromUrl", json!({"template": "catalogs", "url": format!("{origin}/openapi.json?desc=900"), "keys": null}));
    s += READ;
    s += &dump(&e, "b.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = form(&e, "a.json");
    assert_eq!(a["error"][0], "openapi", "{a}");
    assert!(a["error"][1].as_str().unwrap().contains("JSON"), "the reducer's reason: {}", a["error"]);
    assert_eq!(row(&e, "a.json", "openapi")["value"], "none");
    let b = row(&e, "b.json", "openapi");
    assert!(b["value"].as_str().unwrap().contains("2 operations"), "{b}");
    assert!(b["hint"].as_str().unwrap().contains("descriptions were cut"), "the cut note: {b}");
    assert_eq!(form(&e, "b.json")["error"], Value::Null, "a later attach clears the refusal");
}

#[test]
fn remove_clears_the_row() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[]);
    let file = e.root.join("api.json");
    std::fs::write(&file, DOC).unwrap();
    let mut s = edit_catalogs();
    s += &confirmed("vault.openApi.chooseFile", json!({"template": "catalogs", "path": file.display().to_string()}));
    s += READ;
    s += &dump(&e, "a.json");
    s += &cmd("vault.openApi.remove", json!({"template": "catalogs"}));
    s += "wait-for 15000 /vault/form/doc/operations == null\nsettle\n";
    s += &dump(&e, "b.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert!(row(&e, "a.json", "openapi")["value"].as_str().unwrap().contains("2 operations"));
    assert_eq!(row(&e, "b.json", "openapi")["value"], "none");
    assert_eq!(row(&e, "b.json", "openapi.remove")["readOnly"], true);
    assert_eq!(connections_json(&e)["templates"][0]["openapi"], Value::Null);
    assert!(!vault_dir(&e).join("openapi").join("catalogs.json").exists());
}

#[test]
fn a_bound_key_never_attaches_a_document() {
    // Only the user starts an attach; a key bound with arguments gets the
    // same dialogs as the button (the arguments skip them only under the test-only wrapper)
    let e = env();
    let server = FakeServer::start(Script::default()).expect("the fake server");
    let origin = server.origin();
    seed(&e, &[catalogs_template(&origin)], &[("catalogs/catalog/stage", &[("public_key", "pk-orders-1"), ("secret_key", "sk-orders-1")])]);
    let file = e.root.join("api.json");
    std::fs::write(&file, DOC).unwrap();
    let b = json!([
        {"key": "ctrl+alt+k", "command": "vault.openApi.fromUrl", "args": {"template": "catalogs", "url": format!("{origin}/p/catalog/stage/openapi.json"), "keys": "catalogs/catalog/stage"}},
        {"key": "ctrl+alt+j", "command": "vault.openApi.chooseFile", "args": {"template": "catalogs", "path": file.display().to_string()}}
    ]);
    std::fs::write(e.cfg.join("keybindings.json"), serde_json::to_string(&b).unwrap()).unwrap();
    let mut s = edit_catalogs();
    s += "key ctrl+alt+k\nwait 300\nsettle\n";
    s += &dump(&e, "a.json");
    s += "key escape\nsettle\nkey ctrl+alt+j\nwait 300\nsettle\n";
    s += &dump(&e, "b.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["quickInput"]["mode"], "prompt", "the URL is asked: {}", a["quickInput"]);
    assert_eq!(a["quickInput"]["text"], "", "and not filled in from the binding");
    assert_eq!(state(&e, "b.json")["dialog"]["purpose"], "openApiDocument", "the file is chosen in the dialog");
    assert!(server.requests().is_empty(), "nothing was fetched");
    assert_eq!(connections_json(&e)["templates"][0]["openapi"], Value::Null);
}

#[test]
fn the_ca_row_shows_the_files_digest() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[]);
    let ca = e.root.join("ca.pem");
    std::fs::write(&ca, "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n").unwrap();
    let digest = ferrum_vault::seal::ca_digest(&ca).unwrap();
    let mut s = format!("{REFRESH}{}", cmd("vault.edit", json!({"key": "t:catalogs"})));
    s += &set("more", json!(true));
    s += &set("ca_file", json!(ca.display().to_string()));
    s += "wait-for 15000 /vault/form/ca/state == \"digest\"\nsettle\n";
    s += &dump(&e, "a.json");
    s += &set("ca_file", json!(e.root.join("missing.pem").display().to_string()));
    s += "wait-for 15000 /vault/form/ca/state == \"unreadable\"\nsettle\n";
    s += &dump(&e, "b.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = row(&e, "a.json", "ca_file");
    assert!(a["hint"].as_str().unwrap().contains(&format!("SHA-256 {}", &digest[..16])), "{a}");
    assert!(!a["hint"].as_str().unwrap().contains(&digest[16..]), "the short form: {a}");
    let b = row(&e, "b.json", "ca_file");
    assert!(b["hint"].as_str().unwrap().contains("cannot be read"), "{b}");
}

#[test]
fn a_ca_file_replaced_after_it_was_shown_is_not_sealed() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[]);
    let ca = e.root.join("ca.pem");
    let (a_text, b_text) = ("-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n", "-----BEGIN CERTIFICATE-----\nBBBB\n-----END CERTIFICATE-----\n");
    std::fs::write(&ca, a_text).unwrap();
    let a = ferrum_vault::seal::ca_digest(&ca).unwrap();
    let mut s = edit_catalogs();
    s += &set("more", json!(true));
    s += &set("ca_file", json!(ca.display().to_string()));
    s += "wait-for 15000 /vault/form/ca/state == \"digest\"\nsettle\n";
    s += &dump(&e, "a.json");
    // another program replaces the file after the form showed it
    s += &format!("write-file {} {}\n", ca.display(), b_text.replace('\n', "\\n"));
    s += &cmd("vault.form.save", Value::Null);
    s += "wait-for 15000 /vault/form/saving == false\nwait-for 15000 /vault/form/ca/state == \"digest\"\nsettle\n";
    s += &dump(&e, "b.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    std::fs::write(e.root.join("b.pem"), b_text).unwrap();
    let b = ferrum_vault::seal::ca_digest(&e.root.join("b.pem")).unwrap();
    assert_ne!(a, b);
    assert!(row(&e, "a.json", "ca_file")["hint"].as_str().unwrap().contains(&a[..16]));
    let f = form(&e, "b.json");
    assert_eq!(f["error"][1], "The CA file changed since the form showed it. Check it and save again.", "{f}");
    assert!(row(&e, "b.json", "ca_file")["hint"].as_str().unwrap().contains(&b[..16]), "the digest was read again: {}", row(&e, "b.json", "ca_file"));
    assert_eq!(connections_json(&e)["templates"][0]["ca_file"], Value::Null, "nothing saved");
    #[cfg(not(windows))]
    assert!(sealed_copy(&e).ca.is_empty(), "the copy's ca is unchanged");
}

#[test]
fn a_ca_file_that_no_longer_matches_the_sealed_digest_is_said() {
    // The sealed digest, and plainly when the file on disk differs
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[]);
    let ca = e.root.join("ca.pem");
    std::fs::write(&ca, "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n").unwrap();
    let a = ferrum_vault::seal::ca_digest(&ca).unwrap();
    let mut s = edit_catalogs();
    s += &set("more", json!(true));
    s += &set("ca_file", json!(ca.display().to_string()));
    s += "wait-for 15000 /vault/form/ca/state == \"digest\"\n";
    s += &cmd("vault.form.save", Value::Null);
    s += SAVED;
    s += &cmd("vault.edit", json!({"key": "t:catalogs"}));
    s += &set("more", json!(true));
    s += "wait-for 15000 /vault/form/ca/state == \"digest\"\nsettle\n";
    s += &dump(&e, "a.json");
    s += &format!("write-file {} {}\n", ca.display(), "-----BEGIN CERTIFICATE-----\\nBBBB\\n-----END CERTIFICATE-----\\n");
    s += &cmd("vault.form.cancel", Value::Null);
    s += REFRESH;
    s += &cmd("vault.edit", json!({"key": "t:catalogs"}));
    s += &set("more", json!(true));
    s += "wait-for 15000 /vault/form/ca/state == \"digest\"\nsettle\n";
    s += &dump(&e, "b.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let ha = row(&e, "a.json", "ca_file")["hint"].as_str().unwrap().to_string();
    assert!(ha.contains(&a[..16]) && !ha.contains("no longer matches"), "{ha}");
    let hb = row(&e, "b.json", "ca_file")["hint"].as_str().unwrap().to_string();
    assert!(hb.contains("no longer matches the sealed digest"), "{hb}");
    assert!(hb.contains(&format!("sealed: SHA-256 {}", &a[..16])), "the sealed digest is shown: {hb}");
}


const DOC_ONE: &str = r#"{"openapi":"3.0.3","info":{"title":"Orders","version":"2"},"paths":{"/a":{"get":{"summary":"List a","responses":{"200":{"description":"ok"}}}}}}"#;

/// A document attached from `file` through the test-only wrapper; then the form's dump `name`.
fn attached_from(e: &Env, file: &std::path::Path, name: &str) {
    let mut s = edit_catalogs();
    s += &confirmed("vault.openApi.chooseFile", json!({"template": "catalogs", "path": file.display().to_string()}));
    s += READ;
    s += &dump(e, name);
    let (code, out) = run(e, &s);
    assert_eq!(code, 0, "{out}");
    assert!(row(e, name, "openapi")["value"].as_str().unwrap().contains("2 operations"));
}

/// Waits for a modal, then presses its first button (focus moved to it: the default is Cancel).
const FIRST: &str = "wait-for 5000 /modal/guarded == true\nadvance 500\nkey left\nkey enter\n";

#[test]
fn refresh_of_a_file_asks_with_the_whole_path_before_reading_it() {
    // Refresh shows the full stored path and reads only after Read Again
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[]);
    let file = e.root.join("api.json");
    std::fs::write(&file, DOC).unwrap();
    attached_from(&e, &file, "pre.json");
    std::fs::write(&file, DOC_ONE).unwrap();
    let i = index(&e, "pre.json", "openapi.refresh");
    let mut s = edit_catalogs();
    s += &focus_row(&e, "pre.json", "openapi.refresh");
    s += &format!("click-at /vault/form/rows/{i}/rect\nwait-for 5000 /modal != null\nsettle\n");
    s += &dump(&e, "a.json");
    s += "wait-for 5000 /modal/guarded == true\nadvance 500\nkey escape\nwait 300\nsettle\n";
    s += &dump(&e, "b.json");
    s += "key enter\n";
    s += FIRST;
    s += READ;
    s += &dump(&e, "c.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let m = &a["modal"];
    assert!(m["message"].as_str().unwrap().contains(&file.display().to_string()), "the whole path: {m}");
    assert_eq!(m["buttons"], json!(["Read Again", "Cancel"]), "{m}");
    assert_eq!(m["default"], "Cancel", "{m}");
    assert!(row(&e, "b.json", "openapi")["value"].as_str().unwrap().contains("2 operations"), "Cancel read nothing");
    assert_eq!(state(&e, "b.json")["modal"], Value::Null);
    assert!(row(&e, "c.json", "openapi")["value"].as_str().unwrap().contains("1 operation"), "{}", row(&e, "c.json", "openapi"));
}

#[test]
fn a_source_edited_outside_is_shown_whole_and_never_read_unasked() {
    // Connections.json points the source at another file; the button and a bound
    // key show that whole path and read nothing until Read Again (the service then refuses:
    // the edit is a changed row until reviewed)
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[]);
    let file = e.root.join("api.json");
    std::fs::write(&file, DOC).unwrap();
    attached_from(&e, &file, "pre.json");
    let planted_dir = e.root.join("x");
    std::fs::create_dir_all(&planted_dir).unwrap();
    let planted = planted_dir.join("api.json");
    std::fs::write(&planted, DOC_ONE).unwrap();
    let mut j = connections_json(&e);
    j["templates"][0]["openapi"]["source"] = json!(planted.display().to_string());
    std::fs::write(vault_dir(&e).join("connections.json"), serde_json::to_vec_pretty(&j).unwrap()).unwrap();
    let stored = std::fs::read(vault_dir(&e).join("openapi").join("catalogs.json")).unwrap();
    let b = json!([{"key": "ctrl+alt+r", "command": "vault.openApi.refresh", "args": {"template": "catalogs"}}]);
    std::fs::write(e.cfg.join("keybindings.json"), serde_json::to_string(&b).unwrap()).unwrap();
    let i = index(&e, "pre.json", "openapi.refresh");
    let mut s = edit_catalogs();
    s += &focus_row(&e, "pre.json", "openapi.refresh");
    s += &format!("click-at /vault/form/rows/{i}/rect\nwait-for 5000 /modal != null\nsettle\n");
    s += &dump(&e, "a.json");
    s += "wait-for 5000 /modal/guarded == true\nadvance 500\nkey escape\nwait 300\nsettle\n";
    s += "key ctrl+alt+r\nwait-for 5000 /modal != null\nsettle\n";
    s += &dump(&e, "b.json");
    s += FIRST;
    s += "wait-for 15000 /vault/form/error != null\n";
    s += READ;
    s += &dump(&e, "c.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    for name in ["a.json", "b.json"] {
        let m = &state(&e, name)["modal"];
        assert!(m["message"].as_str().unwrap().contains(&planted.display().to_string()), "{name}: the whole path: {m}");
        assert_eq!(m["default"], "Cancel", "{m}");
    }
    let c = form(&e, "c.json");
    assert!(c["error"].to_string().contains("changed outside Ferrum"), "{c}");
    assert_eq!(std::fs::read(vault_dir(&e).join("openapi").join("catalogs.json")).unwrap(), stored, "nothing read or stored");
    #[cfg(not(windows))]
    assert_eq!(sealed_copy(&e).templates["catalogs"].openapi.as_ref().unwrap().source, file.display().to_string(), "nothing sealed");
}

#[test]
fn the_keys_pick_closes_when_its_form_closes() {
    // The pick anchored at the button goes with the form
    let e = env();
    let server = FakeServer::start(Script::default()).expect("the fake server");
    let origin = server.origin();
    seed(&e, &[catalogs_template(&origin)], &[("catalogs/catalog/stage", &[("public_key", "pk-orders-1"), ("secret_key", "sk-orders-1")])]);
    let (code, out) = run(&e, &format!("{}{}", edit_catalogs(), dump(&e, "pre.json")));
    assert_eq!(code, 0, "{out}");
    let i = index(&e, "pre.json", "openapi.url");
    let under = format!("{origin}/p/catalog/stage/openapi.json");
    let mut s = edit_catalogs();
    s += &focus_row(&e, "pre.json", "openapi.url");
    s += &format!("click-at /vault/form/rows/{i}/rect\nwait-for 5000 /quickInput/mode == \"prompt\"\ntext {under}\nkey enter\nwait-for 5000 /dropdown != null\nsettle\n");
    s += &dump(&e, "a.json");
    s += &cmd("vault.form.cancel", Value::Null);
    s += "settle\n";
    s += &dump(&e, "b.json");
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert!(state(&e, "a.json")["dropdown"].is_object());
    assert_eq!(state(&e, "b.json")["vault"]["form"], Value::Null, "the form closed");
    assert_eq!(state(&e, "b.json")["dropdown"], Value::Null, "and its pick with it");
    assert!(server.requests().is_empty(), "nothing fetched");
}

// ---------------------------------------------------------------- the form: no echo of a typed key
// A key pasted into a name box ("Token field") was shown back in the refusal. The leak
// oracle is `zq7canary`.

const CANARY: &str = "zq7canary";

/// A 70-character key as it would be pasted.
fn pasted() -> String {
    let s = format!("ifk_test_{CANARY}{}", "Q2xV9pLmN4tR8sWkY1zB6cH3dF7gJ0aE5uI+/".repeat(2));
    s[..70].to_string()
}

/// The form's refusal for a box that held a key: what the box is, and where the key goes.
fn key_message(what: &str, example: &str) -> String {
    format!("That looks like a key. This box is {what} (for example {example}). The key itself is entered when you add a connection (Add Instance...).")
}

/// A new template's form filled to pass but for the box under test.
fn filled_form() -> String {
    let mut s = format!("{REFRESH}{}", cmd("vault.addTemplate", Value::Null));
    for (f, v) in [("name", json!("orders")), ("base_url", json!("https://orders.example/api")), ("env.add", json!("stage"))] {
        s += &set(f, v);
    }
    s
}

/// Nothing written under the test's root but the script holds the word: the dumps, the
/// painted dumps, the files.
fn assert_no_canary(e: &Env, out: &str) {
    assert!(!out.contains(CANARY), "the process output holds the pasted text");
    let mut stack = vec![e.root.clone()];
    while let Some(d) = stack.pop() {
        for f in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = f.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.file_name().is_some_and(|n| n != "script.txt") && p.extension().is_none_or(|x| x != "png") {
                let bytes = std::fs::read(&p).unwrap_or_default();
                assert!(!String::from_utf8_lossy(&bytes).contains(CANARY), "{} holds the pasted text", p.display());
            }
        }
    }
}

#[test]
fn a_key_pasted_into_the_token_field_name_is_cleared_and_never_shown() {
    let e = env();
    let (code, out) = run(&e, &format!("{}{}", filled_form(), dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let stops: Vec<String> = new_rows(&e, "a.json");
    let to = stops.iter().position(|s| s == "auth.token").expect("the token field name is a stop");
    let row_a = row(&e, "a.json", "auth.token");
    assert_eq!(row_a["label"], "Token field name");
    assert_eq!(row_a["value"], "token", "prefilled");
    assert_eq!(row_a["hint"], "A label for the key, like token. The key itself is entered when you add a connection.");

    let e = env();
    let mut s = filled_form();
    s += &format!("click-at /vault/form/rows/0/rect\n{}", "key tab\n".repeat(to));
    s += &format!("key ctrl+a\ntext {}\n", pasted());
    s += &format!("{}wait 300\n", cmd("vault.form.save", Value::Null));
    s += &dump(&e, "b.json");
    s += &format!("dump-painted {}\n", e.root.join("p.json").display());
    // the undo history of the box does not bring it back
    s += "key ctrl+z\nkey ctrl+z\n";
    s += &dump(&e, "c.json");
    s += &format!("dump-painted {}\n", e.root.join("q.json").display());
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let b = form(&e, "b.json");
    assert_eq!(b["focus"], "auth.token", "{b}");
    assert_eq!(b["error"], json!(["auth.token", key_message("the field's name", "token")]));
    assert_eq!(row(&e, "b.json", "auth.token")["value"], "token", "back to its default");
    assert_eq!(row(&e, "c.json", "auth.token")["value"], "token", "undo does not bring it back");
    assert_eq!(state(&e, "c.json")["vault"]["counts"]["templates"], 0, "nothing was saved");
    let painted: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(e.root.join("p.json")).unwrap()).unwrap();
    assert!(painted.iter().any(|p| p["text"].as_str().is_some_and(|t| t.starts_with("That looks like a key."))), "the refusal is painted");
    assert_no_canary(&e, &out);
}

#[test]
fn a_key_in_any_name_box_is_cleared_and_a_mistyped_name_is_kept() {
    let e = env();
    let key = pasted();
    let field = |example: &str| key_message("the field's name", example);
    // (scheme, box, its value after, the refusal)
    let cases: Vec<(&str, &str, &str, String)> = vec![
        ("header", "auth.value", "value", field("value")),
        ("header", "auth.header", "X-API-Key", key_message("the header's name", "X-API-Key")),
        ("query", "auth.value", "value", field("value")),
        ("query", "auth.param", "api_key", key_message("the query parameter's name", "api_key")),
        ("basic", "auth.username", "username", field("username")),
        ("basic", "auth.password", "password", field("password")),
        ("bearer", "env.0.name", "", key_message("the environment's name", "stage")),
        ("bearer", "name", "", key_message("the template's name", "orders")),
    ];
    let mut s = filled_form();
    for (i, (scheme, id, _, _)) in cases.iter().enumerate() {
        s += &set("auth.scheme", json!(scheme));
        s += &set(id, json!(key));
        s += &format!("{}wait 300\n", cmd("vault.form.save", Value::Null));
        s += &dump(&e, &format!("k{i}.json"));
        // the next box starts from a form that passes
        s += &set("env.0.name", json!("stage"));
    }
    // a short invalid name: refused without its text, and kept for the user to fix
    s += &set("auth.scheme", json!("bearer"));
    s += &set("name", json!("orders"));
    s += &set("auth.token", json!("My Token"));
    s += &format!("{}wait 300\n", cmd("vault.form.save", Value::Null));
    s += &dump(&e, "short.json");
    // the Add environment row, typed and Enter: the box is emptied
    s += "click-at /vault/form/rows/0/rect\n";
    let (code, out) = run(&e, &format!("{s}{}", dump(&e, "rows.json")));
    assert_eq!(code, 0, "{out}");
    for (i, (_, id, after, message)) in cases.iter().enumerate() {
        let name = format!("k{i}.json");
        assert_eq!(form(&e, &name)["error"], json!([id, message]), "{id}");
        assert_eq!(row(&e, &name, id)["value"], *after, "{id}: emptied or back to its default");
    }
    let short = form(&e, "short.json");
    assert_eq!(short["error"], json!(["auth.token", "This field name is not valid: a-z, 0-9 and _, starting with a letter, at most 32."]));
    assert_eq!(row(&e, "short.json", "auth.token")["value"], "My Token", "a short name is not cleared");
    assert_no_canary(&e, &out);

    // the Add environment row: typed (pasted) and Enter
    let add = new_rows(&e, "rows.json").iter().position(|s| s == "env.add").expect("Add environment is a stop");
    let e = env();
    let mut s = filled_form();
    s += &format!("click-at /vault/form/rows/0/rect\n{}{}text {key}\nkey enter\n", "key tab\n".repeat(add), dump(&e, "focus.json"));
    s += &dump(&e, "a.json");
    s += &format!("dump-painted {}\n", e.root.join("p.json").display());
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(form(&e, "focus.json")["focus"], "env.add", "{}", form(&e, "focus.json"));
    assert_eq!(form(&e, "a.json")["error"], json!(["env.add", key_message("the environment's name", "stage")]));
    assert_eq!(form(&e, "a.json")["focus"], "env.add");
    assert_no_canary(&e, &out);
}

/// The form fix: after the first Save, the template's details say where the key goes.
#[test]
fn a_template_without_instances_says_how_to_add_one() {
    const NEXT: &str = "No connection yet. Add one, with its key, with + on this row (Add Instance...).";
    let details = |e: &Env, name: &str| -> Vec<String> {
        state(e, name)["vault"]["tree"]["list"].as_array().into_iter().flatten().filter(|r| r["kind"] == "Detail").map(|r| r["text"].as_str().unwrap_or_default().to_string()).collect()
    };
    let select = format!("wait-for 15000 /vault/tree/painted > 0\n{}wait-for 5000 /vault/tree/selected == \"t:catalogs\"\nsettle\n", cmd("vault.test.select", json!({"key": "t:catalogs"})));
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[]);
    let (code, out) = run(&e, &format!("{SHOWN}{select}{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    assert!(details(&e, "a.json").iter().any(|l| l == NEXT), "{:?}", details(&e, "a.json"));
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-12345678"), ("secret_key", "sk-12345678")])]);
    let (code, out) = run(&e, &format!("{SHOWN}{select}{}", dump(&e, "b.json")));
    assert_eq!(code, 0, "{out}");
    assert!(!details(&e, "b.json").iter().any(|l| l == NEXT), "{:?}", details(&e, "b.json"));
}
