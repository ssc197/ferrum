//! Shared by the agent end-to-end tests: a workspace + user settings whose custom agent
//! `fake` is the scriptable fake ACP agent, and the scripted-mode runner.
#![allow(dead_code)]

#[path = "../common/mod.rs"]
pub mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Env {
    _dir: tempfile::TempDir,
    pub root: PathBuf,
    pub ws: PathBuf,
    pub cfg: PathBuf,
}

pub const FAKE: &str = env!("CARGO_BIN_EXE_ferrum-fake-acp-agent");

/// A trusted (or not) workspace and a user settings file whose custom agent `fake` is the
/// fake agent playing `turns` with `profile`.
pub fn env(trusted: bool, profile: &str, turns: Value) -> Env {
    env_with(trusted, profile, turns, json!({}))
}

pub fn env_with(trusted: bool, profile: &str, turns: Value, extra_settings: Value) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).expect("tempdir");
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, trusted).unwrap();
    let script = json!({ "profile": profile, "turns": turns }).to_string().replace("$ROOT", &ws.to_string_lossy());
    let script_path = root.join("fake.json");
    std::fs::write(&script_path, script).unwrap();
    let mut settings = json!({
        "ferrum.agent.defaultAgent": "fake",
        "ferrum.agent.customAgents": [{ "id": "fake", "name": "Fake Agent", "command": FAKE, "args": [script_path.to_string_lossy()],
            "preferredMode": "default", "usesClientFs": false, "usesClientTerminal": false }],
    });
    if let (Some(s), Some(x)) = (settings.as_object_mut(), extra_settings.as_object()) {
        for (k, v) in x {
            s.insert(k.clone(), v.clone());
        }
    }
    std::fs::write(cfg.join("settings.json"), settings.to_string()).unwrap();
    Env { _dir: dir, root, ws, cfg }
}

pub fn run(e: &Env, script: &str, args: &[&str]) -> (i32, String) {
    let script_path = e.root.join("script.txt");
    std::fs::write(&script_path, script).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render")
        .arg("--script")
        .arg(&script_path)
        .args(args)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn")
        // No real adapters: detection of the built-ins finds nothing (fast, deterministic).
        .env("PATH", std::env::var("FERRUM_TEST_PATH").unwrap_or_else(|_| format!("{}:/usr/bin:/bin", e.root.join("bin").display())));
    let out = common::output(&mut cmd);
    (out.status.code().unwrap_or(-1), format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

pub fn state(e: &Env, name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(e.root.join(name)).unwrap_or_default()).unwrap_or(Value::Null)
}

pub fn dump(e: &Env, name: &str) -> String {
    format!("dump-state {}\n", e.root.join(name).display())
}

pub fn p(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Open the chat and wait until the fake agent is detected.
pub const OPEN: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/fake == \"ready\"\n";
/// Wait for the first turn to end.
pub fn turn_done(n: usize) -> String {
    format!("wait-for 20000 /agent/conns/0/turns/{n}/running == false\n")
}

