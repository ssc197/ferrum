use crate::connections_env::*;
use ferrum_connections::log::{CallLog, LogEntry};
use serde_json::json;

fn entry(n: u64, connection: &str, path: &str) -> LogEntry {
    LogEntry {
        at: ferrum_connections::log::format_utc(1_700_000_000 + n),
        connection: connection.into(),
        method: "GET".into(),
        path: path.into(),
        status: Some(200),
        outcome: "ok".into(),
        ms: Some(12),
        bytes: Some(34),
        masked: 0,
        who: "test".into(),
        why: String::new(),
    }
}

fn seeded(entries: &[(&str, &str)]) -> Env {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9"), billing()], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-zq7canary-0123456789")])]);
    let log = CallLog::new(conn_dir(&e).join("log"));
    for (i, (c, p)) in entries.iter().enumerate() {
        let t = c.split('/').next().unwrap();
        log.append(t, &entry(i as u64, c, p)).unwrap();
    }
    e
}

fn billing() -> ferrum_connections::model::Template {
    let mut t = catalogs_template("http://127.0.0.1:9");
    t.name = "billing".into();
    t.has_projects = false;
    t.base_url = "http://127.0.0.1:9".into();
    t.environments.truncate(1);
    t
}

#[test]
fn show_log_opens_a_read_only_virtual_tab_with_one_line_per_call() {
    let e = seeded(&[("catalogs/catalog/stage", "/echo"), ("catalogs/other/stage", "/echo"), ("catalogs/catalog/tst", "/echo")]);
    let s = format!("{REFRESH}{}wait-for 5000 /active/title == \"Connections log: catalogs/catalog\"\n{}", cmd("connections.showLog", json!({"key": "p:catalogs/catalog"})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "a.json");
    let a = &st["active"];
    assert_eq!(a["virtual"], true);
    assert!(a["readOnly"].is_string(), "{a}");
    assert_eq!(a["lineCount"], 2);
    let text = a["text"].as_str().unwrap();
    for w in ["GET", "/echo", "200", "test"] {
        assert!(text.contains(w), "{text}");
    }
    assert_eq!(st["connections"]["log"]["tabs"], json!(["Connections log: catalogs/catalog"]));
}

#[test]
fn the_tab_is_not_a_file_in_the_folder() {
    let e = seeded(&[("catalogs/catalog/stage", "/echo")]);
    let s = format!("{REFRESH}{}wait-for 5000 /active/virtual == true\n{}", cmd("connections.showLog", json!({"key": "t:catalogs"})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["active"]["path"], serde_json::Value::Null);
    assert_eq!(std::fs::read_dir(&e.ws).unwrap().count(), 0);
}

#[test]
fn the_selected_environment_gets_its_last_5_lines() {
    let paths: Vec<String> = (0..7).map(|i| format!("/echo{i}")).collect();
    let rows: Vec<(&str, &str)> = paths.iter().map(|p| ("catalogs/catalog/stage", p.as_str())).collect();
    let e = seeded(&rows);
    let key = "i:catalogs/catalog/stage";
    let s = format!("{SHOWN}{}wait-for 5000 /connections/log/tail/lines == 5\n{}", cmd("connections.test.select", json!({"key": key})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["connections"]["log"]["tail"], json!({"key": key, "lines": 5}));
}

#[test]
fn clear_log_asks_and_empties_the_tab() {
    let e = seeded(&[("catalogs/catalog/stage", "/echo"), ("catalogs/catalog/tst", "/echo"), ("billing/x", "/echo")]);
    let s = format!(
        "{REFRESH}{}wait-for 5000 /active/lineCount == 2\n{}wait-for 5000 /modal != null\n{}advance 500\nkey tab\nkey enter\nwait-for 5000 /active/lineCount == 1\n{}",
        cmd("connections.showLog", json!({"key": "t:catalogs"})),
        cmd("connections.clearLog", json!({"template": "catalogs"})),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let m = &state(&e, "a.json")["modal"];
    assert_eq!(m["message"], "Clear the log of catalogs?");
    assert_eq!(m["buttons"], json!(["Clear Log", "Cancel"]));
    let b = state(&e, "b.json");
    assert_eq!(b["active"]["text"], "");
    assert_eq!(b["modal"], serde_json::Value::Null);
    assert!(CallLog::new(conn_dir(&e).join("log")).read("catalogs").unwrap().is_empty());
}

#[test]
fn the_log_holds_no_secret() {
    let e = seeded(&[("catalogs/catalog/stage", "/echo?k=[masked:catalogs/catalog/stage#secret_key]")]);
    let s = format!("{REFRESH}{}wait-for 5000 /active/virtual == true\n{}", cmd("connections.showLog", json!({"key": "t:catalogs"})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let raw = std::fs::read_to_string(e.root.join("a.json")).unwrap();
    assert!(raw.contains("[masked:catalogs/catalog/stage#secret_key]"));
    assert!(!raw.contains("zq7canary"));
}
