//! Shared by the terminal-agent end-to-end tests: a
//! temporary world (config, state, scratch, home, a trusted workspace folder) whose user
//! settings hold one terminal agent, "Fake CLI", the scriptable `ferrum-fake-term-agent`;
//! the scripted runner; and the clean-up that leaves no process behind.
//!
//! The editor is started with a CLEARED environment plus the fixed set in [`CHILD_ENV`], so
//! a test can state exactly what a terminal agent's child inherits. Nothing of the real
//! home, configuration, key store or PATH programs is reachable. Every wait has a deadline
//! ([`DEADLINE`]: a failure timeout, never a sleep), and [`Env`] kills every process that
//! was started from its temporary folder when it is dropped (also while a test panics).
#![allow(dead_code)]

#[path = "../common/mod.rs"]
pub mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// The fake terminal agent: `ferrum-fake-term-agent <script file>`, see its source for the steps.
pub const FAKE_TERM: &str = env!("CARGO_BIN_EXE_ferrum-fake-term-agent");

/// Failure timeout for a file to appear or a process to end (the machine may be loaded).
pub const DEADLINE: Duration = Duration::from_secs(20);

/// The word every fixture secret and every screen text of a fake carries: a dump or a log
/// that holds it leaked.
pub const CANARY: &str = "zq7canary";

/// The only environment variables the editor is started with, besides the ones a test adds
/// with [`run_with_env`].
pub const CHILD_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USERPROFILE",
    "LANG",
    "SHELL",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "FERRUM_CONFIG_DIR",
    "FERRUM_STATE_DIR",
    "FERRUM_SCRATCH_DIR",
    "FERRUM_LOG",
    "FERRUM_ROUTINES_OS_LOG",
];

/// The lines of a script that open the chat, choose "Fake CLI", scroll the first-run dialog to
/// its end and press Start, answer the folder's first-start gate, and wait for the chat to
/// run. The opening lines come in front of the wait (the commands do not exist
/// before them); the wait is the end of every start.
pub const START_FAKE: &str = "wait-for 60000 /agent/terminal/chats/0/state == \"running\"\n";

pub struct Env {
    pub dir: tempfile::TempDir,
    /// The folder the editor opens (trusted).
    pub ws: PathBuf,
    /// The user settings file.
    pub user: PathBuf,
    pub cfg: PathBuf,
    pub state: PathBuf,
    pub scratch: PathBuf,
    pub home: PathBuf,
    /// First PATH entry; empty; a test links programs into it.
    pub bin: PathBuf,
    /// The script the default agent's fake runs (`read-key` unless the test rewrites it).
    pub fake_script: PathBuf,
}

impl Drop for Env {
    fn drop(&mut self) {
        kill_leftovers(self.dir.path());
    }
}

/// The user settings agent entry that runs the fake on `script`.
pub fn fake_agent(script: &Path) -> Value {
    json!({ "id": "fake", "name": "Fake CLI", "command": FAKE_TERM, "args": [script.to_string_lossy()] })
}

/// A world with one terminal agent, "Fake CLI", that runs [`Env::fake_script`].
pub fn env() -> Env {
    env_with(Value::Null, json!({}))
}

/// `agents`: the value of `ferrum.agent.terminalAgents` (`Null`: the one default fake);
/// `extra_settings`: more user settings, merged over.
pub fn env_with(agents: Value, extra_settings: Value) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).expect("tempdir");
    let (ws, cfg, state, scratch, home, bin) =
        (root.join("ws"), root.join("cfg"), root.join("state"), root.join("scratch"), root.join("home"), root.join("bin"));
    for d in [&ws, &cfg, &state, &scratch, &home, &bin] {
        std::fs::create_dir_all(d).unwrap();
    }
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, true).unwrap();
    let fake_script = root.join("fake.script");
    std::fs::write(&fake_script, "read-key\n").unwrap();
    let agents = if agents.is_null() { json!([fake_agent(&fake_script)]) } else { agents };
    let mut settings = json!({ "ferrum.agent.terminalAgents": agents });
    if let (Some(s), Some(x)) = (settings.as_object_mut(), extra_settings.as_object()) {
        for (k, v) in x {
            s.insert(k.clone(), v.clone());
        }
    }
    let user = cfg.join("settings.json");
    std::fs::write(&user, settings.to_string()).unwrap();
    Env { dir, ws, user, cfg, state, scratch, home, bin, fake_script }
}

/// The fixed Terminal entry's agent id (`terminal_agent::SHELL_ID`).
pub const SHELL_ID: &str = "term:_shell";

/// A world for the Terminal entry (Terminal in chat):
/// its USER settings name the fake as the shell by its absolute path
/// (`terminal.integrated.shell.linux`) with [`Env::fake_script`] as its argument
/// (`shellArgs.linux`), and no terminal agent is defined. The user's own settings are the only
/// way a test chooses the program: there is no hook for it in the product.
pub fn shell_env() -> Env {
    shell_env_with(json!({}))
}

/// [`shell_env`] with more user settings merged over (a `null` value removes that key, e.g.
/// `"terminal.integrated.shell.linux": null` for `$SHELL`).
pub fn shell_env_with(extra_settings: Value) -> Env {
    let e = env_with(json!([]), json!({}));
    let mut settings = json!({
        "terminal.integrated.shell.linux": FAKE_TERM,
        "terminal.integrated.shellArgs.linux": [e.fake_script.to_string_lossy()],
    });
    if let (Some(s), Some(x)) = (settings.as_object_mut(), extra_settings.as_object()) {
        for (k, v) in x {
            match v.is_null() {
                true => s.remove(k),
                false => s.insert(k.clone(), v.clone()),
            };
        }
    }
    std::fs::write(&e.user, settings.to_string()).unwrap();
    e
}

/// The script lines that choose the Terminal entry and wait until chat 0 runs (no dialog, no
/// folder question: nothing to answer).
pub fn open_terminal() -> String {
    format!("cmd agent.test.welcome {{\"do\": \"pick\", \"agent\": \"{SHELL_ID}\"}}\n{START_FAKE}")
}

/// [`env`] with the feature Terminal agents switched off by its own key (Agents on).
pub fn env_feature_off() -> Env {
    env_with(Value::Null, json!({ "ferrum.features.terminalAgents": false }))
}

/// [`env`] with Agents switched off: Terminal agents is off in effect, its own switch on.
pub fn env_agents_off() -> Env {
    env_with(Value::Null, json!({ "ferrum.features.agents": false }))
}

/// A new script file for the fake (one step per line); returns its path.
pub fn script_file(e: &Env, steps: &str) -> PathBuf {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let p = e.dir.path().join(format!("steps-{}.script", N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    std::fs::write(&p, steps).unwrap();
    p
}

/// The interpreter + script case: a script `<root>/<name>-script` that starts with
/// `#!/usr/bin/env <name>` (and holds the fake's steps, `read-key`), and a private PATH
/// directory (`e.bin`) holding `<name>` as a link to the fake. Returns the script, to be the
/// agent's `command` with `e.bin` first on the editor's PATH (it is).
#[cfg(unix)]
pub fn env_script_wrapper(e: &Env, interpreter_name: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    std::os::unix::fs::symlink(FAKE_TERM, e.bin.join(interpreter_name)).unwrap();
    let script = e.dir.path().join(format!("{interpreter_name}-script"));
    std::fs::write(&script, format!("#!/usr/bin/env {interpreter_name}\nread-key\n")).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

/// The editor in scripted mode on the workspace: `script`, then a dump of its state, which
/// is returned. The run must end with exit code 0.
pub fn run(e: &Env, script: &str) -> Value {
    run_args(e, script, &[], &[])
}

/// [`run`] in Agent Mode (`--agent`).
pub fn run_agent_mode(e: &Env, script: &str) -> Value {
    run_args(e, script, &["--agent"], &[])
}

/// [`run`] with extra command-line options and extra environment variables of the editor.
pub fn run_args(e: &Env, script: &str, opts: &[&str], extra_env: &[(&str, &str)]) -> Value {
    let dump = e.dir.path().join("dump.json");
    let _ = std::fs::remove_file(&dump);
    let script_path = e.dir.path().join("script.txt");
    std::fs::write(&script_path, format!("{script}dump-state {}\n", dump.display())).unwrap();
    let (code, out) = run_raw(e, &script_path, opts, extra_env);
    assert_eq!(code, 0, "{out}");
    serde_json::from_str(&std::fs::read_to_string(&dump).unwrap_or_else(|err| panic!("no dump ({err}): {out}"))).expect("the dump is JSON")
}

/// The editor with the cleared environment; (exit code, stdout + stderr). Capped in time by
/// `common::output` (a hang is killed and fails the test with what it printed).
pub fn run_raw(e: &Env, script_path: &Path, opts: &[&str], extra_env: &[(&str, &str)]) -> (i32, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--script").arg(script_path).args(opts).arg(&e.ws);
    cmd.env_clear()
        .env("PATH", test_path(e))
        .env("HOME", &e.home)
        .env("USERPROFILE", &e.home)
        .env("LANG", "C.UTF-8")
        .env("SHELL", "/bin/sh")
        .env("XDG_CONFIG_HOME", e.dir.path().join("xdg-config"))
        .env("XDG_DATA_HOME", e.dir.path().join("xdg"))
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", &e.state)
        .env("FERRUM_SCRATCH_DIR", &e.scratch)
        .env("FERRUM_LOG", "warn")
        .env("FERRUM_ROUTINES_OS_LOG", e.dir.path().join("os.log"));
    // Windows: what a process cannot run without (no value of the real profile or home)
    #[cfg(windows)]
    for k in ["SystemRoot", "windir", "SystemDrive", "ComSpec", "PATHEXT"] {
        if let Some(v) = std::env::var_os(k) {
            cmd.env(k, v);
        }
    }
    #[cfg(windows)]
    cmd.env("TEMP", e.dir.path()).env("TMP", e.dir.path());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = common::output(&mut cmd);
    (out.status.code().unwrap_or(-1), format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

/// The editor's `PATH`: [`Env::bin`] first, then the system's program folders (Unix:
/// `/usr/bin:/bin`; Windows: `System32` and the Windows folder).
pub fn test_path(e: &Env) -> String {
    #[cfg(unix)]
    let rest: Vec<PathBuf> = vec!["/usr/bin".into(), "/bin".into()];
    #[cfg(not(unix))]
    let rest: Vec<PathBuf> = std::env::var_os("SystemRoot").map(PathBuf::from).map(|r| vec![r.join("System32"), r]).unwrap_or_default();
    let mut all = vec![e.bin.clone()];
    all.extend(rest);
    std::env::join_paths(all).expect("a PATH").to_string_lossy().into_owned()
}

/// `/agent/terminal/chats/i` of a dump.
pub fn chat(st: &Value, i: usize) -> &Value {
    &st["agent"]["terminal"]["chats"][i]
}

/// Asserts that nothing of the dump holds the canary word.
pub fn no_canary(st: &Value) {
    let text = st.to_string();
    assert!(!text.contains(CANARY), "the dump holds {CANARY}");
}

/// The text of `path` once it exists (and is not empty), within [`DEADLINE`].
pub fn wait_file(path: &Path) -> Option<String> {
    let end = Instant::now() + DEADLINE;
    loop {
        if let Ok(s) = std::fs::read_to_string(path)
            && !s.is_empty()
        {
            return Some(s);
        }
        if Instant::now() >= end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Whether process `pid` has ended (a zombie counts: it runs nothing) within `within`.
#[cfg(unix)]
pub fn pid_gone(pid: u32, within: Duration) -> bool {
    let end = Instant::now() + within;
    loop {
        if !alive(pid) {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(unix)]
fn alive(pid: u32) -> bool {
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        // "pid (comm) S ...": comm may hold spaces and parentheses, the state follows the last ')'.
        return stat.rsplit_once(')').and_then(|(_, rest)| rest.trim_start().chars().next()) != Some('Z');
    }
    if Path::new("/proc/self").exists() {
        return false;
    }
    // no /proc (macOS)
    // SAFETY: signal 0 only checks.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) }
}

/// SIGKILL every process whose command line names a file under `root` (a fake of this world
/// is started with a script from there). The temporary folder is unique to its test, so
/// nothing else matches. A no-op without `/proc`.
#[cfg(unix)]
pub fn kill_leftovers(root: &Path) {
    let Ok(dir) = std::fs::read_dir("/proc") else { return };
    let needle = root.to_string_lossy().into_owned().into_bytes();
    let me = std::process::id();
    for entry in dir.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        if pid == me {
            continue;
        }
        let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else { continue };
        if cmdline.windows(needle.len()).any(|w| w == needle.as_slice()) {
            // SAFETY: a process of this test's own temporary world.
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        }
    }
}

/// Not built without `/proc` and signals: Windows ends a terminal's processes with its Job
/// Object when the editor exits.
#[cfg(not(unix))]
pub fn kill_leftovers(_root: &Path) {}
