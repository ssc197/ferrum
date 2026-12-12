//! Energy tests: the real `ferrum` binary in scripted headless mode, counting the frames
//! the windowed app would paint (`/redraws`) and background wakes (`/wakes`).
//! A scripted `wait` is an observation window, not a synchronisation sleep.

mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
    fake_cfg: PathBuf,
}

const FAKE: &str = env!("CARGO_BIN_EXE_ferrum-fake-lsp");

fn env(trusted: bool, fake: Value) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    // Canonical (Windows: %TEMP% may be an 8.3 short path (`NAME~1`)).
    let root = ferrum_platform::paths::canonicalize(dir.path()).expect("tempdir");
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, trusted).unwrap();
    std::fs::write(
        cfg.join("settings.json"),
        json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } }).to_string(),
    )
    .unwrap();
    let fake_cfg = root.join("fake.json");
    std::fs::write(&fake_cfg, fake.to_string()).unwrap();
    Env { _dir: dir, root, ws, cfg, fake_cfg }
}

fn run(e: &Env, script: &str, args: &[&str]) -> (i32, String) {
    run_with(e, script, args, &[])
}

fn run_with(e: &Env, script: &str, args: &[&str], envs: &[(&str, &str)]) -> (i32, String) {
    let script_path = e.root.join("script.txt");
    std::fs::write(&script_path, script).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render")
        .arg("--script")
        .arg(&script_path)
        .args(args)
        .env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", std::path::Path::new(&e.cfg).join("state"))
        .env("FERRUM_LOG", "warn")
        .env("FERRUM_FAKE_LSP", &e.fake_cfg);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = common::output(&mut cmd);
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stderr).into_owned())
}

fn state(e: &Env, name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(e.root.join(name)).unwrap_or_default()).unwrap_or(Value::Null)
}

fn dump(e: &Env, name: &str) -> String {
    format!("dump-state {}\n", e.root.join(name).display())
}

fn p(path: &Path) -> String {
    // Windows: `ws.join("src/main.rs")` keeps the `/`; the app reports native separators.
    let s = path.to_string_lossy().into_owned();
    if cfg!(windows) { s.replace('/', "\\") } else { s }
}

fn git(dir: &Path, args: &[&str]) {

    // Windows: Git for Windows usually has core.autocrlf=true globally; test repos use LF.

    if cfg!(windows) && args.first() == Some(&"init") && !args.contains(&"--bare") {

        let _ = std::process::Command::new("git").arg("-C").arg(dir).args(args).output();

        let _ = std::process::Command::new("git").arg("-C").arg(dir).args(["config", "core.autocrlf", "false"]).output();

    }
    let o = Command::new("git").args(args).current_dir(dir).output().unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
}

fn repo(ws: &Path) {
    git(ws, &["init", "-q", "-b", "master"]);
    git(ws, &["config", "user.name", "T"]);
    git(ws, &["config", "user.email", "t@e"]);
    git(ws, &["config", "commit.gpgsign", "false"]);
}

#[test]
fn idle_app_with_a_folder_open_never_redraws() {
    let e = env(false, json!({}));
    std::fs::write(e.ws.join("a.txt"), "hello\n").unwrap();
    std::fs::write(e.ws.join("src/b.txt"), "world\n").unwrap();
    let s = format!("blur\nsettle\n{}wait 2000\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, err) = run(&e, &s, &[&p(&e.ws), &p(&e.ws.join("a.txt"))]);
    assert_eq!(code, 0, "{err}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(a["redraws"], b["redraws"], "idle app repainted: {} -> {}", a["redraws"], b["redraws"]);
    assert!(a["redraws"].as_u64().is_some());
}

/// A source file open with no language server installed costs nothing once the start is over:
/// no wake and no frame (the server is looked for once; there is no retry timer).
#[test]
fn a_source_file_without_its_language_server_idles_at_zero() {
    let e = env(true, json!({}));
    std::fs::write(e.cfg.join("settings.json"), json!({ "ferrum.lsp.servers": { "rust": { "command": "/nonexistent/ferrum-no-such-server", "args": [] } } }).to_string()).unwrap();
    std::fs::write(e.ws.join("src/main.rs"), "fn main() {\n    println!(\"hi\");\n}\n").unwrap();
    let s = format!("settle\nwait 1500\nsettle\n{}wait 3000\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, err) = run(&e, &s, &[&p(&e.ws), &p(&e.ws.join("src/main.rs"))]);
    assert_eq!(code, 0, "{err}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(a["redraws"], b["redraws"], "an idle window repainted: {} -> {}", a["redraws"], b["redraws"]);
    assert_eq!(a["wakes"], b["wakes"], "an idle window was woken: {} -> {}", a["wakes"], b["wakes"]);
    assert!(a["wakes"].as_u64().is_some());
}

#[test]
fn identical_git_states_and_unrelated_fs_events_do_not_redraw() {
    let e = env(false, json!({}));
    repo(&e.ws);
    std::fs::write(e.ws.join(".gitignore"), "noise.log\n").unwrap();
    std::fs::write(e.ws.join("a.txt"), "hello\n").unwrap();
    std::fs::write(e.ws.join("noise.log"), "0\n").unwrap();
    git(&e.ws, &["add", "-A"]);
    git(&e.ws, &["commit", "-qm", "i"]);
    let noise = p(&e.ws.join("noise.log"));
    // Wait for startup work by its effects, not for a time (process start, a Defender scan or
    // machine load decide how long it takes): the branch item (first refresh) and the open
    // document's gutter diff (computed after it) must both have landed.
    let mut s = format!(
        "blur\nwait-for 30000 /statusById/status.scm.branch != null\nwait-for 30000 /scm/gutter/0/fresh == true\nsettle\n{}",
        dump(&e, "a.json")
    );
    for i in 0..6 {
        s += &format!("write-file {noise} {i}\\n\nwait 150\n");
    }
    s += &format!("wait 400\n{}", dump(&e, "b.json"));
    let (code, err) = run(&e, &s, &[&p(&e.ws), &p(&e.ws.join("a.txt"))]);
    assert_eq!(code, 0, "{err}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert!(b["wakes"].as_u64() > a["wakes"].as_u64(), "the noise must have reached the app");
    assert_eq!(a["redraws"], b["redraws"], "unrelated fs events repainted");
}

#[test]
fn lsp_log_and_unchanged_progress_do_not_redraw_but_a_status_change_does() {
    let log = json!({"send": {"jsonrpc": "2.0", "method": "window/logMessage", "params": {"type": 3, "message": "noise"}}});
    let rep = json!({"send": {"jsonrpc": "2.0", "method": "$/progress", "params": {"token": "t", "value": {"kind": "report", "message": "same"}}}});
    let mut actions = vec![json!({"send": {"jsonrpc": "2.0", "method": "$/progress", "params": {"token": "t", "value": {"kind": "begin", "title": "Indexing", "message": "same"}}}})];
    for i in 0..40 {
        let mut l = log.clone();
        if i == 0 {
            l["delay_ms"] = json!(400);
        }
        actions.push(l);
    }
    for _ in 0..40 {
        actions.push(rep.clone());
    }
    actions.push(json!({"delay_ms": 100, "send": {"jsonrpc": "2.0", "method": "$/progress", "params": {"token": "t", "value": {"kind": "end"}}}}));
    let e = env(true, json!({ "caps": { "codeActionProvider": null }, "on": { "textDocument/didOpen": actions } }));
    std::fs::write(e.ws.join("src/main.rs"), "fn main() {}\n").unwrap();
    // Begin makes the status text change (a legitimate frame); the 80 noise messages that
    // follow change nothing visible; End changes the text back (exactly one more frame).
    let s = format!(
        "blur\nwait-for 10000 /lsp/servers/0/progress != []\n{}wait-for 10000 /lsp/servers/0/progress == []\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, err) = run(&e, &s, &[&p(&e.ws), &p(&e.ws.join("src/main.rs"))]);
    assert_eq!(code, 0, "{err}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    let (ra, rb) = (a["redraws"].as_u64().unwrap(), b["redraws"].as_u64().unwrap());
    assert!(b["wakes"].as_u64() > a["wakes"].as_u64());
    assert_eq!(rb - ra, 1, "expected exactly the End frame: redraws {ra} -> {rb}");
}

/// A healthy language server attached for a (simulated) day of idling: the supervisor keeps
/// sampling on its own thread (its sample counter moves) but never wakes the UI, so `wakes`
/// and `redraws` stay exactly where they were. The supervisors' clock is the simulated one
/// (`advance-lsp-clock`), the same seam the ferrum-lsp tests use.
#[test]
fn a_healthy_idle_language_server_costs_no_wakes_or_redraws_over_a_simulated_day() {
    let e = env(true, json!({ "caps": { "codeActionProvider": null } }));
    std::fs::write(e.ws.join("src/main.rs"), "fn main() {}\n").unwrap();
    let mut s = format!("blur\nsettle\nwait-for 10000 /lsp/servers/0/status == \"Ready\"\nadvance-lsp-clock 120\nsettle\n{}", dump(&e, "a.json"));
    for _ in 0..24 {
        s += "advance-lsp-clock 3600\n";
    }
    s += &format!("wait 300\n{}", dump(&e, "b.json"));
    let (code, err) = run_with(&e, &s, &[&p(&e.ws), &p(&e.ws.join("src/main.rs"))], &[("FERRUM_LSP_SIM_CLOCK", "1")]);
    assert_eq!(code, 0, "{err}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    let (sa, sb) = (&a["lsp"]["supervision"]["sampler"], &b["lsp"]["supervision"]["sampler"]);
    assert_eq!(sb["registered"], 1, "the server is supervised: {sb}");
    assert!(sb["samples"].as_u64() > sa["samples"].as_u64(), "the sampler ran over the day: {sa} -> {sb}");
    assert_eq!(sa["wakes"], sb["wakes"], "the sampler woke the UI for a healthy server: {sa} -> {sb}");
    assert_eq!(a["wakes"], b["wakes"], "wakes {} -> {}", a["wakes"], b["wakes"]);
    assert_eq!(a["redraws"], b["redraws"], "redraws {} -> {}", a["redraws"], b["redraws"]);
    assert_eq!(b["lsp"]["servers"][0]["status"], "Ready");
}

#[test]
fn a_save_costs_no_git_content_reads_for_other_documents() {
    let e = env(false, json!({}));
    repo(&e.ws);
    for n in ["a", "b", "c", "d"] {
        std::fs::write(e.ws.join(format!("{n}.txt")), format!("{n}\n")).unwrap();
    }
    git(&e.ws, &["add", "-A"]);
    git(&e.ws, &["commit", "-qm", "i"]);
    let files: Vec<String> = ["a", "b", "c", "d"].iter().map(|n| p(&e.ws.join(format!("{n}.txt")))).collect();
    let mut args: Vec<&str> = vec![];
    let ws = p(&e.ws);
    args.push(&ws);
    for f in &files {
        args.push(f);
    }
    // After the four gutters are computed: edit + save `d` (the active tab).
    let s = format!(
        "settle\nwait-for 10000 /scm/gutter >= 4\n{}key ctrl+end\ntype x\nkey ctrl+s\nwait-for 10000 /active/dirty == false\nwait 600\nsettle\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, err) = run(&e, &s, &args);
    assert_eq!(code, 0, "{err}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    let (ra, rb) = (a["scm"]["gitContentReads"].as_u64().unwrap(), b["scm"]["gitContentReads"].as_u64().unwrap());
    assert!(ra >= 4, "initial gutters read HEAD once per file: {a}");
    assert!(rb - ra <= 1, "a save re-read HEAD content for {} files", rb - ra);
}

/// Energy budget (roadmap 7): a window that hosts a session nobody has joined
/// yet (the listener waiting in `accept`) costs no wake and no redraw while idle, also
/// across a long wait.
#[test]
fn an_idle_hosted_session_with_nobody_joined_costs_nothing() {
    let e = env(true, json!({}));
    std::fs::write(e.ws.join("a.txt"), "hello\n").unwrap();
    let link = e.root.join("link.txt");
    let s = format!(
        "settle\ncmd ferrum.collab.start {{\"linkFile\": \"{}\"}}\nwait-for 10000 /collab/role == \"host\"\ncmd notifications.clearAll\nblur\nsettle\nwait 300\n{}wait 3000\n{}",
        link.display().to_string().replace('\\', "\\\\"),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, err) = run_with(&e, &s, &[&p(&e.ws)], &[("FERRUM_TEST_COLLAB", "1")]);
    assert_eq!(code, 0, "{err}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(a["collab"]["role"], "host");
    assert_eq!(a["wakes"], b["wakes"], "wakes while hosting idle: {} -> {}", a["wakes"], b["wakes"]);
    assert_eq!(a["redraws"], b["redraws"], "redraws while hosting idle: {} -> {}", a["redraws"], b["redraws"]);
}
