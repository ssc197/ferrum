//! The Forge welcome page: the full page of an empty
//! window (greeting, Start actions whose commands exist, recent folders with their remote
//! tags, the agent card, "Show this page on startup"), the compact page of an empty group
//! in an open folder, keyboard activation and the narrow layout, on the real `ferrum`
//! binary in scripted headless mode.
//!
//! `FERRUM_SHOTS=<dir> cargo test -p ferrum --test forge_welcome -- --ignored screenshots`
//! writes the screenshots.

mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
}

fn env(settings: Option<Value>) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("proj");
    let cfg = root.join("cfg");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(ws.join("src/main.rs"), "fn main() {}\n").unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, true).unwrap();
    if let Some(s) = settings {
        std::fs::write(cfg.join("settings.json"), s.to_string()).unwrap();
    }
    // The recent folders the page lists (the data the Open Recent picker uses).
    let state = json!({
        "recent_folders": ["/work/alpha", "/work/nested/beta"],
        "recent_remote_folders": ["wsl+Ubuntu:/home/u/gamma", "ssh-remote+devbox:/srv/delta"],
    });
    std::fs::write(cfg.join("state.json"), state.to_string()).unwrap();
    Env { _dir: dir, root, ws, cfg }
}

/// Runs `script` in a window opened on `args`; returns (exit code, output, final state).
fn run_args(e: &Env, size: &str, args: &[&Path], script: &str, shot: Option<&Path>) -> (i32, String, Value) {
    let sp = e.root.join("script.txt");
    let state = e.root.join("state-dump.json");
    let _ = std::fs::remove_file(&state);
    std::fs::write(&sp, format!("{script}\ndump-state {}\n", state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    match shot {
        Some(p) => cmd.arg("--screenshot").arg(p),
        None => cmd.arg("--no-render"),
    };
    cmd.arg("--size").arg(size).arg("--script").arg(&sp);
    for a in args {
        cmd.arg(a);
    }
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("HOME", e.root.join("home"))
        .env("FERRUM_LOG", "warn");
    let out = common::output(&mut cmd);
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let st = std::fs::read_to_string(&state).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), text, st)
}

/// An empty window (no folder, no file).
fn run_empty(e: &Env, script: &str) -> Value {
    let (code, out, st) = run_args(e, "1440x900", &[], script, None);
    assert_eq!(code, 0, "ferrum failed: {out}");
    st
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array().unwrap_or_else(|| panic!("not an array: {v}")).iter().map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string())).collect()
}

fn rect(v: &Value) -> Vec<f64> {
    v.as_array().unwrap_or_else(|| panic!("not a rect: {v}")).iter().map(|x| x.as_f64().unwrap()).collect()
}

#[test]
fn an_empty_window_shows_the_full_page_with_start_rows_and_recent_folders() {
    let e = env(None);
    let st = run_empty(&e, "settle");
    let w = &st["welcome"];
    assert_eq!(w["mode"], "full", "{w}");
    // Scripted runs always say "Good evening" (no clock is read for the test).
    assert_eq!(w["greeting"], "Good evening", "{w}");
    let labels: Vec<String> = w["start"].as_array().unwrap().iter().map(|r| r["label"].as_str().unwrap().to_string()).collect();
    let cmds: Vec<String> = w["start"].as_array().unwrap().iter().map(|r| r["command"].as_str().unwrap().to_string()).collect();
    // "Clone a repository…" is hidden: `git.clone` is not a command.
    assert_eq!(
        labels,
        ["Open folder\u{2026}", "Switch to Agent Mode", "New file", "Connect to WSL, SSH or a container\u{2026}", "Join a collaboration session\u{2026}"],
        "{w}"
    );
    assert_eq!(
        cmds,
        ["workbench.action.files.openFolder", "ferrum.mode.agent", "workbench.action.files.newUntitledFile", "workbench.action.remote.showMenu", "ferrum.collab.join"],
        "{w}"
    );
    let rec = w["recent"].as_array().unwrap();
    let names: Vec<&str> = rec.iter().map(|r| r["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["alpha", "beta", "gamma", "delta"], "{w}");
    let tags: Vec<Value> = rec.iter().map(|r| r["tag"].clone()).collect();
    assert_eq!(tags, [Value::Null, Value::Null, json!("WSL"), json!("SSH")], "{w}");
    assert_eq!(rec[1]["parent"], "/work/nested", "{w}");
    // Every row was painted somewhere on screen.
    for r in w["start"].as_array().unwrap().iter().chain(rec) {
        let rr = rect(&r["rect"]);
        assert!(rr[2] > 100.0 && rr[3] >= 22.0, "{r}");
    }
    assert!(!w["agents"].as_array().unwrap().is_empty(), "{w}");
    assert_eq!(w["showOnStartup"], true, "{w}");
}

#[test]
fn enter_on_a_start_row_runs_its_command() {
    let e = env(None);
    // Tab enters the page on the first Start row; Down twice moves to "New file".
    let st = run_empty(&e, "settle\nkey tab\nkey down\nkey down\nsettle\nassert-state /welcome/focused \"New file\"\nkey enter\nsettle");
    let tabs = st["tabs"].as_array().unwrap();
    assert_eq!(tabs.len(), 1, "{st}");
    assert_eq!(tabs[0]["title"], "Untitled-1", "{}", tabs[0]);
}

#[test]
fn clicking_a_start_row_runs_its_command() {
    let e = env(None);
    let st = run_empty(&e, "settle\nclick-at /welcome/start/2/rect\nsettle");
    assert_eq!(st["tabs"].as_array().unwrap().len(), 1, "{st}");
}

#[test]
fn the_checkbox_writes_the_startup_editor_setting() {
    let e = env(Some(json!({ "editor.fontSize": 14 })));
    let st = run_empty(&e, "settle\nclick-at /welcome/checkbox\nsettle");
    let user: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    assert_eq!(user["workbench.startupEditor"], "none", "{user}");
    assert_eq!(user["editor.fontSize"], 14, "{user}");
    // "none": the empty group shows the compact page.
    assert_eq!(st["welcome"]["showOnStartup"], false, "{}", st["welcome"]);
    assert_eq!(st["welcome"]["mode"], "compact", "{}", st["welcome"]);
}

#[test]
fn a_folder_with_no_tabs_shows_the_compact_page() {
    let e = env(None);
    let (code, out, st) = run_args(&e, "1440x900", &[&e.ws], "settle", None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(st["welcome"]["mode"], "compact", "{}", st["welcome"]);
    assert_eq!(strs(&st["welcome"]["actions"]).len(), 6, "{}", st["welcome"]);
}

#[test]
fn an_open_editor_shows_no_welcome_page() {
    let e = env(None);
    let (code, out, st) = run_args(&e, "1440x900", &[&e.ws, &e.ws.join("src/main.rs")], "settle", None);
    assert_eq!(code, 0, "{out}");
    assert!(st["welcome"].is_null(), "{}", st["welcome"]);
}

#[test]
fn a_narrow_window_puts_recent_under_start() {
    let e = env(None);
    let (code, out, st) = run_args(&e, "760x900", &[], "settle", None);
    assert_eq!(code, 0, "{out}");
    let w = &st["welcome"];
    let start = rect(&w["startColumn"]);
    let recent = rect(&w["recentColumn"]);
    assert!(recent[1] >= start[1] + start[3], "recent {recent:?} under start {start:?}");
    assert_eq!(recent[0], start[0], "same left edge");
    // A wide window keeps them side by side.
    let st = run_empty(&e, "settle");
    let start = rect(&st["welcome"]["startColumn"]);
    let recent = rect(&st["welcome"]["recentColumn"]);
    assert_eq!(recent[1], start[1]);
    assert!(recent[0] >= start[0] + start[2] + 72.0 - 0.5, "{recent:?} {start:?}");
}

#[test]
fn the_agent_card_opens_the_chat() {
    let e = env(None);
    let st = run_empty(&e, "settle\nclick-at /welcome/agentCard\nsettle");
    assert_eq!(st["auxVisible"], true, "{}", st["welcome"]);
}

#[test]
fn more_opens_the_recent_picker() {
    let e = env(None);
    let st = run_empty(&e, "settle\nclick-at /welcome/more\nsettle");
    assert!(!st["quickInput"]["mode"].is_null(), "{st}");
    assert!(strs(&st["quickInput"]["items"]).contains(&"alpha".to_string()), "{}", st["quickInput"]);
}

#[test]
fn the_page_is_idle_when_shown() {
    let e = env(None);
    let a = e.root.join("a.json");
    let st = run_empty(&e, &format!("blur\nsettle\ndump-state {}\nwait 4000", a.display()));
    let a: Value = serde_json::from_str(&std::fs::read_to_string(&a).unwrap()).unwrap();
    assert_eq!(st["timers"], json!([]), "{}", st["timers"]);
    assert_eq!(a["redraws"], st["redraws"], "the idle page repainted");
    assert_eq!(a["wakes"], st["wakes"], "the idle page woke the UI");
}

#[test]
#[ignore]
fn screenshots() {
    let dir = PathBuf::from(std::env::var("FERRUM_SHOTS").expect("FERRUM_SHOTS"));
    std::fs::create_dir_all(&dir).unwrap();
    let e = env(None);
    let shot = |name: &str, size: &str, args: &[&Path], script: &str| {
        let path = dir.join(format!("d6-{name}.png"));
        let (code, out, _) = run_args(&e, size, args, script, Some(&path));
        if code != 0 {
            eprintln!("shot {name} failed: {out}");
        }
    };
    shot("welcome-full", "1440x900", &[], "settle");
    shot("welcome-focus", "1440x900", &[], "settle\nkey tab\nkey down\nsettle");
    shot("welcome-narrow", "760x900", &[], "settle");
    shot("welcome-compact", "1440x900", &[&e.ws], "settle");
}

/// The row that starts a connection runs the remote menu command, which stays registered with Remote
/// off (it is the way out of a connected window): the row is listed only with Remote on.
#[test]
fn the_connect_row_is_listed_only_with_remote_on() {
    let labels = |settings: Option<Value>| -> Vec<String> {
        let e = env(settings);
        let st = run_empty(&e, "settle");
        st["welcome"]["start"].as_array().unwrap().iter().map(|r| r["label"].as_str().unwrap().to_string()).collect()
    };
    let on = labels(None);
    assert!(on.iter().any(|l| l.starts_with("Connect to WSL")), "{on:?}");
    let off = labels(Some(json!({"ferrum.features.remote": false})));
    assert!(!off.iter().any(|l| l.starts_with("Connect to WSL")), "{off:?}");
    assert!(off.iter().any(|l| l.starts_with("Open folder")), "{off:?}");
}
