//! Shared by the Connections UI tests: a trusted workspace, an empty user settings file
//! and the scripted-mode runners. Portable: no symlinks, no `/bin/sh`.
#![allow(dead_code)]

#[path = "../common/mod.rs"]
pub mod common;

use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

pub struct Env {
    _dir: tempfile::TempDir,
    pub root: PathBuf,
    pub ws: PathBuf,
    pub cfg: PathBuf,
}

/// A trusted folder `ws` and an empty `settings.json`.
pub fn env() -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).expect("canonical tempdir");
    let (ws, cfg) = (root.join("ws"), root.join("cfg"));
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(cfg.join("settings.json"), "{}").unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, true).unwrap();
    Env { _dir: dir, root, ws, cfg }
}

fn run_with(e: &Env, script: &str, rendered: bool) -> (i32, String) {
    let script_path = e.root.join("script.txt");
    std::fs::write(&script_path, script).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    if !rendered {
        cmd.arg("--no-render");
    }
    cmd.arg("--script")
        .arg(&script_path)
        .arg(&e.ws)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn");
    if rendered {
        cmd.env("FERRUM_RENDERER", "software").env("FERRUM_RASTER_THREADS", "1");
    }
    let out = common::output(&mut cmd);
    (out.status.code().unwrap_or(-1), format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

/// `ferrum --no-render --script` on the workspace.
pub fn run(e: &Env, script: &str) -> (i32, String) {
    run_with(e, script, false)
}

/// [`run`] with rendering on (software renderer, one raster thread).
pub fn run_rendered(e: &Env, script: &str) -> (i32, String) {
    run_with(e, script, true)
}

/// The JSON a `dump-state <root>/<name>` of an earlier run wrote.
pub fn state(e: &Env, name: &str) -> Value {
    let t = std::fs::read_to_string(e.root.join(name)).unwrap_or_default();
    serde_json::from_str(&t).unwrap_or(Value::Null)
}

/// The script line that writes the dump `name`.
pub fn dump(e: &Env, name: &str) -> String {
    format!("dump-state {}\n", e.root.join(name).display())
}

/// `cmd <id> <args>` script line.
pub fn cmd(id: &str, args: Value) -> String {
    format!("cmd {id} {args}\n")
}

/// The user-scope Connections directory.
pub fn conn_dir(e: &Env) -> PathBuf {
    e.cfg.join("connections")
}
