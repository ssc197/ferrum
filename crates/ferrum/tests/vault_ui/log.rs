use crate::vault_env::*;
use ferrum_vault::log::{CallLog, LogEntry};
use serde_json::json;

fn entry(n: u64, connection: &str, path: &str) -> LogEntry {
    LogEntry {
        at: ferrum_vault::log::format_utc(1_700_000_000 + n),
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
    let log = CallLog::new(vault_dir(&e).join("log"));
    for (i, (c, p)) in entries.iter().enumerate() {
        let t = c.split('/').next().unwrap();
        log.append(t, &entry(i as u64, c, p)).unwrap();
    }
    e
}

fn billing() -> ferrum_vault::model::Template {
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
    let s = format!("{REFRESH}{}wait-for 5000 /active/title == \"Vault log: catalogs/catalog\"\n{}", cmd("vault.showLog", json!({"key": "p:catalogs/catalog"})), dump(&e, "a.json"));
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
    assert_eq!(st["vault"]["log"]["tabs"], json!(["Vault log: catalogs/catalog"]));
}

#[test]
fn the_tab_is_not_a_file_in_the_folder() {
    let e = seeded(&[("catalogs/catalog/stage", "/echo")]);
    let s = format!("{REFRESH}{}wait-for 5000 /active/virtual == true\n{}", cmd("vault.showLog", json!({"key": "t:catalogs"})), dump(&e, "a.json"));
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
    let s = format!("{SHOWN}{}wait-for 5000 /vault/log/tail/lines == 5\n{}", cmd("vault.test.select", json!({"key": key})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["vault"]["log"]["tail"], json!({"key": key, "lines": 5}));
}

#[test]
fn clear_log_asks_and_empties_the_tab() {
    let e = seeded(&[("catalogs/catalog/stage", "/echo"), ("catalogs/catalog/tst", "/echo"), ("billing/x", "/echo")]);
    let s = format!(
        "{REFRESH}{}wait-for 5000 /active/lineCount == 2\n{}wait-for 5000 /modal != null\n{}advance 500\nkey tab\nkey enter\nwait-for 5000 /active/lineCount == 1\n{}",
        cmd("vault.showLog", json!({"key": "t:catalogs"})),
        cmd("vault.clearLog", json!({"template": "catalogs"})),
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
    assert!(CallLog::new(vault_dir(&e).join("log")).read("catalogs").unwrap().is_empty());
}

#[test]
fn the_log_holds_no_secret() {
    // the vault holds `sk-zq7canary-...` for the instance whose masked reference the entry carries
    let e = seeded(&[("catalogs/catalog/stage", "/echo?k=[masked:catalogs/catalog/stage#secret_key]")]);
    let key = "i:catalogs/catalog/stage";
    let s = format!(
        "{SHOWN}{}{}wait-for 5000 /vault/log/tail/lines == 1\n{}wait-for 5000 /active/virtual == true\n{}",
        cmd("vault.test.select", json!({"key": key})),
        "",
        cmd("vault.showLog", json!({"key": key})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "a.json");
    let text = st["active"]["text"].as_str().unwrap();
    assert!(text.contains("[masked:catalogs/catalog/stage#secret_key]"), "{text}");
    for (name, hay) in [("tab", text.to_string()), ("dump", st.to_string()), ("output", out)] {
        assert!(!hay.contains("zq7canary"), "{name} holds the secret");
    }
    fn scan(d: &std::path::Path, hits: &mut Vec<String>) {
        for f in std::fs::read_dir(d).unwrap().flatten() {
            let p = f.path();
            if p.is_dir() {
                scan(&p, hits);
            } else if std::fs::read(&p).is_ok_and(|b| b.windows(9).any(|w| w == b"zq7canary")) {
                hits.push(p.display().to_string());
            }
        }
    }
    let mut hits = Vec::new();
    scan(&e.root, &mut hits);
    assert!(hits.is_empty(), "files hold the secret: {hits:?}");
}

#[test]
fn a_late_reply_for_the_old_selection_does_not_replace_the_new_tail() {
    // Both selections are asked in one script step with no wait between them, but the harness
    // takes the select request at paint (one per frame), so the first answer may arrive
    // before the second ask; the counter drop is also unit-reachable only through ordering the
    // service, which the harness cannot do. What is checked: after selecting A then B the
    // tail is B's.
    let e = seeded(&[("catalogs/catalog/stage", "/a"), ("catalogs/catalog/tst", "/b"), ("catalogs/catalog/tst", "/c")]);
    let (a, b) = ("i:catalogs/catalog/stage", "i:catalogs/catalog/tst");
    let s = format!(
        "{SHOWN}{}{}wait-for 5000 /vault/log/tail/key == \"{b}\"\nwait 300\n{}",
        cmd("vault.test.select", json!({"key": a})),
        cmd("vault.test.select", json!({"key": b})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["vault"]["log"]["tail"], json!({"key": b, "lines": 2}));
}

/// A call-log write that fails (the log folder replaced
/// by a link) does not stop the call; the Vault view says once, as a plain notice, that requests
/// are still sent and not recorded, naming no path; `/vault/logError` holds the reason.
#[cfg(unix)]
#[test]
fn a_log_that_cannot_be_written_is_said_in_the_view() {
    const SAID: &str = "The call log could not be written: the log folder or file is not a plain folder or file. Requests are still sent; they are not being recorded.";
    let e = seeded(&[]);
    let elsewhere = e.root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let log = vault_dir(&e).join("log");
    let _ = std::fs::remove_dir_all(&log);
    std::os::unix::fs::symlink(&elsewhere, &log).unwrap();
    let s = format!(
        "{SHOWN}{}{}wait-for 15000 /vault/logError != null\nsettle\n{}",
        unlock(),
        cmd("vault.test", json!({"key": "i:catalogs/catalog/stage"})),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["logError"], "the log folder or file is not a plain folder or file");
    assert!(a["vault"]["unlock"]["banner"].as_array().unwrap().iter().any(|b| b == SAID), "{}", a["vault"]["unlock"]["banner"]);
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0, "nothing written through the link");
}
