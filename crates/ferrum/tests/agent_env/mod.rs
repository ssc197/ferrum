//! Shared by the agent end-to-end tests: a workspace + user settings whose custom agent
//! `fake` is the scriptable fake ACP agent, and the scripted-mode runner.
#![allow(dead_code)]

#[path = "../common/mod.rs"]
pub mod common;
#[path = "../remote_fakes/mod.rs"]
pub mod remote_fakes;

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

/// The same suites through the SSH / container launchers (`tests/agent_remote_ssh.rs`,
/// `tests/agent_remote_container.rs`): the fake `ssh` / `docker` of `remote_fakes` run the
/// server on this machine; `None`: the direct test host.
pub fn launcher() -> Option<remote_fakes::Launcher> {
    let name = std::env::current_exe().ok().and_then(|e| e.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default();
    if name.starts_with("agent_remote_ssh") {
        Some(remote_fakes::Launcher::Ssh)
    } else if name.starts_with("agent_remote_container") {
        Some(remote_fakes::Launcher::Container)
    } else {
        None
    }
}

/// The trust / recent-folder key prefix of this run's remote host.
pub fn remote_key_prefix() -> String {
    launcher().map(|l| l.key_prefix()).unwrap_or_else(|| "test+Ubuntu".into())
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
        let key = format!("{}:{}", remote_key_prefix(), dir.display());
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
        let key = format!("{}:{}", remote_key_prefix(), ws.display());
        ferrum::trust::record_key_to(&cfg.join("workspace-trust.json"), &key, ferrum::trust::identity_full(&ws), trusted, None).unwrap();
        // the "distribution user's" home
        std::fs::create_dir_all(root.join("home")).unwrap();
    }
    // (as it stands inside a JSON string: a Windows path has backslashes)
    let in_json = Value::from(ws.to_string_lossy()).to_string();
    let script = json!({ "profile": profile, "turns": turns }).to_string().replace("$ROOT", in_json.trim_matches('"'));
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

/// Without the bundled grammars the IDE highlights nothing until it finds the libraries, and a
/// comparison with Agent Mode would then measure an IDE that skips its highlighting work. So the
/// libraries of `FERRUM_TEST_GRAMMAR_PACK` (`scripts/build-grammars.sh --out DIR`, as in
/// `components_grammars.rs`) go into an install directory, with a component list that names their
/// hashes; the returned variables point the editor at both. Empty when the grammars are inside
/// the binary. Used by the tests that compare the IDE with Agent Mode.
pub fn grammars_env(root: &Path) -> Vec<(String, String)> {
    if cfg!(feature = "bundled-grammars") {
        return Vec::new();
    }
    let pack = std::env::var_os("FERRUM_TEST_GRAMMAR_PACK").filter(|v| !v.is_empty()).expect(
        "FERRUM_TEST_GRAMMAR_PACK is not set: build the grammar libraries with `scripts/build-grammars.sh --out DIR` and run this test with it set to DIR",
    );
    let (os, ext) = ("linux", "so");
    let mut tsv = String::new();
    for id in ["grammars-web", "grammars-systems", "grammars-scripting", "grammars-data"] {
        let file = format!("ferrum-{id}-{}-{os}-{}.{ext}", env!("CARGO_PKG_VERSION"), std::env::consts::ARCH);
        let bytes = std::fs::read(Path::new(&pack).join(&file)).unwrap_or_else(|err| panic!("{file} in {}: {err}", Path::new(&pack).display()));
        let dir = root.join("install").join("components").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(&file), &bytes).unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(dir.join(&file), std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
        let mut h = ferrum_components::hash::Sha256::new();
        h.update(&bytes);
        tsv.push_str(&format!("{id}\t{file}\t{}\t{}\n", bytes.len(), ferrum_components::hash::to_hex(&h.finish())));
    }
    std::fs::write(root.join("components.tsv"), tsv).unwrap();
    vec![
        ("FERRUM_INSTALL_DIR".into(), root.join("install").to_string_lossy().into_owned()),
        ("FERRUM_TEST_COMPONENTS_MANIFEST".into(), root.join("components.tsv").to_string_lossy().into_owned()),
    ]
}

/// The `PATH` a test editor gets: the test's own programs, then the system's. On Windows the
/// system folder and git's only, so that an agent installed on this machine is never found.
pub fn test_path(bin: &Path) -> String {
    path_of(vec![bin.to_path_buf()])
}

/// [`test_path`] without programs of the test's own.
pub fn system_path() -> String {
    path_of(Vec::new())
}

fn path_of(mut dirs: Vec<std::path::PathBuf>) -> String {
    if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        dirs.push(Path::new(&root).join("System32"));
        let own = std::env::var_os("PATH").unwrap_or_default();
        dirs.extend(std::env::split_paths(&own).find(|d| d.join("git.exe").is_file()));
    } else {
        dirs.extend(["/usr/bin", "/bin"].map(std::path::PathBuf::from));
    }
    std::env::join_paths(dirs).unwrap().to_string_lossy().into_owned()
}

/// [`run`] with the folder on this machine, whatever binary the suite runs in.
pub fn run_local(e: &Env, script: &str, args: &[&str]) -> (i32, String) {
    run_local_env(e, script, args, &[])
}

/// [`run_local`] with extra environment variables (test hooks).
pub fn run_local_env(e: &Env, script: &str, args: &[&str], env: &[(&str, &str)]) -> (i32, String) {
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
        .env("PATH", std::env::var("FERRUM_TEST_PATH").unwrap_or_else(|_| test_path(&e.root.join("bin"))));
    for (k, v) in env {
        cmd.env(k, v);
    }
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
    let authority = launcher().map(|l| l.authority()).unwrap_or_else(|| "test+direct:Ubuntu".into());
    cmd.args(opts).arg("--remote").arg(authority).args(paths.first());
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn")
        .env("FERRUM_TEST_SERVER", server_bin())
        // The "distribution user": its home, shell and PATH (the server captures the login
        // environment from them; agents are looked for there, never on the client).
        .env("HOME", e.root.join("home"))
        .env("SHELL", "/bin/sh")
        .env("XDG_DATA_HOME", e.root.join("xdg"))
        .env("PATH", std::env::var("FERRUM_TEST_PATH").unwrap_or_else(|_| test_path(&e.root.join("bin"))));
    if launcher().is_some() {
        // ssh / docker are found on the client's PATH; they run the server as the "remote
        // user" (home `home`), which the bootstrap installs there first.
        let fakes = remote_fakes::install(&e.root.join("fakebin"));
        let path = std::env::var("FERRUM_TEST_PATH").unwrap_or_else(|_| test_path(&e.root.join("bin")));
        cmd.env("PATH", std::env::join_paths(std::iter::once(fakes.to_path_buf()).chain(std::env::split_paths(&path))).unwrap())
            .env("FAKE_REMOTE_HOME", e.root.join("home"))
            .env("FAKE_REMOTE_LOG", e.root.join("remote.log"))
            .env("FERRUM_SERVER_BIN", server_bin())
            .env("XDG_RUNTIME_DIR", e.root.join("run"));
        std::fs::create_dir_all(e.root.join("run")).unwrap();
    }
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

/// The IDE's dump at the end of the measured window (`after.json`) proves the grammars were there:
/// the loading is lazy and nothing is loaded at the dump before the turn, so a Rust grammar that
/// reads "loaded" was loaded by the turn's own parses. Without this a pack that was not found
/// would let the comparison measure an IDE without highlighting and nothing would fail. A build
/// with the grammars inside the binary has no component state; there the guard is the CPU ratio.
pub fn assert_ide_highlighted(after: &Value) {
    if !cfg!(feature = "bundled-grammars") {
        assert_eq!(
            after["components"]["grammars"]["grammars-systems"], "loaded",
            "the Rust grammar of FERRUM_TEST_GRAMMAR_PACK (component grammars-systems) was not loaded in the IDE turn, so the comparison would measure an IDE without highlighting: {}",
            after["components"]["grammars"]
        );
    }
}
