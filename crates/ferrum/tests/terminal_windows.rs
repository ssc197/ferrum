//! Integrated terminal end to end on Windows: the real `ferrum.exe` in scripted headless
//! mode driving a real shell on a ConPTY (the Unix equivalents with bash are `terminal.rs`).
#![cfg(windows)]

mod common;

use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
}

fn env(settings: &str) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).expect("canonical tempdir");
    let (ws, cfg) = (root.join("ws"), root.join("cfg"));
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(cfg.join("settings.json"), settings).unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, false).unwrap();
    Env { _dir: dir, root, ws, cfg }
}

fn run(e: &Env, script: &str) -> (i32, String, Value) {
    let state = e.root.join("state.json");
    let sp = e.root.join("script.txt");
    std::fs::write(&sp, format!("{script}\ndump-state {}\n", state.display())).unwrap();
    let out = common::output(Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .arg("--script")
        .arg(&sp)
        .arg("--no-render")
        .arg(&e.ws)
        .env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", std::path::Path::new(&e.cfg).join("state"))
        .env("FERRUM_LOG", "warn")
        );
    let st = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stderr).into_owned(), st)
}

#[test]
fn command_prompt_profile_runs_in_the_workspace() {
    let e = env(r#"{ "terminal.integrated.defaultProfile.windows": "Command Prompt" }"#);
    let (code, err, st) = run(&e, "key ctrl+`\nwait-term 30000 >\ntype echo FERRUM-%COMSPEC:~0,0%CMD-OK & cd\\n\nwait-term 15000 FERRUM-CMD-OK");
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["panelActive"], "terminal");
}

#[test]
fn default_shell_is_powershell_and_echoes() {
    let e = env("{}");
    let (code, err, _) = run(&e, "key ctrl+`\nwait-term 30000 PS \ntype Write-Output (\"PS-\" + (6*7))\\n\nwait-term 15000 PS-42");
    assert_eq!(code, 0, "{err}");
}

#[test]
fn a_workspace_cannot_choose_the_shell() {
    // Workspace settings name a program inside the folder; the user's default is used.
    let e = env(r#"{ "terminal.integrated.defaultProfile.windows": "Command Prompt" }"#);
    std::fs::create_dir_all(e.ws.join(".vscode")).unwrap();
    std::fs::write(
        e.ws.join(".vscode/settings.json"),
        r#"{ "terminal.integrated.shell.windows": "C:\\Windows\\System32\\whoami.exe", "terminal.integrated.defaultProfile.windows": "PowerShell" }"#,
    )
    .unwrap();
    let (code, err, _) = run(&e, "key ctrl+`\nwait-term 30000 >\ntype echo WS-CANNOT-CHOOSE\\n\nwait-term 15000 WS-CANNOT-CHOOSE\nassert-no-term-text PS ");
    assert_eq!(code, 0, "{err}");
}
