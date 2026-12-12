//! A notification toast's buttons and its close cross show a hover state and the hand cursor,
//! repainting only when the hovered item changes: the real `ferrum` binary in scripted headless
//! mode, rects from dump-state.

mod common;

use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
}

fn env() -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(ws.join("notes.txt"), "hello\n").unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, false).unwrap();
    Env { _dir: dir, root, ws, cfg }
}

struct Run {
    code: i32,
    err: String,
    states: HashMap<String, Value>,
}

fn run(e: &Env, script: &str) -> Run {
    let sp = e.root.join("script.txt");
    let mut text = String::new();
    let mut names = Vec::new();
    for line in script.lines() {
        if let Some(name) = line.strip_prefix("dump ") {
            text.push_str(&format!("dump-state {}\n", e.root.join(format!("{name}.json")).display()));
            names.push(name.to_string());
        } else {
            text.push_str(line);
            text.push('\n');
        }
    }
    std::fs::write(&sp, text).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--size").arg("1280x800").arg("--script").arg(&sp).arg(&e.ws);
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", e.cfg.join("state")).env("HOME", e.root.join("home")).env("FERRUM_LOG", "warn");
    let out = common::output(&mut cmd);
    let states = names
        .into_iter()
        .map(|nm| {
            let v = std::fs::read_to_string(e.root.join(format!("{nm}.json"))).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
            (nm, v)
        })
        .collect();
    Run { code: out.status.code().unwrap_or(-1), err: String::from_utf8_lossy(&out.stderr).into_owned(), states }
}

fn tail(s: &str) -> String {
    s.lines().rev().take(30).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n")
}

const NOTE: &str = r#"cmd workbench.test.notify {"level":"info","message":"Ferrum needs its server.","actions":["Download","Install from File...","Cancel"],"sticky":true}"#;

fn hover(r: &Run, name: &str) -> Value {
    r.states[name]["toasts"][0]["hover"].clone()
}

#[test]
fn a_toasts_buttons_and_close_show_the_hover_and_the_hand() {
    let e = env();
    let mut script = format!("settle\n{NOTE}\nsettle\nmove 900 500\nwait 50\ndump none\n");
    for i in 0..3 {
        script.push_str(&format!("move-to /toasts/0/buttonRects/{i}\nsettle\ndump b{i}\n"));
    }
    script.push_str("move-to /toasts/0/close\nsettle\ndump close\nmove 900 500\nsettle\ndump away\n");
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert!(hover(&r, "none").is_null(), "{}", r.states["none"]["toasts"]);
    for i in 0..3 {
        let n = format!("b{i}");
        assert_eq!(hover(&r, &n), serde_json::json!({"button": i}), "{}", r.states[&n]["toasts"]);
        assert_eq!(r.states[&n]["cursor"], "Pointer", "button {i}");
    }
    assert_eq!(hover(&r, "close"), serde_json::json!("close"), "{}", r.states["close"]["toasts"]);
    assert_eq!(r.states["close"]["cursor"], "Pointer");
    assert!(hover(&r, "away").is_null(), "{}", r.states["away"]["toasts"]);
    assert_eq!(r.states["away"]["cursor"], "Default");
}

#[test]
fn the_toast_body_is_not_a_button() {
    let e = env();
    let r = run(&e, &format!("settle\n{NOTE}\nsettle\nmove-to /toasts/0/text\nsettle\ndump on"));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert!(hover(&r, "on").is_null(), "{}", r.states["on"]["toasts"]);
    assert_eq!(r.states["on"]["cursor"], "Default");
}

#[test]
fn a_move_inside_the_same_button_repaints_nothing() {
    let e = env();
    let script = format!(
        "settle\n{NOTE}\nsettle\nmove-to /toasts/0/buttonRects/0\nsettle\ndump a\nmove-to /toasts/0/buttonRects/0\nmove-to /toasts/0/buttonRects/0\nsettle\ndump b\nmove-to /toasts/0/buttonRects/1\nsettle\ndump c"
    );
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let n = |k: &str| r.states[k]["redraws"].as_u64().unwrap();
    assert_eq!(n("a"), n("b"), "a move inside the hovered button asked for frames");
    assert!(n("c") > n("b"), "moving to another button repaints");
}
