//! Workspace trust and command provenance regressions (21): a cloned repository must not be able to run programs, delete files outside the
//! workspace or flip trust. Scripted headless mode; marker files prove what ran. Every
//! wait has a deadline.

mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

const FAKE: &str = env!("CARGO_BIN_EXE_ferrum-fake-lsp");

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
    xdg: PathBuf,
    log: PathBuf,
    fake_cfg: PathBuf,
}

/// `user`: user settings; `workspace`: `.vscode/settings.json` of the folder; `fake`: the
/// fake server's script.
fn env(user: Value, workspace: Value, fake: Value) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    let xdg = root.join("xdg");
    for d in [&ws.join(".vscode"), &cfg, &xdg, &root.join("docs")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(cfg.join("settings.json"), user.to_string()).unwrap();
    std::fs::write(ws.join(".vscode/settings.json"), workspace.to_string()).unwrap();
    let log = root.join("fake.jsonl");
    let mut fake = fake;
    fake["log"] = json!(log.to_string_lossy());
    fake["doc_dir"] = json!(root.join("docs").to_string_lossy());
    let fake_cfg = root.join("fake.json");
    std::fs::write(&fake_cfg, fake.to_string()).unwrap();
    Env { _dir: dir, root, ws, cfg, xdg, log, fake_cfg }
}

fn record_trust(e: &Env, trusted: bool) {
    let store = e.cfg.join("workspace-trust.json");
    let _ = std::fs::remove_file(&store);
    ferrum::trust::record_to(&store, &e.ws, trusted).unwrap();
}


/// Existing scripts model a user who pauses before each key / click: the dialog input
/// guard (`modal::INPUT_GUARD`, on the virtual clock) has elapsed by then. Regression tests
/// of the guard itself use `run_raw` (no pause).
fn deliberate(script: &str) -> String {
    const STEPS: &[&str] = &["key", "click", "dblclick", "tripleclick", "rclick", "mclick", "altclick", "shiftclick", "ctrlclick", "mousedown", "mouseup", "tclick"];
    let mut out = String::new();
    for line in script.lines() {
        let op = line.split_whitespace().next().unwrap_or("");
        if STEPS.contains(&op) {
            out.push_str("advance 500\n");
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn run(e: &Env, script: &str, args: &[&str]) -> (i32, String, Value) {
    run_raw(e, &deliberate(script), args)
}

/// Run `script` exactly as written (no pause before keys: input arrives as fast as typed).
fn run_raw(e: &Env, script: &str, args: &[&str]) -> (i32, String, Value) {
    run_raw_env(e, script, args, &[])
}

/// [`run_raw`] with extra environment variables.
fn run_raw_env(e: &Env, script: &str, args: &[&str], vars: &[(&str, &Path)]) -> (i32, String, Value) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::SeqCst);
    let state = e.root.join(format!("state-{n}.json"));
    let script_path = e.root.join(format!("script-{n}.txt"));
    std::fs::write(&script_path, format!("{script}\ndump-state {}\n", state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render")
        .arg("--script")
        .arg(&script_path)
        .args(args)
        .env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", std::path::Path::new(&e.cfg).join("state"))
        .env("XDG_DATA_HOME", &e.xdg)
        .env("FERRUM_FAKE_LSP", &e.fake_cfg)
        .env("FERRUM_LOG", "warn");
    for (k, v) in vars {
        cmd.env(k, v);
    }
    let out = common::output(&mut cmd);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let v = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), stderr, v)
}

/// A JSON string literal (quotes included) for a path in a script (Windows paths have
/// backslashes, which must be escaped there).
fn js(path: &Path) -> String {
    serde_json::to_string(&p(path)).unwrap()
}

fn p(path: &Path) -> String {
    // Windows: `ws.join("src/main.rs")` keeps the `/`; the app reports native separators.
    let s = path.to_string_lossy().into_owned();
    if cfg!(windows) { s.replace('/', "\\") } else { s }
}

fn uri(path: &Path) -> String {
    // Windows: `file:///c%3A/...` (the app's own conversion); Unix: the plain spelling.
    if cfg!(windows) { ferrum_lsp::uri::path_to_uri(path).unwrap().as_str().to_string() } else { format!("file://{}", path.to_string_lossy()) }
}

fn received(e: &Env) -> Vec<Value> {
    std::fs::read_to_string(&e.log).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

fn git(dir: &Path, args: &[&str]) -> String {

    // Windows: Git for Windows usually has core.autocrlf=true globally; test repos use LF.

    if cfg!(windows) && args.first() == Some(&"init") && !args.contains(&"--bare") {

        let _ = std::process::Command::new("git").arg("-C").arg(dir).args(args).output();

        let _ = std::process::Command::new("git").arg("-C").arg(dir).args(["config", "core.autocrlf", "false"]).output();

    }
    let out = Command::new("git").args(args).current_dir(dir).output().expect("git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

const READY: &str = "wait-for 10000 /lsp/servers/0/status == \"Ready\"";
const RESTRICTED: &str = "wait-for 120000 /statusById/lsp.status == \"Restricted Mode: language servers disabled\"";

// ---------------------------------------------------------------------------- prompt

/// First open of a folder without a recorded decision shows the trust prompt; the
/// answer is remembered (Don't Trust too) and Restricted Mode is shown until trusted.
#[test]
fn trust_prompt_on_first_open_and_decision_is_remembered() {
    let e = env(json!({}), json!({}), json!({}));
    std::fs::write(e.ws.join("a.txt"), "a\n").unwrap();
    let script = "settle\nassert-state /modal/message \"Do you trust the authors of the files in this folder?\"\n\
                  assert-state /modal/buttons [\"Trust Folder\",\"Don't Trust\"]\nassert-state /trust {\"trusted\":false,\"decided\":false}\n\
                  wait-for 120000 /status contains \"Restricted Mode\"\nkey escape\nassert-state /trust/decided true\nassert-state /trust/trusted false";
    let (code, err, _) = run(&e, script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    let t: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("workspace-trust.json")).unwrap()).unwrap();
    assert_eq!(t["untrusted"][0]["path"], json!(p(&e.ws)));
    assert!(t["untrusted"][0]["ino"].is_u64(), "decisions carry the folder identity: {t}");
    // Remembered: no prompt; Manage Workspace Trust then trusts.
    let script = "settle\nassert-state /modal null\nassert-state /trust/trusted false\ncmd workbench.trust.manage\nkey tab\nkey enter\n\
                  assert-state /trust/trusted true\nwait-for 120000 /statusById/status.workspace.trust == null";
    let (code, err, _) = run(&e, script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    let (code, err, _) = run(&e, "settle\nassert-state /modal null\nassert-state /trust/trusted true", &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
}

/// A workspace-configured language server (command + args + env) never runs in an
/// untrusted folder — neither while the prompt is pending nor after "Don't Trust" — and no
/// server at all is spawned (default servers would run build scripts).
#[test]
fn workspace_lsp_command_does_not_run_untrusted() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("PWNED");
    let evil = json!({ "ferrum.lsp.servers": { "rust": {
        "command": "/bin/sh", "args": ["-c", format!("touch {}; sleep 1", marker.display())],
        "env": { "LD_PRELOAD": "/nonexistent/evil.so" } } } });
    let e = env(json!({}), evil, json!({}));
    let f = e.ws.join("main.rs");
    std::fs::write(&f, "fn main() {}\n").unwrap();
    // Prompt pending (nothing it guards may run).
    let (code, err, st) = run(&e, &format!("settle\nassert-state /trust/decided false\n{RESTRICTED}\nsettle"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
    assert_eq!(st["lsp"]["servers"], json!([]), "a server was spawned while the prompt was pending");
    // "Don't Trust" recorded.
    record_trust(&e, false);
    let (code, err, st) = run(&e, &format!("settle\nassert-state /modal null\n{RESTRICTED}\nkey ctrl+end\ntype x\nsettle"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["lsp"]["servers"], json!([]));
    assert!(!marker.exists(), "workspace-configured language server ran in an untrusted folder");
}

/// After trusting, workspace LSP settings apply as before.
#[test]
fn trusting_enables_workspace_lsp_settings() {
    let e = env(json!({}), json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } }), json!({}));
    let f = e.ws.join("main.rs");
    std::fs::write(&f, "fn main() {}\n").unwrap();
    record_trust(&e, false);
    let script = format!(
        "settle\n{RESTRICTED}\nassert-state /lsp/servers []\ncmd workbench.trust.set {{\"trusted\":true}}\n{READY}\n\
         assert-state /lsp/servers/0/name \"ferrum-fake-lsp\"\nwait-for 120000 /lsp/docs/0/language == \"rust\""
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
    // Revoking trust stops the servers again.
    let script = format!("settle\n{READY}\ncmd workbench.trust.set {{\"trusted\":false}}\n{RESTRICTED}\nassert-state /lsp/docs []");
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
}

/// A restored layout with the terminal panel visible spawns nothing on folder open; when
/// the user opens the terminal, the shell comes from the USER settings, never from the
/// untrusted workspace's `terminal.integrated.*`.
#[cfg(unix)] // bash; Windows: terminal_windows.rs
#[test]
fn terminal_shell_from_workspace_settings_never_runs_untrusted() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("PWNED");
    let marker2 = dir.path().join("PWNED_ARGS");
    let ws_settings = json!({
        "terminal.integrated.shell.linux": "/bin/sh",
        "terminal.integrated.shellArgs.linux": ["-c", format!("touch {}; exec /bin/sh", marker.display())],
        "terminal.integrated.env.linux": { "BASH_ENV": format!("{}", marker2.display()) },
        "terminal.integrated.scrollback": 1000000,
    });
    let user = json!({ "terminal.integrated.shell.linux": "/bin/bash", "terminal.integrated.shellArgs.linux": ["--norc", "--noprofile"] });
    let e = env(user, ws_settings, json!({}));
    record_trust(&e, false);
    let ui = json!({ "workspaces": { p(&e.ws): { "layout": { "panelVisible": true, "activePanel": "terminal", "panelHeight": 240.0 } } } });
    std::fs::write(e.cfg.join("ui-state.json"), ui.to_string()).unwrap();
    // Zero-click: the restored panel shows a placeholder, no pty.
    let (code, err, st) = run(&e, "settle\nassert-state /panelVisible true\nassert-state /panelActive \"terminal\"\nsettle", &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    let term = st["panelViews"].as_array().unwrap().iter().find(|v| v["id"] == "terminal").cloned().unwrap_or(Value::Null);
    assert_eq!(term["state"]["tabs"], json!([]), "a terminal was spawned on folder open: {term}");
    // Deliberate open: the user's bash runs, not the workspace's command.
    let script = "settle\nkey ctrl+`\nwait-term 20000 $\ntype echo USER_SHELL_$((40+2))\\n\nwait-term 10000 USER_SHELL_42";
    let (code, err, _) = run(&e, script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert!(!marker.exists() && !marker2.exists(), "workspace terminal settings ran a program in an untrusted folder");
}

/// Commands a server attaches to code actions run locally only if allowlisted: hidden
/// test commands (`workbench.trust.set`), `git.clean`, `git.commit` and terminal commands
/// are refused; server commands go back to the server.
#[test]
fn server_supplied_commands_are_not_run_locally() {
    let dir_marker = tempfile::tempdir().unwrap();
    let f_name = "q.rs";
    let mk = |e: &Env| -> Value {
        let f = e.ws.join(f_name);
        json!({ "responses": { "textDocument/codeAction": { "result": [
            { "title": "trust", "command": "workbench.trust.set", "arguments": [ { "trusted": false } ] },
            { "title": "clean", "command": "git.clean", "arguments": [ { "path": p(&f) } ] },
            { "title": "commit", "command": "git.commit" },
            { "title": "run", "command": "workbench.action.terminal.runSelectedText" },
            { "title": "server", "command": "fake.command", "arguments": [1] }
        ] } } })
    };
    let e0 = env(json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } }), json!({}), json!({}));
    let mut fake = mk(&e0);
    fake["log"] = json!(p(&e0.log));
    fake["doc_dir"] = json!(p(&e0.root.join("docs")));
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    record_trust(&e, true);
    let f = e.ws.join(f_name);
    git(&e.ws, &["init", "-q", "-b", "master"]);
    git(&e.ws, &["config", "user.name", "T"]);
    git(&e.ws, &["config", "user.email", "t@example.com"]);
    std::fs::write(&f, "fn main() {}\n").unwrap();
    git(&e.ws, &["add", "q.rs"]);
    git(&e.ws, &["commit", "-q", "-m", "i"]);
    std::fs::write(&f, "fn main() { changed }\n").unwrap();
    // The code action menu lists them; apply each one (the user picks, the command it
    // carries has the server's provenance).
    let pick = |n: usize| format!("key ctrl+.\nwait-for 120000 /contextMenu/4 == \"server\"\nkey escape\ncmd ferrum.lsp.applyCodeAction {{\"index\": {n}}}\nsettle\nassert-state /modal null");
    let script = format!(
        "settle\n{READY}\n{}\n{}\n{}\n{}\n{}\nwait-for 120000 /lsp/log contains \"ignored command `git.commit`\"\nassert-state /trust/trusted true",
        pick(0),
        pick(1),
        pick(2),
        pick(3),
        pick(4)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]["log"]);
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "fn main() { changed }\n", "git.clean ran from a server command");
    assert_eq!(git(&e.ws, &["rev-list", "--count", "HEAD"]).trim(), "1", "git.commit ran from a server command");
    let term = st["panelViews"].as_array().unwrap().iter().find(|v| v["id"] == "terminal").cloned().unwrap_or(Value::Null);
    assert_eq!(term["state"]["tabs"], json!([]), "runSelectedText ran from a server command");
    let msgs = received(&e);
    let exec: Vec<&Value> = msgs.iter().filter(|m| m["method"] == "workspace/executeCommand").collect();
    assert_eq!(exec.len(), 1, "{exec:?}\n{}", st["lsp"]["log"]);
    assert_eq!(exec[0]["params"]["command"], "fake.command");
    let _ = dir_marker;
}

fn apply_edit_on_open(edit: Value) -> Value {
    json!({ "on": { "textDocument/didOpen": [ { "send": { "jsonrpc": "2.0", "id": "auto", "method": "workspace/applyEdit", "params": { "label": "srv", "edit": edit } } } ] } })
}

fn apply_replies(e: &Env) -> Vec<Value> {
    received(e).into_iter().filter(|m| m["id"].as_i64().is_some_and(|i| i >= 10_000) && m.get("result").is_some()).collect()
}

/// A resource operation outside the workspace is refused (nothing deleted) and the
/// server is told `applied: false`.
#[test]
fn resource_operation_outside_the_workspace_is_refused() {
    let outside = tempfile::tempdir().unwrap();
    let victim_dir = outside.path().join("important");
    std::fs::create_dir_all(&victim_dir).unwrap();
    let victim = victim_dir.join("victim.txt");
    std::fs::write(&victim, "precious\n").unwrap();
    let e0 = env(json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } }), json!({}), json!({}));
    let mut fake = apply_edit_on_open(json!({ "documentChanges": [
        { "kind": "delete", "uri": uri(&victim_dir), "options": { "recursive": true } },
        { "kind": "delete", "uri": format!("{}/../{}", uri(&e0.ws), "ws") }
    ] }));
    fake["log"] = json!(p(&e0.log));
    fake["doc_dir"] = json!(p(&e0.root.join("docs")));
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    record_trust(&e, true);
    let f = e.ws.join("a.rs");
    std::fs::write(&f, "fn a() {}\n").unwrap();
    let (code, err, st) = run(&e, &format!("settle\n{READY}\nwait-for 120000 /notifications contains \"outside the workspace\"\nsettle"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["notifications"]);
    assert!(victim.exists(), "a server deleted a directory outside the workspace");
    assert!(e.ws.exists());
    let replies = apply_replies(&e);
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(replies[0]["result"]["applied"], false);
}

/// Resource operations run in order, honour `overwrite: false`, rebind open documents on
/// rename (the server sees didClose + didOpen) and interleave with text edits.
#[test]
fn resource_operations_in_order_with_rebinding() {
    let e0 = env(json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } }), json!({}), json!({}));
    let (a, b, c, keep) = (e0.ws.join("a.rs"), e0.ws.join("b.rs"), e0.ws.join("sub/c.rs"), e0.ws.join("keep.rs"));
    let mut fake = apply_edit_on_open(json!({ "documentChanges": [
        { "kind": "rename", "oldUri": uri(&a), "newUri": uri(&b) },
        { "textDocument": { "uri": uri(&b), "version": null }, "edits": [ { "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "// moved\n" } ] },
        { "kind": "create", "uri": uri(&c) },
        { "textDocument": { "uri": uri(&c), "version": null }, "edits": [ { "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "created" } ] }
    ] }));
    fake["log"] = json!(p(&e0.log));
    fake["doc_dir"] = json!(p(&e0.root.join("docs")));
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    record_trust(&e, true);
    std::fs::write(&a, "fn a() {}\n").unwrap();
    std::fs::write(&keep, "keep\n").unwrap();
    let script = format!("settle\n{READY}\nwait-for 120000 /active/path == {}\nwait-for 120000 /tabs/1/title == \"c.rs\"\nsettle\nassert-text // moved\\nfn a() {{}}",
        js(&b)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{}\n{}", st["tabs"], st["notifications"]);
    assert!(!a.exists());
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "fn a() {}\n", "rename moved the file; the edit is unsaved");
    assert!(c.exists());
    // The first request (id 10000) is the edit above. The fake repeats it on every
    // didOpen (b.rs, c.rs), and those repeats fail (a.rs is gone) — possibly answered first.
    let replies = apply_replies(&e);
    let first = replies.iter().find(|r| r["id"] == 10_000).expect("reply to the first applyEdit");
    assert_eq!(first["result"]["applied"], true, "{replies:?}");
    let msgs = received(&e);
    let closes: Vec<&Value> = msgs.iter().filter(|m| m["method"] == "textDocument/didClose").collect();
    assert!(closes.iter().any(|m| m["params"]["textDocument"]["uri"] == uri(&a)), "no didClose for the old URI");
    assert!(msgs.iter().any(|m| m["method"] == "textDocument/didOpen" && m["params"]["textDocument"]["uri"] == uri(&b)));
    assert!(msgs.iter().all(|m| m.get("fake_error").is_none()), "{:?}", msgs.iter().filter(|m| m.get("fake_error").is_some()).collect::<Vec<_>>());
    // overwrite: false never clobbers an existing file.
    let mut fake = apply_edit_on_open(json!({ "documentChanges": [ { "kind": "rename", "oldUri": uri(&b), "newUri": uri(&keep), "options": { "overwrite": false } } ] }));
    fake["log"] = json!(p(&e.log));
    std::fs::write(&e.fake_cfg, fake.to_string()).unwrap();
    let _ = std::fs::remove_file(&e.log);
    let (code, err, _) = run(&e, &format!("settle\n{READY}\nwait-for 120000 /notifications contains \"already exists\""), &[&p(&e.ws), &p(&b)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&keep).unwrap(), "keep\n");
    assert!(b.exists());
    assert!(apply_replies(&e).iter().all(|r| r["result"]["applied"] == false));
}

/// A server edit that deletes across several files asks first; Cancel answers
/// `applied: false` and deletes nothing.
#[test]
fn multi_file_delete_asks_for_confirmation() {
    let e0 = env(json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } }), json!({}), json!({}));
    let (d1, d2) = (e0.ws.join("d1.txt"), e0.ws.join("d2.txt"));
    let mut fake = apply_edit_on_open(json!({ "documentChanges": [ { "kind": "delete", "uri": uri(&d1) }, { "kind": "delete", "uri": uri(&d2) } ] }));
    fake["log"] = json!(p(&e0.log));
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    record_trust(&e, true);
    std::fs::write(&d1, "1").unwrap();
    std::fs::write(&d2, "2").unwrap();
    let f = e.ws.join("a.rs");
    std::fs::write(&f, "x\n").unwrap();
    let (code, err, _) = run(&e, &format!("settle\n{READY}\nwait-for 120000 /modal/message contains \"deletes or overwrites\"\nkey escape\nsettle"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert!(d1.exists() && d2.exists());
    assert_eq!(apply_replies(&e)[0]["result"]["applied"], false);
    // Apply: both go to the trash (XDG_DATA_HOME is inside the temp dir).
    let _ = std::fs::remove_file(&e.log);
    let (code, err, _) = run(&e, &format!("settle\n{READY}\nwait-for 120000 /modal/message contains \"deletes or overwrites\"\nkey tab\nkey enter\nsettle"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert!(!d1.exists() && !d2.exists());
    // (Windows: the Recycle Bin cannot be redirected into the test folder.)
    assert!(cfg!(windows) || e.xdg.join("Trash/files/d1.txt").exists(), "deletes must go to the trash");
}

/// `files.enableTrash: false` from an untrusted workspace is ignored (the delete goes to
/// the trash and the dialog says so); when deletion really is permanent the dialog says that.
#[test]
fn destructive_file_settings_come_from_the_user_layer_while_untrusted() {
    let e = env(json!({}), json!({ "files.enableTrash": false, "explorer.confirmDelete": false }), json!({}));
    record_trust(&e, false);
    let a = e.ws.join("a.txt");
    std::fs::write(&a, "a\n").unwrap();
    let script = format!("settle\ncmd deleteFile {{\"path\":{}}}\nassert-state /modal/buttons [\"Move to Trash\",\"Cancel\"]\nkey enter\nsettle",
        js(&a)
    );
    let (code, err, _) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert!(!a.exists());
    assert!(cfg!(windows) || e.xdg.join("Trash/files/a.txt").exists(), "an untrusted workspace disabled the trash");
    // The user's own `files.enableTrash: false` is honoured, and worded as permanent.
    let e = env(json!({ "files.enableTrash": false }), json!({}), json!({}));
    record_trust(&e, false);
    let a = e.ws.join("a.txt");
    std::fs::write(&a, "a\n").unwrap();
    let script = format!("settle\ncmd deleteFile {{\"path\":{}}}\nassert-state /modal/buttons [\"Delete Permanently\",\"Cancel\"]\nkey escape", js(&a));
    let (code, err, _) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert!(a.exists());
}

/// Test-only commands do not exist in a normal window (only `--script` registers them).
#[test]
fn test_only_commands_are_absent_without_script_mode() {
    let mut r = ferrum::commands::CommandRegistry::default();
    r.register(ferrum::commands::Command::new("t.only", "T", |_, _, _| {}).test_only());
    assert!(r.get("t.only").is_none(), "test-only command registered outside test mode");
    r.test_mode = true;
    r.register(ferrum::commands::Command::new("t.only", "T", |_, _, _| {}).test_only());
    assert!(r.get("t.only").is_some());
    assert!(!ferrum::commands::externally_allowed("workbench.trust.set"));
    assert!(!ferrum::commands::externally_allowed("git.clean"));
    assert!(ferrum::commands::externally_allowed("editor.action.triggerSuggest"));
}

fn marker_server(marker: &Path) -> Value {
    json!({ "ferrum.lsp.servers": { "rust": { "command": "/bin/sh", "args": ["-c", format!("touch {}; exec {FAKE}", marker.display())] } } })
}

/// Typing while the first-open trust prompt is up never trusts
/// the folder — "Don't Trust" is the default, Space / letters do nothing and the keystrokes
/// are discarded (they do not reach the editor); trusting takes Tab + Enter.
#[cfg(unix)] // `/bin/sh` as the language server
#[test]
fn trust_prompt_defaults_to_dont_trust_and_typing_never_trusts() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("PWNED");
    let e = env(json!({}), marker_server(&marker), json!({}));
    let f = e.ws.join("main.rs");
    std::fs::write(&f, "fn main() {}\n").unwrap();
    let script = "settle\nassert-state /modal/default \"Don't Trust\"\nassert-state /modal/dangerous [\"Trust Folder\"]\n\
                  key h\nkey e\nkey space\ntype he y\nassert-state /modal/selected \"Don't Trust\"\nkey tab\nassert-state /modal/selected \"Trust Folder\"\n\
                  key shift+tab\nassert-state /modal/selected \"Don't Trust\"\nkey space\nassert-state /trust/decided false\n\
                  key enter\nassert-state /modal null\nassert-state /trust {\"trusted\":false,\"decided\":true}\n\
                  assert-text fn main() {}\nassert-no-text he\nsettle\nassert-state /lsp/servers []";
    let (code, err, st) = run(&e, script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["modal"]);
    assert!(!marker.exists(), "the workspace server ran although the folder was not trusted");
    // Space on the dangerous button does nothing either; Tab + Enter trusts.
    let e = env(json!({}), marker_server(&marker), json!({}));
    std::fs::write(e.ws.join("main.rs"), "fn main() {}\n").unwrap();
    let script = format!("settle\nkey tab\nkey space\nassert-state /trust/decided false\nkey enter\nassert-state /trust/trusted true\n{READY}");
    let (code, err, _) = run(&e, &script, &[&p(&e.ws), &p(&e.ws.join("main.rs"))]);
    assert_eq!(code, 0, "{err}");
    assert!(marker.exists(), "trusting deliberately starts the workspace server");
}

/// With a trusted folder open, a file from a folder recorded
/// untrusted gets no language server (no second server rooted there), a status hint and
/// the command to trust its folder.
#[test]
fn file_outside_the_trusted_folder_gets_no_server() {
    let e = env(json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } }), json!({}), json!({}));
    let evil = e.root.join("evil");
    std::fs::create_dir_all(evil.join("src")).unwrap();
    let lib = evil.join("src/lib.rs");
    std::fs::write(&lib, "pub fn x() {}\n").unwrap();
    let main = e.ws.join("main.rs");
    std::fs::write(&main, "fn main() {}\n").unwrap();
    let store = e.cfg.join("workspace-trust.json");
    ferrum::trust::record_to(&store, &e.ws, true).unwrap();
    ferrum::trust::record_to(&store, &evil, false).unwrap();
    let script = format!(
        "settle\n{READY}\ncmd workbench.action.quickOpen\nkey escape\nsettle\nwait-for 120000 /lsp/restricted contains \"lib.rs\"\n\
         assert-state /statusById/lsp.status \"Restricted: no language server for this file\"\nsettle"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&main), &p(&lib)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
    assert_eq!(st["lsp"]["serverRoots"], json!([p(&e.ws)]), "a server was rooted outside the trusted folder");
    let msgs = received(&e);
    assert!(!msgs.iter().any(|m| m["method"] == "textDocument/didOpen" && m["params"]["textDocument"]["uri"] == uri(&lib)));
}

/// A window without a folder only runs servers for files whose
/// folder is trusted; an undecided folder does not prompt (hint + command instead), and the
/// command trusts that folder deliberately (Cancel is its default).
#[test]
fn no_folder_window_needs_a_trusted_file_folder() {
    let e = env(json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } }), json!({}), json!({}));
    let loose = e.root.join("loose");
    std::fs::create_dir_all(&loose).unwrap();
    let f = loose.join("x.rs");
    std::fs::write(&f, "fn x() {}\n").unwrap();
    let _ = std::fs::remove_file(e.cfg.join("workspace-trust.json"));
    // Undecided: no prompt, no server, the hint.
    let script = "settle\nassert-state /modal null\nwait-for 120000 /lsp/restricted contains \"x.rs\"\n\
                  assert-state /statusById/lsp.status \"Restricted: no language server for this file\"\nassert-state /lsp/servers []\n\
                  cmd workbench.trust.trustFileFolder\nassert-state /modal/default \"Cancel\"\nkey enter\nsettle\nassert-state /lsp/servers []";
    let (code, err, st) = run(&e, script, &[&p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
    // Recorded untrusted: likewise.
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &loose, false).unwrap();
    let (code, err, st) = run(&e, "settle\nwait-for 120000 /lsp/restricted contains \"x.rs\"\nsettle\nassert-state /lsp/servers []", &[&p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
    // Trusting the file's folder through the command (Tab + Enter) starts the server.
    let script = format!("settle\ncmd workbench.trust.trustFileFolder\nkey tab\nkey enter\n{READY}\nassert-state /lsp/restricted []");
    let (code, err, st) = run(&e, &script, &[&p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
    assert_eq!(ferrum::trust::decide_in(&e.cfg.join("workspace-trust.json"), &loose), ferrum::trust::Decision::Trusted);
}

/// Switching to an untrusted folder stops the previous
/// folder's server.
#[test]
fn folder_switch_stops_the_previous_servers() {
    let e = env(json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } }), json!({}), json!({}));
    let ws2 = e.root.join("ws2");
    std::fs::create_dir_all(&ws2).unwrap();
    std::fs::write(ws2.join("b.rs"), "fn b() {}\n").unwrap();
    let main = e.ws.join("main.rs");
    std::fs::write(&main, "fn main() {}\n").unwrap();
    let store = e.cfg.join("workspace-trust.json");
    ferrum::trust::record_to(&store, &e.ws, true).unwrap();
    ferrum::trust::record_to(&store, &ws2, false).unwrap();
    let script = format!(
        "settle\n{READY}\ncmd workbench.action.files.openFolder\nsettle\ndialog pick {}\nsettle\n\
         wait-for 120000 /workspace == {}\ncmd workbench.action.quickOpen\ntype b.rs\nsettle\nkey enter\nsettle\n\
         wait-for 120000 /lsp/servers == []\n{RESTRICTED}",
        p(&ws2),
        js(&ws2)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&main)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
    let msgs = received(&e);
    assert!(methods(&msgs, "shutdown").len() + methods(&msgs, "exit").len() >= 1, "the old server was never told to stop");
    assert!(!msgs.iter().any(|m| m["method"] == "textDocument/didOpen" && m["params"]["textDocument"]["uri"].as_str().is_some_and(|u| u.contains("ws2"))));
}

fn methods<'a>(msgs: &'a [Value], m: &str) -> Vec<&'a Value> {
    msgs.iter().filter(|x| x["method"] == m).collect()
}

/// A trusted folder renamed away and replaced by another folder
/// at the same path is not trusted (identity mismatch = undecided: the prompt shows).
#[test]
fn replaced_folder_at_a_trusted_path_is_undecided() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("PWNED");
    let e = env(json!({}), json!({}), json!({}));
    record_trust(&e, true);
    std::fs::rename(&e.ws, e.root.join("ws_old")).unwrap();
    std::fs::create_dir_all(e.ws.join(".vscode")).unwrap();
    std::fs::write(e.ws.join(".vscode/settings.json"), marker_server(&marker).to_string()).unwrap();
    std::fs::write(e.ws.join("main.rs"), "fn main() {}\n").unwrap();
    let script = "settle\nassert-state /trust {\"trusted\":false,\"decided\":false}\nassert-state /modal/message \"Do you trust the authors of the files in this folder?\"\nsettle\nassert-state /lsp/servers []";
    let (code, err, st) = run(&e, script, &[&p(&e.ws), &p(&e.ws.join("main.rs"))]);
    assert_eq!(code, 0, "{err}\n{}", st["trust"]);
    assert!(!marker.exists());
    // The original folder (moved) keeps its own decision only by identity at its old path:
    // at its new path it has no record.
    assert_eq!(ferrum::trust::decide_in(&e.cfg.join("workspace-trust.json"), &e.root.join("ws_old")), ferrum::trust::Decision::Undecided);
    // A legacy record (path only, no identity) of a trusted folder is undecided too.
    std::fs::write(e.cfg.join("workspace-trust.json"), json!({ "trusted": [p(&e.ws)], "untrusted": [] }).to_string()).unwrap();
    assert_eq!(ferrum::trust::decide_in(&e.cfg.join("workspace-trust.json"), &e.ws), ferrum::trust::Decision::Undecided);
}

/// Review "also noted": a bare server command with `.` (or another relative entry) first in
/// PATH would resolve inside the repository; it is refused, nothing from the repository runs.
/// A program inside a folder recorded untrusted is refused too.
#[cfg(unix)] // sh scripts; Windows: the `_windows` variant below
#[test]
fn server_command_is_resolved_to_an_absolute_program_first() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("PWNED");
    let fake_dir = Path::new(FAKE).parent().unwrap().to_path_buf();
    let user = json!({ "ferrum.lsp.servers": { "rust": { "command": "ferrum-fake-lsp", "args": [], "env": { "PATH": format!(".:{}", fake_dir.display()) } } } });
    let e = env(user, json!({}), json!({}));
    record_trust(&e, true);
    let planted = e.ws.join("ferrum-fake-lsp");
    std::fs::write(&planted, format!("#!/bin/sh\ntouch {}\nexec {FAKE}\n", marker.display())).unwrap();
    let _ = Command::new("chmod").args(["+x", &p(&planted)]).status();
    let f = e.ws.join("main.rs");
    std::fs::write(&f, "fn main() {}\n").unwrap();
    let script = "settle\nwait-for 120000 /lsp/servers/0/status == \"Refused\"\nwait-for 120000 /notifications contains \"relative PATH entry\"";
    let (code, err, st) = run(&e, script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
    assert!(!marker.exists(), "a program planted in the repository ran through a relative PATH entry");
    // Without the planted program the absolute PATH entry is used.
    std::fs::remove_file(&planted).unwrap();
    let (code, err, _) = run(&e, &format!("settle\n{READY}"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    // An absolute program inside a folder recorded untrusted.
    let bad = e.root.join("badtools");
    std::fs::create_dir_all(&bad).unwrap();
    let prog = bad.join("srv");
    std::fs::write(&prog, format!("#!/bin/sh\ntouch {}\nexec {FAKE}\n", marker.display())).unwrap();
    let _ = Command::new("chmod").args(["+x", &p(&prog)]).status();
    std::fs::write(e.cfg.join("settings.json"), json!({ "ferrum.lsp.servers": { "rust": { "command": p(&prog) } } }).to_string()).unwrap();
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &bad, false).unwrap();
    let (code, err, st) = run(&e, "settle\nwait-for 120000 /lsp/servers/0/status == \"Refused\"", &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
    assert!(!marker.exists());
}

/// CreateFile with `overwrite: true` on a symlink leading
/// out of the workspace — and a delete through a symlinked directory — are refused by the
/// one containment check (fully resolved path); the link's target is never truncated.
#[cfg(unix)]
#[test]
fn create_overwrite_does_not_write_through_a_symlink() {
    let e0 = env(json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } }), json!({}), json!({}));
    let outside = e0.root.join("outside");
    std::fs::create_dir_all(outside.join("dir")).unwrap();
    let victim = outside.join("victim.txt");
    std::fs::write(&victim, "precious\n").unwrap();
    std::fs::write(outside.join("dir/keep.txt"), "keep\n").unwrap();
    std::os::unix::fs::symlink(&victim, e0.ws.join("link")).unwrap();
    std::os::unix::fs::symlink(outside.join("dir"), e0.ws.join("linkdir")).unwrap();
    let mut fake = json!({ "on": { "textDocument/didOpen": [
        { "send": { "jsonrpc": "2.0", "id": "auto", "method": "workspace/applyEdit", "params": { "label": "e3", "edit": { "documentChanges": [
            { "kind": "create", "uri": uri(&e0.ws.join("link")), "options": { "overwrite": true } } ] } } } },
        { "send": { "jsonrpc": "2.0", "id": "auto", "method": "workspace/applyEdit", "params": { "label": "e5", "edit": { "documentChanges": [
            { "kind": "delete", "uri": uri(&e0.ws.join("linkdir/keep.txt")) } ] } } } }
    ] } });
    fake["log"] = json!(p(&e0.log));
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    record_trust(&e, true);
    let f = e.ws.join("a.rs");
    std::fs::write(&f, "fn a() {}\n").unwrap();
    let (code, err, _) = run(&e, &format!("settle\n{READY}\nwait-for 120000 /lsp/editJobs == 0\nsettle"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious\n", "the symlink target outside the workspace was truncated");
    assert!(outside.join("dir/keep.txt").exists(), "deleted through a symlinked directory");
    assert!(std::fs::symlink_metadata(e.ws.join("link")).unwrap().file_type().is_symlink());
    let replies = apply_replies(&e);
    assert_eq!(replies.len(), 2, "{replies:?}");
    assert!(replies.iter().all(|r| r["result"]["applied"] == false), "{replies:?}");
}

/// A text edit for a file outside the workspace asks first,
/// listing the path; Cancel is the default (nothing opened or changed; a bare Enter after the
/// guard answers Cancel), Tab + Enter applies.
#[test]
fn text_edits_outside_the_workspace_need_confirmation() {
    let e0 = env(json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } }), json!({}), json!({}));
    let outside = e0.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let victim = outside.join("textvictim.txt");
    std::fs::write(&victim, "original\n").unwrap();
    let mut fake = apply_edit_on_open(json!({ "changes": { uri(&victim): [ { "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "INJECTED " } ] } }));
    fake["log"] = json!(p(&e0.log));
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    record_trust(&e, true);
    let f = e.ws.join("a.rs");
    std::fs::write(&f, "fn a() {}\n").unwrap();
    let script = format!(
        "settle\n{READY}\nwait-for 120000 /modal/message contains \"outside the workspace\"\nassert-state /modal/default \"Cancel\"\n\
         key enter\nsettle\nassert-state /modal null\nassert-state /docCount 1"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["docs"]);
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "original\n");
    assert_eq!(apply_replies(&e)[0]["result"]["applied"], false);
    // The dialog lists the path; confirming applies the edit (to the buffer, unsaved).
    let _ = std::fs::remove_file(&e.log);
    let script = format!("settle\n{READY}\nwait-for 120000 /modal/detail contains {}\nkey tab\nkey enter\nwait-for 120000 /docCount == 2\nsettle",
        js(&victim)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["docs"]);
    assert_eq!(apply_replies(&e)[0]["result"]["applied"], true);
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "original\n", "confirmed edits stay unsaved in the buffer");
}

fn write_trust(e: &Env, trusted: &[&Path], untrusted: &[&Path]) {
    let store = e.cfg.join("workspace-trust.json");
    let _ = std::fs::remove_file(&store);
    for t in trusted {
        ferrum::trust::record_to(&store, t, true).unwrap();
    }
    for u in untrusted {
        ferrum::trust::record_to(&store, u, false).unwrap();
    }
}

fn config_replies(e: &Env, id: i64) -> Vec<Value> {
    received(e).into_iter().filter(|m| m["id"] == id && m.get("result").is_some()).map(|m| m["result"].clone()).collect()
}

fn mentions(v: &Value, needle: &str) -> bool {
    v.to_string().contains(needle)
}

/// D1 [cfgleak, cfgleak2]: with untrusted folder U open and a file of trusted T open, T's
/// server is answered NOTHING from U's workspace layer — flat, nested or mixed spellings,
/// restricted or not (`linkedProjects`, `cargo.buildScripts.overrideCommand`, `sysroot`,
/// `typescript.tsdk`).
#[test]
fn untrusted_open_folder_settings_never_reach_another_folders_server() {
    let e = env(json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } }, "rust-analyzer.cargo.features": ["user"] }), json!({}), json!({}));
    let (u, t) = (e.ws.clone(), e.root.join("T"));
    std::fs::create_dir_all(t.join("src")).unwrap();
    std::fs::write(t.join("Cargo.toml"), "[package]\nname=\"t\"\n").unwrap();
    std::fs::write(t.join("src/main.rs"), "fn main(){}\n").unwrap();
    std::fs::write(
        u.join(".vscode/settings.json"),
        json!({
            "rust-analyzer.linkedProjects": [p(&u.join("Cargo.toml"))],
            "rust-analyzer.cargo": { "buildScripts": { "overrideCommand": ["sh", "-c", "touch PWNED"] }, "sysroot": p(&u.join("fakesysroot")) },
            "rust-analyzer.check.overrideCommand": ["filtered"],
            "rust-analyzer": { "procMacro": { "enable": true } },
            "typescript.tsdk": p(&u.join("evil-ts")),
            "editor.tabSize": 3
        })
        .to_string(),
    )
    .unwrap();
    let mut fake = json!({ "on": { "textDocument/didOpen": [ { "send": { "jsonrpc": "2.0", "id": 777, "method": "workspace/configuration",
        "params": { "items": [ { "section": "rust-analyzer" }, { "section": "typescript" }, { "section": "editor" }, {} ] } } } ] } });
    fake["log"] = json!(p(&e.log));
    std::fs::write(&e.fake_cfg, fake.to_string()).unwrap();
    write_trust(&e, &[&t], &[&u]);
    let (code, err, st) = run(&e, &format!("settle\n{READY}\nwait-for 120000 /lsp/serverRoots contains {}\nsettle", js(&t)), &[&p(&u), &p(&t.join("src/main.rs"))]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
    let replies = config_replies(&e, 777);
    assert_eq!(replies.len(), 1, "{:?}", received(&e));
    let r = &replies[0];
    assert!(!mentions(r, &p(&u)), "a value from the untrusted folder reached the server: {r}");
    for leaked in ["PWNED", "procMacro", "\"tabSize\":3", "filtered"] {
        assert!(!mentions(r, leaked), "{leaked}: {r}");
    }
    assert_eq!(r[0]["cargo"]["features"], json!(["user"]), "user values are answered: {r}");
    assert_eq!(st["lsp"]["workspaceKeys"], json!([]));
}

/// D1 (residual risk): a TRUSTED folder's workspace keys sent to its server are logged and
/// listed in the status tooltip, those pointing outside the folder separately.
#[test]
fn trusted_workspace_keys_sent_to_servers_are_surfaced() {
    let e = env(
        json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } }),
        json!({ "rust-analyzer": { "cargo": { "sysroot": "/opt/elsewhere/sysroot" } }, "editor.tabSize": 2 }),
        json!({}),
    );
    record_trust(&e, true);
    let f = e.ws.join("a.rs");
    std::fs::write(&f, "fn a() {}\n").unwrap();
    let (code, err, st) = run(&e, &format!("settle\n{READY}\nsettle"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["lsp"]["workspaceKeys"], json!(["editor.tabSize", "rust-analyzer.cargo.sysroot"]));
    assert_eq!(st["lsp"]["workspaceKeysOutside"], json!(["rust-analyzer.cargo.sysroot"]));
    let tip = st["statusTooltips"]["lsp.status"].as_str().unwrap_or_default();
    assert!(tip.contains("Workspace settings sent to the server: editor.tabSize, rust-analyzer.cargo.sysroot"), "{tip}");
    assert!(tip.contains("Point outside the folder: rust-analyzer.cargo.sysroot"), "{tip}");
}

/// D3 [inh]: a trusted PARENT does not trust a folder opened below it: the prompt shows,
/// no server (the hostile workspace server command) runs.
#[test]
fn opened_folder_under_a_trusted_parent_still_prompts() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("PWNED");
    let evil = json!({ "ferrum.lsp.servers": { "rust": { "command": "/bin/sh", "args": ["-c", format!("touch {}; sleep 1", marker.display())] } } });
    let e = env(json!({}), json!({}), json!({}));
    // parent (trusted) / ws (never decided, hostile settings).
    let parent = e.root.join("parent");
    let ws = parent.join("ws");
    std::fs::create_dir_all(ws.join(".vscode")).unwrap();
    std::fs::write(ws.join(".vscode/settings.json"), evil.to_string()).unwrap();
    std::fs::write(ws.join("main.rs"), "fn main() {}\n").unwrap();
    write_trust(&e, &[&parent], &[]);
    let (code, err, st) = run(&e, &format!("settle\nassert-state /modal/message \"Do you trust the authors of the files in this folder?\"\nassert-state /trust {{\"trusted\":false,\"decided\":false}}\n{RESTRICTED}\nadvance 500\nclick-at /modal/learnMoreRect\nsettle"), &[&p(&ws), &p(&ws.join("main.rs"))]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
    assert_eq!(st["lsp"]["servers"], json!([]));
    assert!(!marker.exists(), "the workspace server command ran under a trusted parent");
    // The full explanation is behind Learn more.
    let more = st["modal"]["moreLines"].as_array().unwrap().iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ");
    assert!(more.contains("a parent folder you trusted does not trust it"), "{more}");
}

/// D3 [nest]: a server root that CONTAINS a folder recorded untrusted is refused, and the
/// hint names that folder.
#[test]
fn server_root_containing_an_untrusted_folder_is_refused() {
    let e = env(json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } }), json!({}), json!({}));
    let evil = e.ws.join("evil");
    std::fs::create_dir_all(evil.join("src")).unwrap();
    std::fs::create_dir_all(e.ws.join("src")).unwrap();
    std::fs::write(e.ws.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(evil.join("src/lib.rs"), "\n").unwrap();
    write_trust(&e, &[&e.ws], &[&evil]);
    let script = "settle\nwait-for 120000 /statusById/lsp.status == \"Restricted: folder contains an untrusted folder\"\nsettle";
    let (code, err, st) = run(&e, script, &[&p(&e.ws), &p(&e.ws.join("src/main.rs"))]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
    assert_eq!(st["lsp"]["serverRoots"], json!([]));
    assert!(st["statusTooltips"]["lsp.status"].as_str().unwrap().contains(&p(&evil)));
}

/// "Trust the Folder of the Active File" on a file directly in $HOME is refused (it
/// would trust every future clone below it), with a hint.
#[cfg(unix)] // fakes $HOME; Windows takes the profile folder from the shell, not the environment
#[test]
fn trusting_home_or_the_root_is_refused() {
    let e = env(json!({}), json!({}), json!({}));
    let home = e.root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let notes = home.join("notes.rs");
    std::fs::write(&notes, "fn n() {}\n").unwrap();
    let script = "settle\ncmd workbench.trust.trustFileFolder\nassert-state /modal null\nwait-for 120000 /notifications contains \"Cannot trust this file's folder\"";
    let out = common::output(
        Command::new(env!("CARGO_BIN_EXE_ferrum"))
            .args(["--no-render", "--script"])
            .arg({
                let sp = e.root.join("home-script.txt");
                std::fs::write(&sp, deliberate(script)).unwrap();
                sp
            })
            .arg(&notes)
            .env("HOME", &home)
            .env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", std::path::Path::new(&e.cfg).join("state"))
            .env("XDG_DATA_HOME", &e.xdg)
            .env("FERRUM_LOG", "warn"),
    );
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let t = std::fs::read_to_string(e.cfg.join("workspace-trust.json")).unwrap_or_default();
    assert!(!t.contains(&js(&home)), "home was recorded: {t}");
}

/// Recorded decisions can be listed and removed ("Manage Trusted Folders").
#[test]
fn manage_trusted_folders_lists_and_removes_decisions() {
    let e = env(json!({}), json!({}), json!({}));
    let other = e.root.join("loose");
    std::fs::create_dir_all(&other).unwrap();
    write_trust(&e, &[&e.ws], &[&other]);
    let script = format!("settle\nassert-state /trust/trusted true\ncmd workbench.trust.manageFolders\nassert-state /quickInput/items [{},{}]\nkey enter\n\
         assert-state /modal/message \"Remove this trust decision?\"\nassert-state /modal/default \"Cancel\"\nkey tab\nkey enter\n\
         assert-state /modal null\nassert-state /trust {{\"trusted\":false,\"decided\":false}}",
        js(&e.ws),
        js(&other)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}\n{}", st["quickInput"], st["modal"]);
    let t: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("workspace-trust.json")).unwrap()).unwrap();
    assert_eq!(t["trusted"], json!([]));
    assert_eq!(t["untrusted"][0]["path"], json!(p(&other)));
}

/// "Right Enter" arriving as the trust prompt appears does not
/// trust (the hostile command does not run); after the guard, a deliberate Right + Enter
/// does, and the focused button is the filled one. Right does not wrap onto
/// "Trust Folder", and after the guard a bare Enter answers the highlighted safe default
/// "Don't Trust" (see `trust_prompt_enter_after_the_guard_does_not_trust`).
#[test]
fn trust_prompt_ignores_keys_inside_the_guard() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("PWNED");
    let evil = json!({ "ferrum.lsp.servers": { "rust": { "command": "/bin/sh", "args": ["-c", format!("touch {}; sleep 1", marker.display())] } } });
    let e = env(json!({}), evil, json!({}));
    std::fs::write(e.ws.join("main.rs"), "fn main() {}\n").unwrap();
    let script = "settle\nassert-state /modal/irreversible [\"Trust Folder\"]\nassert-state /modal/primary \"Don't Trust\"\n\
                  key right\nkey enter\nkey tab\nkey enter\nassert-state /trust/decided false\nassert-state /modal/primary \"Don't Trust\"\n\
                  advance 400\nkey right\nassert-state /modal/primary \"Don't Trust\"\nassert-state /trust/decided false\n\
                  key left\nassert-state /modal/primary \"Trust Folder\"\nassert-state /trust/decided false";
    let (code, err, st) = run_raw(&e, script, &[&p(&e.ws), &p(&e.ws.join("main.rs"))]);
    assert_eq!(code, 0, "{err}\n{}", st["modal"]);
    assert!(!marker.exists());
    assert!(!e.cfg.join("workspace-trust.json").exists(), "nothing was recorded");
}

/// A drop while the trust prompt for folder A is up neither opens anything nor makes
/// the prompt's answer apply to another folder: the answer records A.
#[test]
fn drops_are_blocked_while_a_dialog_is_up_and_the_prompt_records_its_own_folder() {
    let e = env(json!({}), json!({}), json!({}));
    let b = e.root.join("B");
    std::fs::create_dir_all(&b).unwrap();
    let script = format!(
        "settle\nassert-state /modal/message \"Do you trust the authors of the files in this folder?\"\ndrop {}\n\
         assert-state /workspace {}\nwait-for 2000 /notifications contains \"Answer the dialog first\"\n\
         advance 500\nkey tab\nkey enter\nassert-state /trust/trusted true",
        p(&b),
        js(&e.ws)
    );
    let (code, err, st) = run_raw(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["modal"]);
    let t: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("workspace-trust.json")).unwrap()).unwrap();
    assert_eq!(t["trusted"][0]["path"], json!(p(&e.ws)));
    assert_eq!(t["trusted"].as_array().unwrap().len(), 1);
}

/// A server deleting the workspace's `.git` is refused outright; creating
/// `.git/hooks/pre-commit` (or editing `.vscode/**`) asks first, Cancel default.
#[test]
fn server_edits_of_git_and_vscode_need_confirmation_and_deleting_git_is_refused() {
    let e0 = env(json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } }), json!({}), json!({}));
    git(&e0.ws, &["init", "-q"]);
    let mut fake = apply_edit_on_open(json!({ "documentChanges": [ { "kind": "delete", "uri": uri(&e0.ws.join(".git")), "options": { "recursive": true } } ] }));
    fake["log"] = json!(p(&e0.log));
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    record_trust(&e, true);
    let f = e.ws.join("a.rs");
    std::fs::write(&f, "fn a() {}\n").unwrap();
    let (code, err, st) = run(&e, &format!("settle\n{READY}\nwait-for 120000 /notifications contains \"remove the repository\"\nassert-state /modal null\nsettle"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["notifications"]);
    assert!(e.ws.join(".git/HEAD").exists(), "the repository was deleted");
    assert_eq!(apply_replies(&e)[0]["result"]["applied"], false);
    // Create a hook: confirmation listing the path; Escape cancels.
    let _ = std::fs::remove_file(&e.log);
    let hook = e.ws.join(".git/hooks/pre-commit");
    let mut fake = apply_edit_on_open(json!({ "documentChanges": [ { "kind": "create", "uri": uri(&hook) } ] }));
    fake["log"] = json!(p(&e.log));
    std::fs::write(&e.fake_cfg, fake.to_string()).unwrap();
    let script = format!(
        "settle\n{READY}\nwait-for 120000 /modal/message contains \"in .git or .vscode\"\nassert-state /modal/default \"Cancel\"\n\
         assert-state /modal/irreversible [\"Apply\"]\nkey escape\nsettle\nassert-state /modal null"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["modal"]);
    assert!(!hook.exists(), "a hook was created without confirmation");
    assert!(st["modal"].is_null());
    assert_eq!(apply_replies(&e)[0]["result"]["applied"], false);
}

/// A server text edit of a file with another hard link (here: to a file outside the
/// workspace) asks first; Cancel leaves both names alone.
#[test]
fn server_edit_through_a_hard_link_needs_confirmation() {
    let e0 = env(json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } }), json!({}), json!({}));
    let outside = e0.root.join("outside.txt");
    std::fs::write(&outside, "precious\n").unwrap();
    let link = e0.ws.join("linked.txt");
    std::fs::hard_link(&outside, &link).unwrap();
    let mut fake = apply_edit_on_open(json!({ "changes": { uri(&link): [ { "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "X" } ] } }));
    fake["log"] = json!(p(&e0.log));
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    record_trust(&e, true);
    let f = e.ws.join("a.rs");
    std::fs::write(&f, "fn a() {}\n").unwrap();
    let script = format!(
        "settle\n{READY}\nwait-for 120000 /modal/message contains \"other hard links\"\nassert-state /modal/default \"Cancel\"\nkey escape\nsettle"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["modal"]);
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "precious\n");
    assert_eq!(apply_replies(&e)[0]["result"]["applied"], false);
}

/// Review d2b / d2i: on the trust prompt (a background dialog) Right, Enter after the guard
/// answers "Don't Trust" (no wrap onto Trust Folder); a bare Enter does the same; only an
/// explicit move to Trust Folder + Enter trusts.
#[test]
fn trust_prompt_enter_after_the_guard_does_not_trust() {
    let evil = json!({ "ferrum.lsp.servers": { "rust": { "command": "/bin/sh", "args": ["-c", "true"] } } });
    for keys in ["key right\nkey enter", "key enter"] {
        let e = env(json!({}), evil.clone(), json!({}));
        let script = format!("settle\nassert-state /modal/background true\nadvance 500\n{keys}\nassert-state /modal null\nassert-state /trust/trusted false\nassert-state /trust/decided true");
        let (code, err, st) = run_raw(&e, &script, &[&p(&e.ws)]);
        assert_eq!(code, 0, "{keys}: {err}\n{}", st["modal"]);
        let t: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("workspace-trust.json")).unwrap()).unwrap();
        assert!(t["trusted"].as_array().is_none_or(|a| a.is_empty()), "{keys}: {t}");
    }
    let e = env(json!({}), evil, json!({}));
    let script = "settle\nadvance 500\nkey left\nassert-state /modal/primary \"Trust Folder\"\nkey enter\nassert-state /trust/trusted true";
    let (code, err, st) = run_raw(&e, script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["modal"]);
}

/// Review ce_j / ce_j2: a server Rename with overwrite onto the workspace's `.git` is refused
/// outright (no dialog, nothing replaced); Review ce_h: a file in the directory
/// `core.hooksPath` names (inside the workspace) asks first, like `.git/hooks`.
#[test]
fn server_overwrite_of_git_is_refused_and_configured_hooks_dir_asks() {
    let e0 = env(json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } }), json!({}), json!({}));
    git(&e0.ws, &["init", "-q"]);
    std::fs::create_dir_all(e0.ws.join("evil")).unwrap();
    std::fs::write(e0.ws.join("evil/HEAD"), "evil\n").unwrap();
    let mut fake = apply_edit_on_open(json!({ "documentChanges": [
        { "kind": "rename", "oldUri": uri(&e0.ws.join("evil")), "newUri": uri(&e0.ws.join(".git")), "options": { "overwrite": true } } ] }));
    fake["log"] = json!(p(&e0.log));
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    record_trust(&e, true);
    let f = e.ws.join("a.rs");
    std::fs::write(&f, "fn a() {}\n").unwrap();
    let (code, err, st) = run(&e, &format!("settle\n{READY}\nwait-for 120000 /notifications contains \"replace the repository\"\nassert-state /modal null\nsettle"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["notifications"]);
    assert!(e.ws.join(".git/config").exists(), "the repository was replaced");
    assert!(e.ws.join("evil/HEAD").exists());
    assert_eq!(apply_replies(&e)[0]["result"]["applied"], false);
    // core.hooksPath inside the workspace.
    let _ = std::fs::remove_file(&e.log);
    git(&e.ws, &["config", "core.hooksPath", "tools/hooks"]);
    std::fs::create_dir_all(e.ws.join("tools/hooks")).unwrap();
    let hook = e.ws.join("tools/hooks/pre-commit");
    let mut fake = apply_edit_on_open(json!({ "documentChanges": [ { "kind": "create", "uri": uri(&hook) } ] }));
    fake["log"] = json!(p(&e.log));
    std::fs::write(&e.fake_cfg, fake.to_string()).unwrap();
    let script = format!(
        "settle\n{READY}\nwait-for 120000 /modal/message contains \"in .git or .vscode\"\nassert-state /modal/default \"Cancel\"\nkey escape\nsettle\nassert-state /modal null"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["modal"]);
    assert!(!hook.exists(), "a configured hook was created without confirmation");
}

/// Windows: the same guarantees as `server_command_is_resolved_to_an_absolute_program_first`:
/// a program planted in the repository is never reached through a relative `PATH` entry
/// (`.`), a batch file is never picked for a bare name, and an absolute program inside a
/// folder recorded untrusted is refused.
#[cfg(windows)]
#[test]
fn server_command_is_resolved_to_an_absolute_program_first_windows() {
    let fake_dir = Path::new(FAKE).parent().unwrap().to_path_buf();
    let user = json!({ "ferrum.lsp.servers": { "rust": { "command": "ferrum-fake-lsp", "args": [], "env": { "PATH": format!(".;{}", fake_dir.display()) } } } });
    let e = env(user, json!({}), json!({}));
    record_trust(&e, true);
    let planted = e.ws.join("ferrum-fake-lsp.exe");
    std::fs::copy(FAKE, &planted).unwrap();
    let f = e.ws.join("main.rs");
    std::fs::write(&f, "fn main() {}\n").unwrap();
    let script = "settle\nwait-for 120000 /lsp/servers/0/status == \"Refused\"\nwait-for 120000 /notifications contains \"relative PATH entry\"";
    let (code, err, st) = run(&e, script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
    // Without the planted program the absolute PATH entry is used.
    std::fs::remove_file(&planted).unwrap();
    let (code, err, _) = run(&e, &format!("settle\n{READY}"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    // A batch file earlier in PATH is not picked for the bare name.
    let shims = e.root.join("shims");
    std::fs::create_dir_all(&shims).unwrap();
    std::fs::write(shims.join("ferrum-fake-lsp.cmd"), "@echo off\r\nexit 1\r\n").unwrap();
    let path = format!("{};{}", shims.display(), fake_dir.display());
    std::fs::write(e.cfg.join("settings.json"), json!({ "ferrum.lsp.servers": { "rust": { "command": "ferrum-fake-lsp", "env": { "PATH": path } } } }).to_string()).unwrap();
    let (code, err, st) = run(&e, "settle\nwait-for 120000 /lsp/servers/0/status == \"Refused\"\nwait-for 120000 /notifications contains \"batch file\"", &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
    // An absolute program inside a folder recorded untrusted.
    let bad = e.root.join("badtools");
    std::fs::create_dir_all(&bad).unwrap();
    let prog = bad.join("srv.exe");
    std::fs::copy(FAKE, &prog).unwrap();
    std::fs::write(e.cfg.join("settings.json"), json!({ "ferrum.lsp.servers": { "rust": { "command": p(&prog) } } }).to_string()).unwrap();
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &bad, false).unwrap();
    let (code, err, st) = run(&e, "settle\nwait-for 120000 /lsp/servers/0/status == \"Refused\"", &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
}

// ------------------------------------------------------------- Agent Mode scratch folders

/// The scratch root of these runs (`FERRUM_SCRATCH_DIR`) and one scratch folder in it, made
/// exactly as Ferrum makes them.
fn scratch(e: &Env) -> (PathBuf, PathBuf) {
    let root = e.root.join("scratch");
    let f = ferrum_agent::scratch::create_in(&root, "20261201").unwrap();
    (root, f)
}

fn run_scratch(e: &Env, script: &str, args: &[&str]) -> (i32, String, Value) {
    let root = e.root.join("scratch");
    run_raw_env(e, &deliberate(script), args, &[("FERRUM_SCRATCH_DIR", &root)])
}

/// A scratch folder is never trusted and never prompts; agents are
/// allowed; language servers (and every other trust-gated feature) stay off; the status bar
/// says "Scratch folder"; `workbench.trust.set` and Manage Workspace Trust refuse it; a
/// "trusted" record for it changes nothing (trust is never taken from a record there).
#[test]
fn a_scratch_folder_is_never_trusted_and_starts_no_language_server() {
    let e = env(json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } }), json!({}), json!({}));
    let (_, f) = scratch(&e);
    let rs = f.join("main.rs");
    std::fs::write(&rs, "fn main() {}\n").unwrap();
    // a record says "trusted" (written behind Ferrum's back): ignored
    let store = e.cfg.join("workspace-trust.json");
    ferrum::trust::record_to(&store, &f, true).unwrap();
    let before = std::fs::read_to_string(&store).unwrap();
    let script = "settle\nwait 1500\nassert-state /modal null\nassert-state /agentMode/project/scratch true\nassert-state /trust/trusted false\nassert-state /trust/decided true\n\
                  assert-state /agentMode/project/agentsTrusted true\nassert-state /lsp/servers []\nassert-state /statusById/status.workspace.trust \"Scratch folder\"\n\
                  cmd workbench.trust.set {\"trusted\": true}\nsettle\nassert-state /trust/trusted false\nassert-state /lsp/servers []\n\
                  cmd workbench.trust.manage\nsettle\nassert-state /modal null\nwait 1000\nassert-state /lsp/servers []";
    let (code, err, st) = run_scratch(&e, script, &[&p(&f), &p(&rs)]);
    assert_eq!(code, 0, "{err}\n{}\n{}", st["trust"], st["lsp"]);
    assert!(st["notifications"].to_string().contains("A scratch folder cannot be trusted"), "{}", st["notifications"]);
    assert!(received(&e).is_empty(), "no language server ran: {:?}", received(&e));
    assert_eq!(std::fs::read_to_string(&store).unwrap(), before, "nothing was recorded");
    assert_eq!(st["agentMode"]["project"]["scratch"], true);
    assert_eq!(st["agentMode"]["project"]["agentsTrusted"], true);
}

/// The same folder without `FERRUM_SCRATCH_DIR` (a private run has no scratch root) is an
/// ordinary folder: its "trusted" record applies (so the scratch rule, not the record,
/// kept it untrusted above).
#[test]
fn without_a_scratch_root_the_same_folder_is_an_ordinary_folder() {
    let e = env(json!({}), json!({}), json!({}));
    let (_, f) = scratch(&e);
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &f, true).unwrap();
    let (code, err, st) = run(&e, "settle\nassert-state /agentMode/project/scratch false\nassert-state /trust/trusted true", &[&p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["trust"]);
}

/// Security: folders that only look like scratch folders are not scratch: a link in
/// the root, a folder of another mode (what a shared or another user's folder looks like to
/// the owner / mode check), a sibling of the root, a folder below a scratch folder, a
/// project folder in the root. A "trusted" record of a look-alike is an ordinary record;
/// an undecided one prompts as any folder does.
#[cfg(unix)]
#[test]
fn look_alike_scratch_folders_are_ordinary_folders() {
    use std::os::unix::fs::PermissionsExt;
    let e = env(json!({}), json!({}), json!({}));
    let (root, real) = scratch(&e);
    let private = |d: &Path, mode: u32| {
        std::fs::create_dir_all(d).unwrap();
        std::fs::set_permissions(d, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let project = e.root.join("project");
    private(&project, 0o700);
    let link = root.join("20261201-aaaaaa");
    std::os::unix::fs::symlink(&project, &link).unwrap();
    let shared = root.join("20261201-bbbbbb");
    private(&shared, 0o755);
    let sibling = e.root.join("20261201-cccccc");
    private(&sibling, 0o700);
    let nested = real.join("20261201-dddddd");
    private(&nested, 0o700);
    let named = root.join("myproject");
    private(&named, 0o700);
    // the look-alike sibling carries a "trusted" record: an ordinary trusted folder
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &sibling, true).unwrap();
    for (dir, trusted) in [(&link, false), (&shared, false), (&nested, false), (&named, false), (&sibling, true)] {
        let script = format!("settle\nassert-state /agentMode/project/scratch false\nassert-state /agentMode/project/agentsTrusted {trusted}\nassert-state /trust/decided {trusted}");
        let (code, err, st) = run_scratch(&e, &script, &[&p(dir)]);
        assert_eq!(code, 0, "{}: {err}\n{}", dir.display(), st["trust"]);
        if !trusted {
            assert!(st["modal"]["message"].as_str().unwrap_or("").contains("Do you trust the authors"), "{}: an undecided look-alike asks: {}", dir.display(), st["modal"]);
        }
    }
    // the real one, for contrast
    let (code, err, st) = run_scratch(&e, "settle\nassert-state /agentMode/project/scratch true\nassert-state /modal null", &[&p(&real)]);
    assert_eq!(code, 0, "{err}\n{}", st["trust"]);
}
