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

/// The suites of this helper also run as modules of `tests/agent_remote.rs`: the same
/// scripts with the folder opened on a remote host (`--remote test+direct:Ubuntu`, the
/// connection starting `ferrum-server` directly as a child process: every remote code path
/// but `wsl.exe`), so the agent is started, supervised and relayed by the server.
pub fn remote() -> bool {
    std::env::current_exe().ok().and_then(|e| e.file_name().map(|n| n.to_string_lossy().starts_with("agent_remote"))).unwrap_or(false)
}

/// The server binary next to the test's `ferrum` (built by `cargo build --workspace --bins`;
/// otherwise built here once).
pub fn server_bin() -> PathBuf {
    static BIN: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    BIN.get_or_init(|| {
        if let Some(p) = std::env::var_os("FERRUM_TEST_SERVER") {
            return PathBuf::from(p);
        }
        let p = PathBuf::from(env!("CARGO_BIN_EXE_ferrum")).with_file_name("ferrum-server");
        if !p.is_file() {
            let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
            let st = Command::new(cargo).args(["build", "-p", "ferrum-server"]).status().expect("cargo build -p ferrum-server");
            assert!(st.success(), "building ferrum-server failed");
        }
        assert!(p.is_file(), "no server binary at {}", p.display());
        p
    })
    .clone()
}

/// Record the trust decision of folder `dir` for this run's host: the local record, or
/// (remote runs) the record keyed `test+Ubuntu:<path>` with the identity the server reports.
pub fn record_trust(e: &Env, dir: &Path, trusted: bool) {
    let store = e.cfg.join("workspace-trust.json");
    ferrum::trust::record_to(&store, dir, trusted).unwrap();
    if remote() {
        let key = format!("test+Ubuntu:{}", dir.display());
        ferrum::trust::record_key_to(&store, &key, ferrum::trust::identity_full(dir), trusted, None).unwrap();
    }
}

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
    if remote() {
        let key = format!("test+Ubuntu:{}", ws.display());
        ferrum::trust::record_key_to(&cfg.join("workspace-trust.json"), &key, ferrum::trust::identity_full(&ws), trusted, None).unwrap();
        // the "distribution user's" home
        std::fs::create_dir_all(root.join("home")).unwrap();
    }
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
    if remote() {
        return run_remote(e, script, args, &[]);
    }
    run_local(e, script, args)
}

/// [`run`] with the folder on this machine, whatever binary the suite runs in.
pub fn run_local(e: &Env, script: &str, args: &[&str]) -> (i32, String) {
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

/// [`run`] with the folder on the remote test host: the path arguments are paths of that
/// host (the same machine here), the script first waits for the connection. `env`: extra
/// environment of the client (the server it starts inherits it).
pub fn run_remote(e: &Env, script: &str, args: &[&str], env: &[(&str, &str)]) -> (i32, String) {
    let script_path = e.root.join("script.txt");
    let mut prelude = "wait-for 30000 /remote/state == \"connected\"\nwait-for 20000 /workspace != null\nsettle\n".to_string();
    // options first, then `--remote <host> <the folder>`; further paths are files of that
    // host: opened (and loaded) before the test's script starts, as a local run opens the
    // files of its command line
    let (paths, opts): (Vec<&str>, Vec<&str>) = args.iter().partition(|a| a.starts_with('/'));
    for file in paths.iter().skip(1) {
        prelude.push_str(&format!("cmd workbench.test.open {{\"path\": \"{file}\"}}\nwait-for 15000 /active/path == \"{file}\"\nwait-for 15000 /active/loaded == true\n"));
    }
    std::fs::write(&script_path, format!("{prelude}{script}")).unwrap();
    std::fs::create_dir_all(e.root.join("home")).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--script").arg(&script_path);
    cmd.args(opts).arg("--remote").arg("test+direct:Ubuntu").args(paths.first());
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn")
        .env("FERRUM_TEST_SERVER", server_bin())
        // The "distribution user": its home, shell and PATH (the server captures the login
        // environment from them; agents are looked for there, never on the client).
        .env("HOME", e.root.join("home"))
        .env("SHELL", "/bin/sh")
        .env("XDG_DATA_HOME", e.root.join("xdg"))
        .env("PATH", std::env::var("FERRUM_TEST_PATH").unwrap_or_else(|_| format!("{}:/usr/bin:/bin", e.root.join("bin").display())));
    for (k, v) in env {
        cmd.env(k, v);
    }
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
pub const OPEN: &str = "cmd workbench.action.chat.open\nwait-for 60000 /agent/availKind/fake == \"ready\"\n";
/// Wait for the first turn to end.
pub fn turn_done(n: usize) -> String {
    format!("wait-for 120000 /agent/conns/0/turns/{n}/running == false\n")
}

