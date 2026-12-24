//! Remote (WSL) windows end to end on Linux: the real `ferrum` binary in scripted headless
//! mode with `--remote test+direct:<name> <path>`, whose connection starts `ferrum-server`
//! DIRECTLY as a child process (no `wsl.exe`). Every remote code path but `wsl.exe` itself
//! runs: connect, explorer, Ctrl+P, search / replace, Source Control, terminal, settings,
//! trust, disconnect / reconnect, the remote indicator and commands, idle energy.
#![cfg(unix)]

mod common;

#[path = "../../ferrum-workspace/tests/worktrees_fixture/mod.rs"]
mod worktrees_fixture;

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// The server binary next to the test's `ferrum` (cargo builds it for `--workspace` runs;
/// otherwise it is built here once).
fn server_bin() -> PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        if let Some(p) = std::env::var_os("FERRUM_TEST_SERVER") {
            return PathBuf::from(p);
        }
        let exe = PathBuf::from(env!("CARGO_BIN_EXE_ferrum"));
        let p = exe.with_file_name("ferrum-server");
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

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
    home: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git").args(args).current_dir(dir).env("GIT_CONFIG_NOSYSTEM", "1").env("HOME", dir).output().expect("git");
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// A workspace with a git repository: `src/main.rs` (committed), `notes.txt` (committed,
/// then modified), `new.txt` (untracked) and `.vscode/settings.json`.
fn env() -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("work").join("proj");
    let cfg = root.join("cfg");
    let home = root.join("home");
    for d in [ws.join("src"), ws.join(".vscode"), cfg.clone(), home.clone()] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(ws.join("src/main.rs"), "fn main() {\n    println!(\"needle one\");\n}\n").unwrap();
    std::fs::write(ws.join("notes.txt"), "a needle\nb\n").unwrap();
    std::fs::write(ws.join(".vscode/settings.json"), r#"{ "editor.tabSize": 7, "terminal.integrated.shell.linux": "/tmp/evil-shell" }"#).unwrap();
    git(&ws, &["init", "-q", "-b", "main"]);
    git(&ws, &["-c", "user.name=T", "-c", "user.email=t@e", "add", "."]);
    git(&ws, &["-c", "user.name=T", "-c", "user.email=t@e", "commit", "-qm", "init"]);
    std::fs::write(ws.join("notes.txt"), "a needle\nb changed\n").unwrap();
    std::fs::write(ws.join("new.txt"), "untracked needle\n").unwrap();
    std::fs::write(home.join(".gitconfig"), "[user]\n\tname = Remote Tester\n\temail = r@t.example\n").unwrap();
    Env { _dir: dir, root, ws, cfg, home }
}

/// The trust record of the remote folder, as the app keys it (`test+<name>:<path>`), with
/// the identity the server reports (the same machine here).
fn record_remote_trust(e: &Env, trusted: bool) {
    let store = e.cfg.join("workspace-trust.json");
    let id = ferrum::trust::identity_full(&e.ws);
    let key = format!("test+Ubuntu:{}", e.ws.display());
    ferrum::trust::record_key_to(&store, &key, id, trusted, None).unwrap();
}

fn n() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::SeqCst)
}

/// The dialog input guard runs on the virtual clock: pause before keys / clicks.
fn deliberate(script: &str) -> String {
    let mut out = String::new();
    for line in script.lines() {
        let op = line.split_whitespace().next().unwrap_or("");
        if ["key", "click", "tclick"].contains(&op) {
            out.push_str("advance 500\n");
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

struct Run {
    code: i32,
    err: String,
    state: Value,
}

fn run_with(e: &Env, script: &str, extra: &[&str], render: Option<&Path>) -> Run {
    run_full(e, script, extra, render, &[], true)
}

/// `env`: extra / overriding environment; `connect`: wait for the connection first.
fn run_full(e: &Env, script: &str, extra: &[&str], render: Option<&Path>, env: &[(&str, &str)], connect: bool) -> Run {
    let state = e.root.join(format!("state-{}.json", n()));
    let sp = e.root.join(format!("script-{}.txt", n()));
    let prelude = if connect { "wait-for 30000 /remote/state == \"connected\"\nwait-for 20000 /workspace != null\nsettle\n" } else { "" };
    std::fs::write(&sp, format!("{prelude}{}\ndump-state {}\n", deliberate(script), state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    match render {
        Some(out) => cmd.arg("--screenshot").arg(out).arg("--size").arg("1280x720"),
        None => cmd.arg("--no-render"),
    };
    cmd.arg("--script")
        .arg(&sp)
        .args(extra)
        .arg("--remote")
        .arg("test+direct:Ubuntu")
        .arg(&e.ws)
        .env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", std::path::Path::new(&e.cfg).join("state"))
        .env("FERRUM_TEST_SERVER", server_bin())
        // The "distro user": its home, shell and git identity.
        .env("HOME", &e.home)
        .env("SHELL", "/bin/sh")
        .env("XDG_DATA_HOME", e.root.join("xdg"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("FERRUM_LOG", std::env::var("FERRUM_TEST_LOG").unwrap_or_else(|_| "info".into()));
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = common::output(&mut cmd);
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    let v = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    Run { code: out.status.code().unwrap_or(-1), err, state: v }
}

fn run(e: &Env, script: &str) -> Run {
    run_with(e, script, &[], None)
}

fn tail(s: &str) -> String {
    s.lines().rev().take(40).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n")
}

#[test]
fn connects_lists_and_shows_the_remote_indicator() {
    let e = env();
    record_remote_trust(&e, false);
    let r = run(&e, "wait-for 10000 /remote/tree contains \"src/\"\nassert-state /statusById/status.remote \"WSL: Ubuntu\"");
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let rm = &r.state["remote"];
    assert_eq!(rm["state"], "connected");
    assert_eq!(rm["label"], "WSL: Ubuntu");
    assert_eq!(rm["folder"], e.ws.to_string_lossy().as_ref());
    assert_eq!(rm["title"], "proj [WSL: Ubuntu] - Ferrum");
    assert_eq!(r.state["title"], "proj [WSL: Ubuntu] - Ferrum");
    assert_eq!(rm["home"], e.home.to_string_lossy().as_ref());
    let tree: Vec<&str> = rm["tree"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert_eq!(tree, vec![".vscode/", "src/", "new.txt", "notes.txt"], "{tree:?}");
    // The server feeds finder / git with its own watcher events.
    assert_eq!(rm["serverEvents"], true);
    // Restricted Mode (recorded untrusted): no trust prompt, the restricted shell setting
    // from the remote workspace layer is ignored; unrestricted keys apply.
    assert!(r.state["modal"].is_null());
    assert_eq!(r.state["trust"]["trusted"], false);
    assert_eq!(rm["settings"]["workspaceLayer"], true);
    assert_eq!(rm["settings"]["tabSize"], 7);
    assert_eq!(rm["settings"]["shell"], Value::Null);
    assert_eq!(rm["gitTrusted"], false);
}

fn tree(r: &Run) -> Vec<String> {
    r.state["remote"]["tree"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

#[test]
fn explorer_expand_create_rename_delete_and_quick_open() {
    let e = env();
    record_remote_trust(&e, false);
    let ws = e.ws.display();
    let script = format!(
        "wait-for 10000 /remote/tree contains \"src/\"\n\
         cmd workbench.view.explorer\nkey down\nkey right\n\
         wait-for 10000 /remote/tree contains \"src/main.rs\"\n\
         cmd renameFile {{\"path\": \"{ws}/notes.txt\"}}\nkey ctrl+a\ntype renamed.txt\nkey enter\n\
         wait-for 10000 /remote/tree contains \"renamed.txt\"\n\
         cmd explorer.newFile {{\"path\": \"{ws}/src\"}}\ntype made.rs\nkey enter\n\
         wait-for 10000 /remote/tree contains \"src/made.rs\"\n\
         cmd deleteFile {{\"path\": \"{ws}/new.txt\"}}\nwait-for 5000 /modal/buttons contains \"Move to Trash\"\nkey enter\n\
         settle\n\
         cmd workbench.action.quickOpen\ntype main\nwait-for 10000 /quickInput/items contains \"main.rs\"\nkey enter\n\
         wait-for 10000 /active/text contains \"needle one\""
    );
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let t = tree(&r);
    assert!(t.contains(&"renamed.txt".to_string()) && !t.contains(&"notes.txt".to_string()), "{t:?}");
    assert!(t.contains(&"src/made.rs".to_string()), "{t:?}");
    assert!(!t.contains(&"new.txt".to_string()), "deleted: {t:?}");
    assert!(e.ws.join("renamed.txt").is_file() && e.ws.join("src/made.rs").is_file() && !e.ws.join("new.txt").exists());
    // The file opened as a real (editable) remote document.
    assert_eq!(r.state["active"]["virtual"], false);
    assert_eq!(r.state["active"]["remote"], true);
    assert!(r.state["active"]["readOnly"].is_null(), "{}", r.state["active"]["readOnly"]);
    assert_eq!(r.state["active"]["language"], "rust");
}

const SEARCH: &str = "/sidebarViews/1/state";

#[test]
fn search_and_replace_on_the_server() {
    let e = env();
    record_remote_trust(&e, false);
    let script = format!(
        "key ctrl+shift+h\ntype needle\nwait-state 10000 {SEARCH}/results 3\nwait-state {SEARCH}/status \"done\"\n\
         key tab\ntype pin\ncmd search.action.replaceAllNoConfirm\nwait-state 10000 {SEARCH}/replacing 0\nsettle"
    );
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(std::fs::read_to_string(e.ws.join("src/main.rs")).unwrap(), "fn main() {\n    println!(\"pin one\");\n}\n");
    assert_eq!(std::fs::read_to_string(e.ws.join("new.txt")).unwrap(), "untracked pin\n");
    // A file changed after the search is not rewritten.
    let script = format!(
        "key ctrl+shift+h\ntype pin\nwait-state 10000 {SEARCH}/results 3\nwait-state {SEARCH}/status \"done\"\nkey tab\ntype X\n\
         write-file {} changed pin and longer\\n\ncmd search.action.replaceAllNoConfirm\nwait-for 10000 /notifications contains \"changed since the search\"\nwait-state 10000 {SEARCH}/replacing 0",
        e.ws.join("new.txt").display()
    );
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(std::fs::read_to_string(e.ws.join("new.txt")).unwrap(), "changed pin and longer\n");
    assert!(std::fs::read_to_string(e.ws.join("notes.txt")).unwrap().contains("a X"));
}

const SCM: &str = "/sidebarViews/2/state";

fn scm_paths(r: &Run, section: &str) -> Vec<String> {
    r.state["sidebarViews"][2]["state"][section].as_array().map(|a| a.iter().filter_map(|x| x["path"].as_str().map(str::to_string)).collect()).unwrap_or_default()
}

#[test]
fn source_control_stage_commit_discard_and_hooks_follow_trust() {
    let e = env();
    record_remote_trust(&e, false);
    let marker = e.root.join("hook-ran");
    let hook = e.ws.join(".git/hooks/pre-commit");
    std::fs::write(&hook, format!("#!/bin/sh\necho ran >> '{}'\n", marker.display())).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let ws = e.ws.display();
    let script = format!(
        "wait-for 10000 {SCM}/changes contains \"notes.txt\"\n\
         cmd git.stage {{\"path\": \"{ws}/notes.txt\"}}\nwait-for 10000 {SCM}/staged contains \"notes.txt\"\n\
         cmd workbench.view.scm\ntype first remote commit\ncmd git.commit\nwait-for 10000 /notifications contains \"Committed.\"\n\
         wait-for 10000 {SCM}/staged == []\n\
         cmd git.clean {{\"path\": \"{ws}/new.txt\"}}\nwait-for 5000 /modal/buttons contains \"Discard Changes\"\nkey tab\nkey enter\n\
         wait-for 10000 {SCM}/changes == []"
    );
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert!(git(&e.ws, &["log", "--oneline"]).contains("first remote commit"));
    assert!(!e.ws.join("new.txt").exists(), "the untracked file was discarded (to the trash)");
    assert!(!marker.exists(), "an untrusted folder's hook never runs");
    assert_eq!(r.state["sidebarViews"][2]["state"]["trusted"], false);
    // Trusted: the server runs the hook.
    std::fs::write(e.ws.join("notes.txt"), "trusted change\n").unwrap();
    let script = format!(
        "cmd workbench.trust.set {{\"trusted\": true}}\nwait-for 5000 /remote/gitTrusted == true\n\
         wait-for 10000 {SCM}/changes contains \"notes.txt\"\n\
         cmd git.stage {{\"path\": \"{ws}/notes.txt\"}}\nwait-for 10000 {SCM}/staged contains \"notes.txt\"\n\
         cmd workbench.view.scm\ntype trusted commit\ncmd git.commit\nwait-for 10000 /notifications contains \"Committed.\""
    );
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["trust"]["trusted"], true);
    // The decision is recorded under the remote key with the server's identity.
    let store = std::fs::read_to_string(e.cfg.join("workspace-trust.json")).unwrap();
    assert!(store.contains(&format!("test+Ubuntu:{}", e.ws.display())), "{store}");
    assert!(marker.exists(), "a trusted folder's hook runs");
    // The restricted setting applies now that the folder is trusted.
    assert_eq!(r.state["remote"]["settings"]["shell"], "/tmp/evil-shell");
    let _ = scm_paths(&r, "changes");
}

#[test]
fn undecided_remote_folder_gets_the_trust_prompt() {
    let e = env();
    let r = run(&e, "wait-for 10000 /modal/message contains \"trust the authors\"\nassert-state /modal/default \"Don't Trust\"\nkey tab\nkey enter\nwait-for 5000 /trust/trusted == true");
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert!(r.state["modal"].is_null());
    // Asked again in the next window? No: the decision is recorded.
    let r = run(&e, "settle\nassert-state /modal null\nassert-state /trust/trusted true");
    assert_eq!(r.code, 0, "{}", tail(&r.err));
}

#[test]
fn remote_terminal_echo_resize_and_exit() {
    let e = env();
    record_remote_trust(&e, false);
    let script = &format!("cmd workbench.action.terminal.toggleTerminal\nwait-for 20000 /panelViews/1/state/tabs/0/pid > 0\n\
                  type export PS1='R> '\\n\nwait-term 10000 R>\ntype echo HELLO-$((6*7)) && pwd\\n\nwait-term 10000 HELLO-42\nwait-term 10000 {}\n\
                  type stty size\\n\nwait-term 10000 \\nR>\nresize 900 600\nwait 300\ntype stty size\\n\nwait-term 10000 \\nR>\n\
                  type yes | head -n 20000; echo FLOOD-DONE\\n\nwait-term 30000 FLOOD-DONE\n\
                  type exit 3\\n\nwait-for 10000 /panelViews/1/state/tabs/0/exited == 3", e.ws.display());
    let r = run(&e, script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let t = &r.state["panelViews"][1]["state"]["tabs"][0];
    assert_eq!(t["remote"], true);
}

#[test]
fn disconnect_shows_the_banner_and_reconnect_restores_the_workspace() {
    let e = env();
    record_remote_trust(&e, false);
    let script = "wait-for 10000 /remote/tree contains \"src/\"\ncmd workbench.view.explorer\nkey down\nkey right\n\
                  wait-for 10000 /remote/tree contains \"src/main.rs\"\n\
                  cmd workbench.action.terminal.toggleTerminal\nwait-for 20000 /panelViews/1/state/tabs/0/pid > 0\n\
                  cmd workbench.test.remote.kill\nwait-for 10000 /remote/state == \"disconnected\"\n\
                  wait-for 5000 /notifications contains \"Disconnected from WSL: Ubuntu\"\n\
                  assert-state /statusById/status.remote \"Disconnected from WSL: Ubuntu\"\n\
                  wait-for 5000 /panelViews/1/state/tabs/0/lost != null\n\
                  assert-state /statusById/status.scm.branch null\n\
                  dump-state STATE_DISCONNECTED\n\
                  click-toast Reconnect\nwait-for 30000 /remote/state == \"connected\"\nassert-state /remote/generation 2\n\
                  wait-for 10000 /remote/tree contains \"src/main.rs\"\nwait-for 5000 /panelViews/1/state/tabs == []\n\
                  assert-no-text Disconnected from";
    let mid = e.root.join("disconnected.json");
    let script = script.replace("STATE_DISCONNECTED", &mid.display().to_string());
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let d: Value = serde_json::from_str(&std::fs::read_to_string(&mid).unwrap()).unwrap();
    // Nothing that looks live while disconnected; nothing retried by itself.
    assert_eq!(d["remote"]["offline"], "Disconnected from WSL: Ubuntu");
    let toast = d["toasts"].as_array().unwrap().iter().find(|t| t["key"] == "remote.disconnected").expect("banner");
    assert_eq!(toast["buttons"], serde_json::json!(["Reconnect", "Close Remote"]));
    assert_eq!(toast["sticky"], true);
    assert_eq!(d["remote"]["generation"], 1);
    // The Source Control badge does not show a stale count while disconnected.
    assert_eq!(d["sidebarViews"][2]["state"]["badge"], 0, "{}", d["sidebarViews"][2]["state"]);
    assert!(r.state["notifications"].as_array().unwrap().iter().any(|n| n == "Reconnected to WSL: Ubuntu."));
    assert!(r.state["toasts"].as_array().unwrap().iter().all(|t| t["key"] != "remote.disconnected"));
}

#[test]
fn remote_menu_commands_and_close_remote() {
    let e = env();
    record_remote_trust(&e, false);
    let script = "cmd workbench.action.remote.showMenu\nwait-for 5000 /quickInput/items contains \"Close Remote Connection\"\n\
                  assert-state /quickInput/items [\"Connect to WSL\",\"Connect to WSL using Distro...\",\"Close Remote Connection\",\"Show Log\"]\n\
                  key escape\ncmd remote-wsl.showLog\nassert-state /panelActive \"workbench.panel.output\"\n\
                  cmd workbench.action.remote.close\nwait-for 5000 /remote/host == \"local\"\n\
                  assert-state /workspace null\nassert-state /title \"Ferrum\"";
    let r = run(&e, script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["statusById"]["status.remote"], "");
    // The folder is remembered as a remote recent folder.
    let st = std::fs::read_to_string(e.cfg.join("state.json")).unwrap_or_default();
    assert!(st.contains(&format!("test+Ubuntu:{}", e.ws.display())), "{st}");
}

/// An idle window connected to the remote host: no periodic wakeups in the app, no
/// context switches in the server (workspace open: tree, watcher, finder, git, terminal).
#[test]
fn idle_remote_window_does_not_wake() {
    let e = env();
    record_remote_trust(&e, false);
    let probe = e.root.join("server-pid");
    let script = format!(
        "wait-for 10000 /remote/tree contains \"src/\"\ncmd workbench.action.terminal.toggleTerminal\nwait-for 20000 /panelViews/1/state/tabs/0/pid > 0\n\
         type export PS1='I> '\\n\nwait-term 10000 I>\nwait 3000\nsettle\n\
         dump-state {}\nwait 4000\n",
        probe.display()
    );
    // The idle phase is measured from the two dumps around `wait 4000`.
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let before: Value = serde_json::from_str(&std::fs::read_to_string(&probe).unwrap()).unwrap();
    let wakes = r.state["wakes"].as_u64().unwrap() - before["wakes"].as_u64().unwrap();
    let redraws = r.state["redraws"].as_u64().unwrap() - before["redraws"].as_u64().unwrap();
    if wakes + redraws > 0 {
        let (a, b) = (before.as_object().unwrap(), r.state.as_object().unwrap());
        for (k, v) in a {
            if b.get(k) != Some(v) && k != "wakes" && k != "redraws" {
                eprintln!("changed while idle: {k}: {v} -> {}", b.get(k).cloned().unwrap_or_default());
            }
        }
    }
    assert_eq!((wakes, redraws), (0, 0), "an idle remote window woke {wakes} times / redrew {redraws} times\n{}", tail(&r.err));
    let ctxt = r.state["remote"]["serverCtxt"].as_u64().unwrap() - before["remote"]["serverCtxt"].as_u64().unwrap();
    assert_eq!(ctxt, 0, "the idle server switched context {ctxt} times in 4 s");
    eprintln!("idle 4 s: app wakes {wakes}, redraws {redraws}, server context switches {ctxt}");
}

#[test]
fn open_folder_lists_the_remote_file_system() {
    let e = env();
    record_remote_trust(&e, false);
    let work = e.ws.parent().unwrap().display().to_string();
    let script = format!(
        "cmd workbench.action.files.openFolder\nwait-for 5000 /quickInput/mode != null\nkey ctrl+a\ntype {work}/\n\
         wait-for 10000 /quickInput/items contains \"proj/\"\nassert-state /quickInput/items/0 \"Open this folder\"\nkey enter\n\
         wait-for 20000 /workspace == \"{work}\"\nwait-for 10000 /remote/tree contains \"proj/\""
    );
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["remote"]["state"], "connected");
    assert_eq!(r.state["title"], "work [WSL: Ubuntu] - Ferrum");
    // A folder without a decision: the trust prompt.
    assert!(r.state["modal"]["message"].as_str().unwrap_or("").contains("trust the authors"), "{}", r.state["modal"]);
}

/// Open Folder by mouse: a click on a listed folder goes into it (its own folders are listed),
/// and a click on "Open this folder" opens the folder shown. A name with a space works the same.
#[test]
fn open_folder_a_click_on_a_listed_folder_goes_into_it() {
    let e = env();
    record_remote_trust(&e, false);
    let work = e.ws.parent().unwrap();
    std::fs::create_dir_all(work.join("My Software/Mono Repo/services")).unwrap();
    let work = work.display().to_string();
    // (rows: "Open this folder", "../", then the folders)
    let row = |name: &str, i: usize| format!("wait-for 10000 /quickInput/items/{i} == \"{name}\"\nsettle\nclick-at /quickInput/rows/{i}\n");
    let script = format!(
        "cmd workbench.action.files.openFolder\nwait-for 5000 /quickInput/mode != null\nkey ctrl+a\ntype {work}/My Software/\n{}wait-for 10000 /quickInput/text == \"{work}/My Software/Mono Repo/\"\n{}wait-for 10000 /quickInput/text == \"{work}/My Software/Mono Repo/services/\"\nassert-state /workspace \"{}\"\n{}wait-for 20000 /workspace == \"{work}/My Software/Mono Repo/services\"\n",
        row("Mono Repo/", 2),
        row("services/", 2),
        e.ws.display(),
        row("Open this folder", 0),
    );
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
}

#[test]
fn local_terminal_beside_the_remote_one() {
    let e = env();
    record_remote_trust(&e, false);
    let r = run(&e, "cmd workbench.action.terminal.newLocal\nwait-for 20000 /panelViews/1/state/tabs/0/pid > 0\nassert-state /panelViews/1/state/tabs/0/remote false");
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert!(r.state["panelViews"][1]["state"]["tabs"][0]["title"].as_str().unwrap().ends_with("(local)"));
}

/// Pin (terminal agents): a remote terminal answers selection queries later; the copy
/// finishes when the answer arrives (the clipboard and the dump's `selection`).
#[test]
fn a_remote_terminals_copy_and_selection_arrive_through_the_query() {
    let e = env();
    record_remote_trust(&e, false);
    let r = run(
        &e,
        "cmd workbench.action.toggleMaximizedPanel\ncmd workbench.action.terminal.toggleTerminal\nwait-for 20000 /panelViews/1/state/tabs/0/pid > 0\n\
         type export PS1='R> '\\n\nwait-term 10000 R>\ntype clear; echo CLR-DONE\\n\nwait-term 10000 CLR-DONE\\nR>\n\
         type echo RCOPY-123\\n\nwait-term 10000 \\nRCOPY-123\ntdblclick 2 3\nkey ctrl+shift+c\n\
         wait-for 10000 /panelViews/1/state/tabs/0/selection == \"RCOPY-123\"\n\
         type echo\nkey space\nkey ctrl+shift+v\nkey enter\nwait-term 10000 \\nRCOPY-123\\nR> echo RCOPY-123\\nRCOPY-123",
    );
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["panelViews"][1]["state"]["tabs"][0]["remote"], true);
}

/// Pin (terminal agents): a remote terminal's link answers go through the same check
/// as a local one: a mailto: target is refused with the notice, an https: one is opened (by a
/// fake opener first on `PATH`, which records it).
#[test]
fn a_remote_terminals_link_answers_open_only_http() {
    use std::os::unix::fs::PermissionsExt;
    let e = env();
    record_remote_trust(&e, false);
    let bin = e.root.join("fakebin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = e.root.join("opened.txt");
    for name in ["xdg-open", "open"] {
        let p = bin.join(name);
        std::fs::write(&p, format!("#!/bin/sh\nprintf '%s\\n' \"$1\" >> '{}'\n", log.display())).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    // Row 0: MAILLINK (cols 0-7, mailto:), HTTPSLINK (9-17, https:), both OSC 8.
    std::fs::write(
        e.ws.join("links.sh"),
        r#"printf '\033]8;;mailto:a@example.org\033\\MAILLINK\033]8;;\033\\ \033]8;;https://example.org/rpin\033\\HTTPSLINK\033]8;;\033\\\n'; echo LINKS-DONE
"#,
    )
    .unwrap();
    let only = "Only http and https links can be opened from the terminal.";
    let script = format!(
        "cmd workbench.action.toggleMaximizedPanel\ncmd workbench.action.terminal.toggleTerminal\nwait-for 20000 /panelViews/1/state/tabs/0/pid > 0\n\
         type export PS1='R> '\\n\nwait-term 10000 R>\ntype clear; sh links.sh\\n\nwait-term 10000 \\nLINKS-DONE\n\
         tctrlclick 0 3\nwait-for 10000 /notifications contains \"{only}\"\ncmd notifications.clearAll\n\
         tctrlmove 0 12\nwait-for 10000 /statusById/terminal.link == \"Ctrl+Click to open: https://example.org/rpin  (shown as \\\"HTTPSLINK\\\")\"\n\
         tctrlclick 0 12\nwait 500\nassert-state /notifications []"
    );
    let r = run_full(&e, &script, &[], None, &[("PATH", &path)], true);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let lines = loop {
        let l: Vec<String> = std::fs::read_to_string(&log).unwrap_or_default().lines().map(str::to_string).collect();
        if !l.is_empty() || std::time::Instant::now() >= deadline {
            break l;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert_eq!(lines, ["https://example.org/rpin"]);
}

/// Screenshots for review (`FERRUM_REMOTE_SHOTS=<dir> cargo test -p ferrum --test remote
/// screenshots -- --ignored`): the remote indicator with explorer + terminal, the remote
/// menu, the disconnected banner.
#[test]
#[ignore]
fn screenshots() {
    let Some(dir) = std::env::var_os("FERRUM_REMOTE_SHOTS").map(PathBuf::from) else { return };
    std::fs::create_dir_all(&dir).unwrap();
    let e = env();
    std::fs::write(e.ws.join(".vscode/settings.json"), "{ \"editor.tabSize\": 4 }").unwrap();
    record_remote_trust(&e, true);
    let shot = |n: &str| dir.join(n).display().to_string();
    let script = format!(
        "wait-for 10000 /remote/tree contains \"src/\"\ncmd workbench.view.explorer\nkey down\nkey right\nwait-for 10000 /remote/tree contains \"src/main.rs\"\n\
         cmd workbench.action.quickOpen\ntype main\nwait-for 10000 /quickInput/items contains \"main.rs\"\nkey enter\nwait-for 10000 /active/text contains \"needle\"\n\
         cmd workbench.action.terminal.toggleTerminal\nwait-for 20000 /panelViews/1/state/tabs/0/pid > 0\n\
         type export PS1='me@Ubuntu:~/proj$ '\\n\nwait-term 10000 $\ntype clear; git status --short; uname -o\\n\nwait-term 10000 Linux\nsettle\nshot {}\n\
         cmd workbench.action.remote.showMenu\nwait-for 5000 /quickInput/items contains \"Show Log\"\nshot {}\nkey escape\n\
         cmd workbench.test.remote.kill\nwait-for 10000 /remote/state == \"disconnected\"\nwait-for 5000 /panelViews/1/state/tabs/0/lost != null\nsettle\nshot {}",
        shot("remote-explorer-terminal.png"),
        shot("remote-menu.png"),
        shot("remote-disconnected.png")
    );
    let r = run_with(&e, &script, &[], Some(&dir.join("final.png")));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
}

// ------------------------------------------------------------------------ remote documents

fn open_cmd(p: &Path) -> String {
    format!("cmd workbench.test.open {{\"path\": \"{}\"}}\nwait-for 10000 /active/loaded == true\n", p.display())
}

fn save_temps(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir).unwrap().flatten().map(|x| x.file_name().to_string_lossy().into_owned()).filter(|n| n.contains("ferrum-save")).collect()
}

/// Edit and save a remote document: the bytes on disk are written by the server (two-phase
/// save), the document is clean afterwards and stays one document per file.
#[test]
fn remote_document_edits_and_saves_through_the_server() {
    let e = env();
    record_remote_trust(&e, false);
    let f = e.ws.join("notes.txt");
    let script = format!(
        "{}assert-state /active/remote true\nassert-state /active/virtual false\nkey ctrl+end\ntype MINE\nassert-state /active/dirty true\n\
         key ctrl+s\nwait-for 10000 /active/dirty == false\n{}assert-state /tabs/1 null",
        open_cmd(&f),
        open_cmd(&f)
    );
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "a needle\nb changed\nMINE");
    assert!(save_temps(&e.ws).is_empty());
}

/// Encodings and line endings survive an edit + save through the server (UTF-16 LE with
/// BOM + CRLF, UTF-8 with BOM); a lossy file asks "Save Anyway"; a read-only file asks
/// "Overwrite" (typed failures end to end).
#[test]
fn remote_document_encodings_lossy_and_read_only() {
    let e = env();
    record_remote_trust(&e, false);
    let u16f = e.ws.join("u16.txt");
    let mut b = vec![0xFF, 0xFE];
    for u in "héllo\r\nwörld\r\n".encode_utf16() {
        b.extend_from_slice(&u.to_le_bytes());
    }
    std::fs::write(&u16f, &b).unwrap();
    let bom = e.ws.join("bom.txt");
    std::fs::write(&bom, b"\xEF\xBB\xBFone\n").unwrap();
    let lossy = e.ws.join("lossy.txt");
    std::fs::write(&lossy, b"ok \xff bytes\n").unwrap();
    let ro = e.ws.join("ro.txt");
    std::fs::write(&ro, "ro\n").unwrap();
    let mut perm = std::fs::metadata(&ro).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perm, 0o444);
    std::fs::set_permissions(&ro, perm).unwrap();
    let script = format!(
        "{}assert-state /active/encoding \"Utf16Le\"\nassert-state /active/eol \"Crlf\"\nkey ctrl+end\ntype X\nkey ctrl+s\nwait-for 10000 /active/dirty == false\n\
         {}assert-state /active/encoding \"Utf8Bom\"\nkey ctrl+end\ntype Y\nkey ctrl+s\nwait-for 10000 /active/dirty == false\n\
         {}key ctrl+end\ntype Z\nkey ctrl+s\nwait-for 10000 /modal/buttons == [\"Save Anyway\",\"Cancel\"]\nkey tab\nkey enter\nwait-for 10000 /active/dirty == false\n\
         {}key ctrl+end\ntype W\nkey ctrl+s\nwait-for 10000 /modal/buttons == [\"Overwrite\",\"Cancel\"]\nassert-state /modal/message \"Failed to save 'ro.txt': the file is read-only.\"\nkey tab\nkey enter\nwait-for 10000 /active/dirty == false",
        open_cmd(&u16f),
        open_cmd(&bom),
        open_cmd(&lossy),
        open_cmd(&ro)
    );
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), r.state["modal"]);
    let mut want = vec![0xFF, 0xFE];
    for u in "héllo\r\nwörld\r\nX".encode_utf16() {
        want.extend_from_slice(&u.to_le_bytes());
    }
    assert_eq!(std::fs::read(&u16f).unwrap(), want);
    assert_eq!(std::fs::read(&bom).unwrap(), b"\xEF\xBB\xBFone\nY");
    assert_eq!(std::fs::read_to_string(&lossy).unwrap(), "ok \u{FFFD} bytes\nZ");
    if !is_root() {
        assert_eq!(std::fs::read_to_string(&ro).unwrap(), "ro\nW");
    }
}

fn is_root() -> bool {
    std::fs::read_to_string("/proc/self/status").ok().and_then(|s| s.lines().find(|l| l.starts_with("Uid:")).map(|l| l.split_whitespace().nth(1) == Some("0"))).unwrap_or(false)
}

/// External changes come from the remote watcher + stamps (no polling): a clean document
/// reloads silently, a dirty one asks (Reload / Keep My Changes) and a manual save then asks
/// Overwrite / Compare / Cancel; a deleted file keeps the buffer, marked deleted, and saving
/// recreates it.
#[test]
fn remote_document_external_change_conflict_and_delete() {
    let e = env();
    record_remote_trust(&e, false);
    let f = e.ws.join("notes.txt");
    let fp = f.display();
    let script = format!(
        "{open}write-file {fp} external one\\n\nwait-for 10000 /active/text == \"external one\\n\"\nassert-state /active/dirty false\n\
         key ctrl+end\ntype MINE\nwrite-file {fp} external two, longer\\n\nwait-for 10000 /active/conflict == true\n\
         assert-state /modal null\nwait-for 5000 /toasts contains \"has changed on disk\"\n\
         key ctrl+s\nwait-for 5000 /modal/buttons == [\"Overwrite\",\"Compare\",\"Cancel\"]\nkey left\nkey enter\n\
         wait-for 10000 /active/title == \"notes.txt (Disk \u{2194} Editor)\"\ncmd workbench.action.closeActiveEditor\n\
         key ctrl+s\nwait-for 5000 /modal/buttons == [\"Overwrite\",\"Compare\",\"Cancel\"]\nkey tab\nkey enter\nwait-for 10000 /active/dirty == false\n\
         dump-state {mid}\n\
         cmd deleteFile {{\"path\": \"{fp}\"}}\nwait-for 5000 /modal/buttons contains \"Move to Trash\"\nkey enter\nwait-for 10000 /active/deleted == true\n\
         key ctrl+s\nwait-for 10000 /active/deleted == false",
        open = open_cmd(&f),
        mid = e.root.join("mid.json").display()
    );
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), r.state["modal"]);
    let mid: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("mid.json")).unwrap()).unwrap();
    assert_eq!(mid["active"]["text"], "external one\nMINE");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "external one\nMINE");
}

/// Save As inside the distro (the host-aware dialog lists the distro), and the refusal of
/// a cross-host Save As.
#[test]
fn remote_save_as_into_the_distro() {
    let e = env();
    record_remote_trust(&e, false);
    let f = e.ws.join("notes.txt");
    let target = e.ws.join("src").join("copy.txt");
    let script = format!(
        "{}key ctrl+end\ntype MINE\nkey ctrl+shift+s\nwait-for 5000 /quickInput/mode != null\nkey ctrl+a\ntype {}\nkey enter\n\
         wait-for 10000 /active/dirty == false\nassert-state /active/path \"{}\"\n\
         cmd workbench.action.files.newUntitledFile\ntype fresh\nkey ctrl+s\nwait-for 5000 /quickInput/mode != null\nkey ctrl+a\ntype {}\nkey enter\n\
         wait-for 10000 /active/dirty == false",
        open_cmd(&f),
        target.display(),
        target.display(),
        e.ws.join("fresh.txt").display()
    );
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), r.state["quickInput"]);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "a needle\nb changed\nMINE");
    assert_eq!(std::fs::read_to_string(e.ws.join("notes.txt")).unwrap(), "a needle\nb changed\n", "the original is untouched");
    assert_eq!(std::fs::read_to_string(e.ws.join("fresh.txt")).unwrap(), "fresh");
    assert_eq!(r.state["active"]["remote"], true);
}

/// Disconnect with unsaved remote work: documents stay open and editable, saving fails fast
/// with "Not connected to WSL: Ubuntu" + Reconnect (no dialog), the journal keeps
/// protecting them; after reconnect each document is re-validated: unchanged -> nothing,
/// changed on disk -> the normal conflict flow. Nothing is lost or silently reloaded.
#[test]
fn remote_documents_survive_a_disconnect_and_are_revalidated_on_reconnect() {
    let e = env();
    record_remote_trust(&e, false);
    let a = e.ws.join("notes.txt");
    let b = e.ws.join("src/main.rs");
    let script = format!(
        "{}key ctrl+end\ntype AAA\n{}key ctrl+end\ntype BBB\n\
         cmd workbench.test.remote.kill\nwait-for 10000 /remote/state == \"disconnected\"\n\
         type CCC\nassert-state /active/dirty true\nkey ctrl+s\n\
         wait-for 5000 /toasts contains \"Not connected to WSL: Ubuntu\"\nassert-state /modal null\n\
         cmd workbench.test.journalFlush\nwait-for 5000 /journal/segments/1 != null\n\
         write-file {} changed while away\\n\n\
         dump-state {}\n\
         cmd ferrum.remote.reconnect\nwait-for 30000 /remote/state == \"connected\"\n\
         wait-for 10000 /toasts contains \"'notes.txt' has changed on disk.\"\nsettle\n\
         assert-state /modal null",
        open_cmd(&a),
        open_cmd(&b),
        a.display(),
        e.root.join("away.json").display()
    );
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}\n{}\n{}", tail(&r.err), r.state["toasts"], r.state["modal"]);
    let away: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("away.json")).unwrap()).unwrap();
    let toast = away["toasts"].as_array().unwrap().iter().find(|t| t["key"] == "remote.saveOffline").expect("offline toast");
    assert_eq!(toast["message"], "Not connected to WSL: Ubuntu: 'main.rs' was not saved. Your changes are kept (and protected by the recovery journal).");
    assert!(toast["buttons"].as_array().unwrap().iter().any(|b| b == "Reconnect"));
    // Journals protect both documents while disconnected.
    assert_eq!(away["journal"]["segments"].as_array().unwrap().len(), 2, "{}", away["journal"]);
    let docs = r.state["docs"].as_array().unwrap();
    let by = |name: &str| docs.iter().find(|d| d["title"] == name).cloned().unwrap();
    // main.rs: unchanged on disk -> kept as it was (dirty, my text); notes.txt: changed on
    // disk -> asked, I kept my changes (conflict), nothing silently reloaded.
    assert_eq!(by("main.rs")["dirty"], true);
    assert!(by("main.rs")["text"].as_str().unwrap().ends_with("BBBCCC"));
    assert_eq!(by("notes.txt")["dirty"], true);
    assert!(by("notes.txt")["text"].as_str().unwrap().ends_with("AAA"));
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "changed while away\n");
}

/// The link stalls (server SIGSTOPped): typing stays responsive (nothing waits for the
/// server), a save times out cleanly with a non-blocking message (the file untouched, the
/// document dirty), and after SIGCONT the next save goes through.
#[test]
fn typing_never_waits_for_a_stalled_server_and_saves_recover() {
    let e = env();
    record_remote_trust(&e, false);
    let f = e.ws.join("notes.txt");
    let script = format!(
        "{}cmd workbench.test.remote.timeout {{\"ms\": 600}}\ncmd workbench.test.remote.stop\n\
         key ctrl+end\nbench-type 300\nassert-state /active/dirty true\nkey ctrl+s\n\
         wait-for 15000 /toasts contains \"did not complete\"\nassert-state /modal null\nassert-state /active/dirty true\n\
         type more\ndump-state {}\n\
         cmd workbench.test.remote.cont\ncmd workbench.test.remote.timeout {{\"ms\": 30000}}\nkey ctrl+s\nwait-for 15000 /active/dirty == false",
        open_cmd(&f),
        e.root.join("stalled.json").display()
    );
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), r.state["toasts"]);
    let st: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("stalled.json")).unwrap()).unwrap();
    let toast = st["toasts"].as_array().unwrap().iter().find(|t| t["key"] == "remote.saveIncomplete").expect("toast");
    assert!(toast["message"].as_str().unwrap().contains("The file was not changed; your changes are kept."), "{toast}");
    // Typing latency while the server was stopped (bench-type measures keypress to frame).
    let p95 = st["benchType"]["p95_ms"].as_f64().expect("bench-type stats");
    assert!(p95 < 50.0, "typing p95 {p95} ms while the server was stalled");
    let text = std::fs::read_to_string(&f).unwrap();
    assert!(text.starts_with("a needle\nb changed\n") && text.ends_with("more"), "{text}");
}

fn journal_files(e: &Env) -> Vec<PathBuf> {
    let root = e.cfg.join("state").join("journals");
    let mut v = Vec::new();
    for d in std::fs::read_dir(&root).into_iter().flatten().flatten() {
        for f in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
            v.push(f.path());
        }
    }
    v.sort();
    v
}

/// Crash recovery of a remote document: the client is killed mid-typing; the journal (on
/// the client, keyed `test+Ubuntu:<path>`) survives; a start whose host cannot be reached
/// leaves it untouched; the next start that connects reopens the document and restores the
/// unsaved text against the bytes the server sends ("undecided" restored state, Keep /
/// Discard as for a local file).
#[test]
fn remote_document_journal_survives_a_client_crash_and_is_restored_after_connect() {
    let e = env();
    record_remote_trust(&e, false);
    let f = e.ws.join("notes.txt");
    let script = format!("{}key ctrl+end\ntype UNSAVED\ncmd workbench.test.journalFlush\ncrash", open_cmd(&f));
    let r = run(&e, &script);
    assert_eq!(r.code, 99, "{}", tail(&r.err));
    let files = journal_files(&e);
    assert_eq!(files.len(), 1, "{files:?}");
    let dir_name = files[0].parent().unwrap().file_name().unwrap().to_string_lossy().into_owned();
    let key = format!("test+Ubuntu:{}", f.display());
    assert_eq!(dir_name, format!("{:032x}", ferrum_text::hash::hash128(key.as_bytes())), "keyed by the remote identity");
    let before = std::fs::read(&files[0]).unwrap();
    // The host cannot be reached: nothing is opened, the journal is untouched.
    let r = run_full(&e, "wait-for 30000 /remote/state contains \"failed\"\nsettle\nassert-state /docs []", &[], None, &[("FERRUM_TEST_SERVER", "/nonexistent/ferrum-server")], false);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), r.state["remote"]);
    assert_eq!(journal_files(&e), files);
    assert_eq!(std::fs::read(&files[0]).unwrap(), before, "a journal of an unreachable host was touched");
    // Connected: reopened and restored (the document is dirty with the unsaved text).
    let r = run(&e, "wait-for 10000 /toasts contains \"Restored unsaved changes to 'notes.txt'\"\nwait-for 10000 /active/loaded == true");
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), r.state["toasts"]);
    assert_eq!(r.state["active"]["remote"], true);
    assert_eq!(r.state["active"]["dirty"], true);
    assert_eq!(r.state["active"]["text"], "a needle\nb changed\nUNSAVED");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "a needle\nb changed\n", "recovery never writes the file");
}

/// Save-protocol crash points of a remote save (the client is killed): before the saved
/// record (disk unchanged: everything restored), after the saved record but before the
/// server's rename (the prepared temp file is removed when the pipe closes; disk unchanged:
/// restored), after the commit (disk = the saved text: nothing to restore, journal gone).
#[test]
fn remote_save_crash_points() {
    for (point, want_restored, want_disk) in [
        ("save.beforeSavedRecord", true, "a needle\nb changed\n"),
        ("save.beforeCommit", true, "a needle\nb changed\n"),
        ("save.afterRename", false, "a needle\nb changed\nX"),
    ] {
        let e = env();
        record_remote_trust(&e, false);
        let f = e.ws.join("notes.txt");
        let script = format!("{}key ctrl+end\ntype X\ncmd workbench.test.journalFlush\ncmd workbench.test.crashAt {{\"point\": \"{point}\"}}\nkey ctrl+s\nwait 20000", open_cmd(&f));
        let r = run(&e, &script);
        assert_eq!(r.code, 99, "{point}: {}", tail(&r.err));
        // The server (its pipe closed) aborts a prepared save: no temp file stays.
        let t0 = std::time::Instant::now();
        while !save_temps(&e.ws).is_empty() && t0.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(save_temps(&e.ws).is_empty(), "{point}: {:?}", save_temps(&e.ws));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), want_disk, "{point}");
        let r = run(&e, "wait 300\nsettle\nwait 300\nsettle");
        assert_eq!(r.code, 0, "{point}: {}", tail(&r.err));
        let restored = r.state["toasts"].as_array().unwrap().iter().any(|t| t["message"].as_str().unwrap_or("").contains("Restored unsaved changes"));
        assert_eq!(restored, want_restored, "{point}: {}", r.state["toasts"]);
        if want_restored {
            assert_eq!(r.state["active"]["text"], "a needle\nb changed\nX", "{point}");
        } else {
            assert!(journal_files(&e).is_empty(), "{point}: {:?}", journal_files(&e));
        }
    }
}

/// Sessions of a remote folder: open tabs and cursors come back on the next connect
/// (keyed by `test+Ubuntu:<folder>`, tabs by remote keys).
#[test]
fn remote_session_restores_tabs_and_cursors() {
    let e = env();
    record_remote_trust(&e, false);
    let a = e.ws.join("notes.txt");
    let b = e.ws.join("src/main.rs");
    let r = run(&e, &format!("{}key down\n{}key down\nkey down\nkey end", open_cmd(&a), open_cmd(&b)));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let st = std::fs::read_to_string(e.cfg.join("state.json")).unwrap();
    assert!(st.contains(&format!("test+Ubuntu:{}", b.display())), "{st}");
    let r = run(&e, "wait-for 10000 /tabs/1 != null\nwait-for 10000 /active/loaded == true");
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let titles: Vec<&str> = r.state["tabs"].as_array().unwrap().iter().filter_map(|t| t["title"].as_str()).collect();
    assert_eq!(titles, vec!["notes.txt", "main.rs"]);
    assert_eq!(r.state["active"]["title"], "main.rs");
    assert_eq!(r.state["active"]["cursors"][0]["line"], 3);
    assert_eq!(r.state["active"]["remote"], true);
}

/// Autosave modes on remote documents: afterDelay writes through the server; while the host
/// is disconnected autosave skips silently (status hint, no dialog, no toast).
#[test]
fn remote_autosave_after_delay_and_while_disconnected() {
    let e = env();
    record_remote_trust(&e, false);
    std::fs::write(e.cfg.join("settings.json"), r#"{ "files.autoSave": "afterDelay", "files.autoSaveDelay": 50 }"#).unwrap();
    let f = e.ws.join("notes.txt");
    let script = format!(
        "{}key ctrl+end\ntype AUTO\nadvance 100\nwait-for 10000 /active/dirty == false\n\
         cmd workbench.test.remote.kill\nwait-for 10000 /remote/state == \"disconnected\"\ntype LATER\nadvance 200\nwait 200\nsettle\n\
         assert-state /active/dirty true\nassert-state /modal null\nassert-state /statusById/status.editor.autosaveSkipped \"Not auto-saved\"",
        open_cmd(&f)
    );
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), r.state["statusById"]);
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "a needle\nb changed\nAUTO");
    assert!(r.state["toasts"].as_array().unwrap().iter().all(|t| t["key"] != "remote.saveOffline"));
}

// ------------------------------------------------------------------------ remote LSP

const FAKE_LSP: &str = env!("CARGO_BIN_EXE_ferrum-fake-lsp");

/// The fake language server (runs INSIDE the "distro": a child of the server) configured by
/// `fake`, as the user's Rust server; plus extra user `settings`. Returns (fake config,
/// server copies dir, message log).
fn with_fake_lsp(e: &Env, fake: Value, settings: Value) -> (PathBuf, PathBuf, PathBuf) {
    let docs = e.root.join("lspdocs");
    std::fs::create_dir_all(&docs).unwrap();
    let log = e.root.join("fake.jsonl");
    let mut fake = fake;
    fake["doc_dir"] = serde_json::json!(docs.to_string_lossy());
    fake["log"] = serde_json::json!(log.to_string_lossy());
    let cfg = e.root.join("fake.json");
    std::fs::write(&cfg, fake.to_string()).unwrap();
    let mut s = serde_json::json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE_LSP, "args": [] } } });
    if let Value::Object(extra) = settings {
        for (k, v) in extra {
            s[k] = v;
        }
    }
    std::fs::write(e.cfg.join("settings.json"), s.to_string()).unwrap();
    (cfg, docs, log)
}

fn lsp_received(log: &Path) -> Vec<Value> {
    std::fs::read_to_string(log).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

const LSP_READY: &str = "wait-for 20000 /lsp/servers/0/status == \"Ready\"";

/// Language servers run inside the distro (through the server), see the REMOTE file URIs,
/// stay in sync through incremental didChange, format on save (bounded wait) and answer
/// go-to-definition into a file outside the workspace, which opens as a remote document.
#[test]
fn remote_language_server_sync_format_on_save_and_definition_outside_the_workspace() {
    let e = env();
    record_remote_trust(&e, true);
    let outside = e.root.join("registry").join("dep.rs");
    std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
    std::fs::write(&outside, "// dependency\npub fn dep() {}\n").unwrap();
    let f = e.ws.join("src/main.rs");
    let ins = serde_json::json!([ { "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "// formatted\n" } ]);
    let (cfg, docs, log) = with_fake_lsp(
        &e,
        serde_json::json!({ "responses": {
            "textDocument/formatting": { "result": ins },
            "textDocument/definition": { "result": [ { "uri": format!("file://{}", outside.display()), "range": {"start": {"line": 1, "character": 7}, "end": {"line": 1, "character": 10}} } ] }
        } }),
        serde_json::json!({ "editor.formatOnSave": true }),
    );
    let script = format!(
        "{}{LSP_READY}\nkey ctrl+end\ntype // é 😀 more\nkey ctrl+home\nkey down\ntype x\nkey backspace\nkey ctrl+s\nwait-for 10000 /active/dirty == false\nsettle\n\
         wait-for 5000 /lsp/pendingRequests == 0\ndump-state {}\nkey f12\nwait-for 10000 /active/path == \"{}\"\nwait-for 5000 /active/cursors/0/line == 2",
        open_cmd(&f),
        e.root.join("synced.json").display(),
        outside.display()
    );
    let r = run_full(&e, &script, &[], None, &[("FERRUM_FAKE_LSP", cfg.to_str().unwrap())], true);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), serde_json::to_string_pretty(&r.state["lsp"]["log"]).unwrap_or_default());
    let st: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("synced.json")).unwrap()).unwrap();
    let d = &st["lsp"]["docs"][0];
    assert_eq!(d["uri"], format!("file://{}", f.display()), "the server sees the remote file URI");
    let server_copy = std::fs::read_to_string(docs.join("main.rs")).unwrap();
    assert_eq!(server_copy, d["text"].as_str().unwrap(), "the server's copy diverged");
    let disk = std::fs::read_to_string(&f).unwrap();
    assert!(disk.starts_with("// formatted\nfn main()"), "format on save: {disk}");
    assert_eq!(disk, server_copy);
    let msgs = lsp_received(&log);
    assert!(msgs.iter().all(|m| m.get("fake_error").is_none()));
    assert!(msgs.iter().any(|m| m["method"] == "textDocument/didSave"));
    // The definition outside the workspace opened as a REMOTE document (never a local path).
    assert_eq!(r.state["active"]["remote"], true);
    assert_eq!(r.state["active"]["text"], "// dependency\npub fn dep() {}\n");
}

/// No language server for an untrusted remote folder: the client does not ask, and the
/// server would refuse anyway (tested on the protocol level in `ferrum-server`).
#[test]
fn untrusted_remote_folder_gets_no_language_server() {
    let e = env();
    record_remote_trust(&e, false);
    let f = e.ws.join("src/main.rs");
    let (cfg, _docs, log) = with_fake_lsp(&e, serde_json::json!({}), serde_json::json!({}));
    let script = format!("{}wait 500\nsettle\nassert-state /lsp/docs []\nassert-state /lsp/servers []", open_cmd(&f));
    let r = run_full(&e, &script, &[], None, &[("FERRUM_FAKE_LSP", cfg.to_str().unwrap())], true);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), r.state["lsp"]);
    assert!(lsp_received(&log).is_empty(), "a language server ran for an untrusted folder");
}

/// The SCM gutter of a remote document: HEAD's text comes from the server (`GitHead`), the
/// diff follows every edit; search sees the unsaved text of remote buffers and replaces a
/// single match in a remote file (in its document).
#[test]
fn remote_gutter_search_in_unsaved_buffers_and_single_match_replace() {
    let e = env();
    record_remote_trust(&e, false);
    let f = e.ws.join("notes.txt");
    let script = format!(
        "{}wait-for 10000 /scm/gutter/0/hunks/0/kind == \"Modified\"\nkey ctrl+end\ntype zebra unsaved\nwait-for 10000 /scm/gutter/0/hunks/0/newLines == 2\n\
         key ctrl+shift+f\ntype zebra\nwait-state 10000 {SEARCH}/results 1\nwait-state {SEARCH}/status \"done\"\nkey escape\n\
         cmd workbench.action.closeAllEditors\nkey tab\nkey enter\nsettle\n\
         key ctrl+shift+h\nkey ctrl+a\ntype needle\nwait-state 10000 {SEARCH}/results 3\nwait-state {SEARCH}/status \"done\"\nkey tab\ntype pin\nkey down\nkey down\n\
         cmd search.action.replaceSelected\nwait-state 10000 {SEARCH}/replacing 0\nsettle",
        open_cmd(&f)
    );
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}\n{}\n{}", tail(&r.err), r.state["scm"], r.state["sidebarViews"][1]["state"]);
    // The single match was replaced in the (now open) remote document, unsaved.
    let docs = r.state["docs"].as_array().unwrap();
    let edited: Vec<&Value> = docs.iter().filter(|d| d["dirty"] == true).collect();
    assert_eq!(edited.len(), 1, "{docs:?}");
    assert_eq!(edited[0]["remote"], true);
    assert!(edited[0]["text"].as_str().unwrap().contains("pin"), "{}", edited[0]["text"]);
}

fn open_close_pairing(msgs: &[Value]) -> std::collections::BTreeSet<String> {
    let mut open = std::collections::BTreeSet::new();
    for m in msgs {
        let u = m["params"]["textDocument"]["uri"].as_str().unwrap_or("").to_string();
        match m["method"].as_str() {
            Some("textDocument/didOpen") => assert!(open.insert(u.clone()), "second didOpen without didClose for {u}"),
            Some("textDocument/didClose") => assert!(open.remove(&u), "didClose without didOpen for {u}"),
            _ => {}
        }
    }
    open
}

/// The LSP mirror invariant on the REMOTE host (the random-operations script of
/// `tests/lsp.rs`, adapted: Save As through the host-aware dialog): typing, multi-cursor,
/// undo / redo, format, rename, code actions, search replace, revert, explorer renames,
/// Save As, close / reopen — the language server inside the distro holds exactly every
/// buffer, URIs open / close in strict pairs, and the remote gutter equals a fresh diff.
#[test]
fn remote_random_operations_keep_every_mirror_exact() {
    let e = env();
    record_remote_trust(&e, true);
    let ins = |t: &str| serde_json::json!([ { "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": t } ]);
    let (cfg, docs_dir, log) = with_fake_lsp(
        &e,
        serde_json::json!({ "responses": {
            "textDocument/formatting": { "result": ins("// f\n") },
            "textDocument/prepareRename": { "result": { "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "placeholder": "nm" } },
            "textDocument/rename": { "result": { "documentChanges": [ { "textDocument": { "uri": "$URI", "version": "$VERSION" }, "edits": ins("r") } ] } },
            "textDocument/codeAction": { "result": [ { "title": "Insert", "kind": "quickfix", "edit": { "changes": { "$URI": ins("// ca\n") } } } ] }
        } }),
        serde_json::json!({ "editor.formatOnSave": true, "files.trimTrailingWhitespace": true, "files.insertFinalNewline": true }),
    );
    let main = e.ws.join("main.rs");
    std::fs::write(&main, "fn main() {\n    let alpha = 1;   \n    let beta = alpha + 2;\n}\n// é ü 😀 tail").unwrap();
    std::fs::write(e.ws.join("a_p1.rs"), "// preview one alpha\n").unwrap();
    std::fs::write(e.ws.join("b_ren_0.rs"), "fn ren() { alpha }\n").unwrap();
    std::fs::write(e.ws.join("other.rs"), "pub fn other() -> i32 { alpha() }\n").unwrap();
    git(&e.ws, &["add", "-A"]);
    git(&e.ws, &["-c", "user.name=T", "-c", "user.email=t@e", "commit", "-qm", "rs"]);
    std::fs::write(&main, "fn main() {\n    let alpha = 10;   \n    let beta = alpha + 2;\n    extra();\n}\n// é ü 😀 tail").unwrap();
    let ws = e.ws.display().to_string();
    let s_view = "/sidebarViews/1/state";
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut rnd = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let words = ["x", "foo", "é", "😀", "ab cd", "{", "(", ";", "alpha", "日本", "  "];
    let back = "key escape\ncmd workbench.action.focusActiveEditorGroup";
    let tracked = "wait-for 5000 /lsp/activeTracked == true\nwait-for 5000 /lsp/pendingRequests == 0";
    let mut script = vec![
        format!("{}{}{}", open_cmd(&e.ws.join("other.rs")), open_cmd(&e.ws.join("b_ren_0.rs")), open_cmd(&main)),
        LSP_READY.to_string(),
    ];
    let (mut ren, mut saved) = (0u32, 0u32);
    for _ in 0..160 {
        let step = match rnd(30) {
            0..=6 => format!("text {}", words[rnd(words.len() as u64) as usize]),
            7 => "key enter".into(),
            8 => "key backspace".into(),
            9 => "key ctrl+d".into(),
            10 => "key ctrl+z".into(),
            11 => "key ctrl+y".into(),
            12 => "key alt+down".into(),
            13 => ["key up", "key down", "key home", "key end", "key ctrl+end", "key ctrl+home"][rnd(6) as usize].to_string(),
            14 => format!("{tracked}\ncmd editor.action.formatDocument"),
            15 => "key ctrl+s\nsettle".into(),
            16 => format!("{tracked}\nkey ctrl+home\nkey f2\nwait-for 3000 /lsp/rename != null\ntype zz\nkey enter\n{back}"),
            17 => format!("{tracked}\ncmd editor.action.quickFix\nwait-for 3000 /contextMenu != null\nkey enter\n{back}"),
            18 => format!(
                "cmd workbench.action.replaceInFiles\nkey ctrl+a\ntype alpha\nwait-for 5000 {s_view}/status == \"done\"\nkey tab\nkey ctrl+a\ntype alpha2\n\
                 cmd search.action.replaceAllNoConfirm\nwait-for 5000 {s_view}/replacing == 0\nsettle\n{back}"
            ),
            19 => "key ctrl+a\ncmd git.revertSelectedRanges\nkey ctrl+home".into(),
            21 => {
                ren += 1;
                format!("cmd workbench.view.explorer\ncmd renameFile {{\"path\":\"{ws}/b_ren_{}.rs\"}}\nkey ctrl+a\ntype b_ren_{ren}.rs\nkey enter\nsettle\n{back}", ren - 1)
            }
            22 => {
                saved += 1;
                format!("cmd workbench.action.files.saveAs\nwait-for 5000 /quickInput/mode != null\nkey ctrl+a\ntype {ws}/zz_saved_{saved}.rs\nkey enter\nsettle\n{back}")
            }
            23 => format!("cmd workbench.action.closeActiveEditor\nkey enter\nsettle\ncmd workbench.action.reopenClosedEditor\nsettle\n{back}"),
            24 => "cmd workbench.action.nextEditor".into(),
            25 => "key ctrl+shift+k".into(),
            26 => "key ctrl+/".into(),
            _ => "type ok".into(),
        };
        script.push(step);
    }
    script.push("settle\nwait-for 10000 /lsp/pendingRequests == 0\nwait-for 5000 /lsp/pendingSaves == 0\nwait-for 5000 /lsp/editJobs == 0\nsettle".into());
    script.push("wait-for 10000 /scm/allFresh == true\nsettle".into());
    let r = run_full(&e, &script.join("\n"), &[], None, &[("FERRUM_FAKE_LSP", cfg.to_str().unwrap())], true);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), serde_json::to_string_pretty(&r.state["lsp"]["log"]).unwrap_or_default());
    let msgs = lsp_received(&log);
    assert!(msgs.iter().all(|m| m.get("fake_error").is_none()), "fake server errors: {:?}", msgs.iter().filter(|m| m.get("fake_error").is_some()).collect::<Vec<_>>());
    let still_open = open_close_pairing(&msgs);
    let docs = r.state["lsp"]["docs"].as_array().unwrap();
    let tracked_uris: std::collections::BTreeSet<String> = docs.iter().map(|d| d["uri"].as_str().unwrap().to_string()).collect();
    assert_eq!(still_open, tracked_uris, "the server's open documents differ from the editor's");
    assert!(docs.len() >= 2, "{docs:?}");
    for d in docs {
        assert!(d["uri"].as_str().unwrap().starts_with(&format!("file://{}", e.ws.display())), "remote URI: {}", d["uri"]);
        let name = d["uri"].as_str().unwrap().rsplit('/').next().unwrap();
        let server = std::fs::read_to_string(docs_dir.join(name)).unwrap_or_else(|_| panic!("no server copy of {name}"));
        assert_eq!(server, d["text"].as_str().unwrap(), "server copy of {name} diverged from the buffer");
    }
    for m in ["textDocument/formatting", "textDocument/rename", "textDocument/codeAction", "textDocument/didSave", "textDocument/didClose"] {
        assert!(msgs.iter().any(|x| x["method"] == m), "no {m} in the run");
    }
    // Remote gutter == a fresh diff against HEAD for every open file.
    for g in r.state["scm"]["gutter"].as_array().unwrap() {
        let path = g["path"].as_str().unwrap();
        let uri = format!("file://{path}");
        let Some(text) = docs.iter().find(|d| d["uri"] == uri).and_then(|d| d["text"].as_str()) else { continue };
        let rel = Path::new(path).strip_prefix(&e.ws).unwrap().to_string_lossy().into_owned();
        let head = Command::new("git").args(["show", &format!("HEAD:{rel}")]).current_dir(&e.ws).output().unwrap();
        let expect: Vec<Value> = if head.status.success() {
            ferrum_workspace::git::diff_hunks(&String::from_utf8_lossy(&head.stdout), text)
                .iter()
                .map(|h| serde_json::json!({ "kind": format!("{:?}", h.kind), "newStart": h.new_start, "newLines": h.new_lines, "oldStart": h.old_start, "oldLines": h.old_lines }))
                .collect()
        } else {
            Vec::new()
        };
        assert_eq!(g["hunks"], serde_json::json!(expect), "gutter of {rel} differs from a fresh diff");
    }
}

/// The app on the remote test host as a child process the test can kill (stdout / stderr
/// to files in `e.root`).
fn spawn_app(e: &Env, script: &str) -> std::process::Child {
    let sp = e.root.join(format!("script-{}.txt", n()));
    let prelude = "wait-for 30000 /remote/state == \"connected\"\nwait-for 20000 /workspace != null\n";
    std::fs::write(&sp, format!("{prelude}{}", deliberate(script))).unwrap();
    let log = std::fs::File::create(e.root.join(format!("kill-{}.log", n()))).unwrap();
    Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .arg("--no-render")
        .arg("--script")
        .arg(&sp)
        .arg("--remote")
        .arg("test+direct:Ubuntu")
        .arg(&e.ws)
        .env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", std::path::Path::new(&e.cfg).join("state"))
        .env("FERRUM_TEST_SERVER", server_bin())
        .env("HOME", &e.home)
        .env("SHELL", "/bin/sh")
        .env("XDG_DATA_HOME", e.root.join("xdg"))
        .env("FERRUM_LOG", "warn")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(log)
        .spawn()
        .expect("spawn ferrum")
}

/// Kill harness, client side (>= 100 kills): the editor is SIGKILLed at a pseudo-random
/// moment while typing / journaling / saving a remote document. After every kill: the remote
/// file is exactly one of the states that were saved (never partial), no save temp file
/// survives (the server aborts a prepared save when the pipe closes), and the next start
/// recovers every change that was durable (a marker file written right after the journal
/// flush proves durability) — nothing beyond what was typed.
#[test]
fn kill_harness_client_kills_while_editing_and_saving_remote_documents() {
    let e = env();
    record_remote_trust(&e, false);
    let f = e.ws.join("notes.txt");
    std::fs::write(&f, "start\n").unwrap();
    let kills: u64 = std::env::var("FERRUM_KILLS").ok().and_then(|v| v.parse().ok()).unwrap_or(100);
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut rnd = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let mut disk = "start\n".to_string();
    let mut restored_any = 0;
    // How many kills left durable unsaved work to restore (the share is reported).
    let mut dirty_at_kill = 0;
    for i in 0..kills {
        let marker_l = e.root.join(format!("durable-L-{i}"));
        let marker_u = e.root.join(format!("durable-U-{i}"));
        let state = e.root.join(format!("kill-state-{i}.json"));
        // Start: open (a leftover journal is recovered on load), dump what we found, then
        // type a saved line and an unsaved tail, journaling each durably.
        let script = format!(
            "{}wait 50\nsettle\ndump-state {}\nkey ctrl+end\ntype L{i}\\n\ncmd workbench.test.journalFlush\nwrite-file {} x\n\
             key ctrl+s\nwait-for 10000 /active/saving == false\ntype U{i}\ncmd workbench.test.journalFlush\nwrite-file {} x\nwait 100000",
            open_cmd(&f),
            state.display(),
            marker_l.display(),
            marker_u.display()
        );
        let mut child = spawn_app(&e, &script);
        // Pseudo-random kill moment (the app reaches the edit phase after ~50-150 ms; later kills, so more of them land after the unsaved tail is durable).
        let delay = 60 + rnd(900);
        let t0 = std::time::Instant::now();
        while t0.elapsed() < std::time::Duration::from_millis(delay) {
            if child.try_wait().ok().flatten().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let _ = child.kill();
        let _ = child.wait();
        if marker_u.exists() {
            dirty_at_kill += 1;
        }
        // The server notices the closed pipe and exits; it aborts a prepared save.
        let t0 = std::time::Instant::now();
        while !save_temps(&e.ws).is_empty() && t0.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(save_temps(&e.ws).is_empty(), "kill {i}: temp left {:?}", save_temps(&e.ws));
        // What the start of this run saw (restored from the previous kill's journal).
        if let Ok(t) = std::fs::read_to_string(&state)
            && let Ok(v) = serde_json::from_str::<Value>(&t)
            && let Some(text) = v["active"]["text"].as_str()
        {
            if v["active"]["dirty"] == true {
                restored_any += 1;
            }
            // The restored text is the disk text, or the disk text plus what the previous run
            // typed (both its lines, or just the saved one), nothing else.
            assert!(text.starts_with(&disk[..disk.len().min(text.len())]) || text == disk, "kill {i}: restored {text:?} vs disk {disk:?}");
        }
        let now = std::fs::read_to_string(&f).unwrap();
        // Never partial: the file is the previous state, or the previous state plus this
        // run's saved line, plus (only from a restored previous run) that run's tail.
        let ok = now == disk || now.ends_with(&format!("L{i}\n")) && now.len() > disk.len();
        assert!(ok, "kill {i}: disk {now:?} (was {disk:?})");
        disk = now;
        // Durable work is recoverable: start again (no kill) and look at the document.
        if marker_l.exists() || marker_u.exists() {
            let r = run(&e, &format!("{}wait 50\nsettle", open_cmd(&f)));
            assert_eq!(r.code, 0, "kill {i}: {}", tail(&r.err));
            let text = r.state["active"]["text"].as_str().unwrap_or("").to_string();
            if r.state["active"]["dirty"] == true {
                restored_any += 1;
            }
            if marker_u.exists() {
                assert!(text.contains(&format!("U{i}")), "kill {i}: durable unsaved tail lost: {text:?}");
            }
            if marker_l.exists() {
                assert!(text.contains(&format!("L{i}")), "kill {i}: durable line lost: {text:?}");
            }
            // That run ended normally (decided quit: no journal left); keep the disk state as
            // the base of the next round, and drop the recovered tail: the next run starts
            // from the disk text.
            let _ = std::fs::remove_dir_all(e.cfg.join("state").join("journals"));
        }
    }
    eprintln!("{kills} client kills; durable unsaved work at the kill {dirty_at_kill} times ({:.0}%); restored a dirty document {restored_any} times; final disk {} bytes", 100.0 * dirty_at_kill as f64 / kills.max(1) as f64, disk.len());
    assert!(kills < 50 || restored_any > 0, "no kill ever left durable unsaved work to recover: the harness does not reach the edit phase");
}

/// Kill harness, server side (>= 100 kills): the server is killed at pseudo-random points
/// around saves of a remote document (before the save, right after Ctrl+S, after it
/// completed); each time the window reconnects, the document is re-validated (a save whose
/// commit landed before the kill is recognised by the bytes' identity), saved again, and in
/// the end the file equals the buffer exactly; no temp file is ever left behind once a later
/// save swept it.
#[test]
fn kill_harness_server_kills_around_remote_saves() {
    let e = env();
    record_remote_trust(&e, false);
    let f = e.ws.join("notes.txt");
    std::fs::write(&f, "start\n").unwrap();
    let kills: u64 = std::env::var("FERRUM_KILLS").ok().and_then(|v| v.parse().ok()).unwrap_or(100);
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut rnd = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let mut script = open_cmd(&f);
    let mut unsaved_at_kill = 0;
    for i in 0..kills {
        script.push_str(&format!("key ctrl+end\ntype k{i}\\n\n"));
        match rnd(3) {
            0 => {
                unsaved_at_kill += 1;
                script.push_str("cmd workbench.test.remote.kill\n");
            }
            1 => script.push_str("key ctrl+s\ncmd workbench.test.remote.kill\n"),
            _ => script.push_str("key ctrl+s\nwait-for 10000 /active/saving == false\ncmd workbench.test.remote.kill\n"),
        }
        script.push_str(
            &"wait-for 10000 /remote/state == \"disconnected\"\ncmd ferrum.remote.reconnect\nwait-for 30000 /remote/state == \"connected\"\nsettle\n\
             dump-state LAST\nkey ctrl+s\nwait-for 10000 /active/dirty == false\n"
                .replace("LAST", &e.root.join("last-cycle.json").display().to_string()),
        );
    }
    script.push_str("settle\nassert-state /active/dirty false");
    let r = run(&e, &script);
    let last = std::fs::read_to_string(e.root.join("last-cycle.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or(Value::Null);
    assert_eq!(r.code, 0, "{}\nlast cycle before its save: modal {} toasts {} active {}", tail(&r.err), last["modal"], last["toasts"], serde_json::json!({"dirty": last["active"]["dirty"], "saving": last["active"]["saving"], "conflict": last["active"]["conflict"], "loaded": last["active"]["loaded"], "deleted": last["active"]["deleted"]}));
    let text = r.state["active"]["text"].as_str().unwrap().to_string();
    assert_eq!(std::fs::read_to_string(&f).unwrap(), text, "the file differs from the buffer");
    for i in 0..kills {
        assert!(text.contains(&format!("k{i}\n")), "edit {i} lost");
    }
    assert!(save_temps(&e.ws).is_empty(), "temps: {:?}", save_temps(&e.ws));
    eprintln!("{kills} server kills; {unsaved_at_kill} of them ({:.0}%) with unsaved work at the kill, more with a save in flight; final file {} bytes", 100.0 * unsaved_at_kill as f64 / kills.max(1) as f64, text.len());
}

/// Energy: an idle WSL window with remote documents open (one dirty, journaled) and a
/// language server attached: zero app wakes and redraws, zero server context switches and
/// zero bytes on the link over 4 s (once the language server's supervision parked: a few
/// quiet samples after its last message).
#[test]
fn idle_remote_window_with_documents_and_a_language_server_does_not_wake() {
    let e = env();
    record_remote_trust(&e, true);
    let (cfg, _docs, _log) = with_fake_lsp(&e, serde_json::json!({}), serde_json::json!({}));
    let probe = e.root.join("probe.json");
    let script = format!(
        "{}{}{LSP_READY}\nkey ctrl+end\ntype unsaved\ncmd workbench.test.journalFlush\nwait 10000\nsettle\ndump-state {}\nwait 4000",
        open_cmd(&e.ws.join("notes.txt")),
        open_cmd(&e.ws.join("src/main.rs")),
        probe.display()
    );
    let r = run_full(&e, &script, &[], None, &[("FERRUM_FAKE_LSP", cfg.to_str().unwrap())], true);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let before: Value = serde_json::from_str(&std::fs::read_to_string(&probe).unwrap()).unwrap();
    let d = |k: &str| r.state[k].as_u64().unwrap() - before[k].as_u64().unwrap();
    let ctxt = r.state["remote"]["serverCtxt"].as_u64().unwrap() - before["remote"]["serverCtxt"].as_u64().unwrap();
    let sent = r.state["remote"]["linkBytes"]["sent"].as_u64().unwrap() - before["remote"]["linkBytes"]["sent"].as_u64().unwrap();
    let recv = r.state["remote"]["linkBytes"]["received"].as_u64().unwrap() - before["remote"]["linkBytes"]["received"].as_u64().unwrap();
    eprintln!("idle 4 s with documents + language server: app wakes {}, redraws {}, server context switches {ctxt}, link bytes {sent} sent / {recv} received", d("wakes"), d("redraws"));
    assert_eq!((d("wakes"), d("redraws")), (0, 0), "the idle app woke up");
    assert_eq!(ctxt, 0, "the idle server switched context {ctxt} times");
    assert_eq!((sent, recv), (0, 0), "bytes moved on an idle link");
    assert_eq!(r.state["lsp"]["docs"].as_array().unwrap().len(), 1, "main.rs is open on the language server");
}

/// Every way to open a terminal in a connected WSL window yields a terminal INSIDE the
/// distro (toggle, New Terminal, Ctrl+Shift+`, Run Selected Text, the restored panel's
/// placeholder); only "Create New Local Terminal" gives a local shell, named `(local)`.
/// Windows shell settings never choose the distro's shell.
#[test]
fn every_terminal_entry_point_in_a_wsl_window_is_remote() {
    let e = env();
    record_remote_trust(&e, false);
    std::fs::write(
        e.cfg.join("settings.json"),
        r#"{ "terminal.integrated.shell.windows": "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe", "terminal.integrated.defaultProfile.windows": "PowerShell" }"#,
    )
    .unwrap();
    let f = e.ws.join("notes.txt");
    let script = format!(
        "assert-state /terminalDefault/remote true\n\
         cmd workbench.action.terminal.toggleTerminal\nwait-for 20000 /panelViews/1/state/tabs/0/pid > 0\n\
         cmd workbench.action.terminal.new\nwait-for 20000 /panelViews/1/state/tabs/1/pid > 0\n\
         key ctrl+shift+`\nwait-for 20000 /panelViews/1/state/tabs/2/pid > 0\n\
         {}key ctrl+a\ncmd workbench.action.terminal.runSelectedText\nwait-for 20000 /panelViews/1/state/tabs/2/pid > 0\n\
         cmd workbench.action.terminal.newLocal\nwait-for 20000 /panelViews/1/state/tabs/3/pid > 0",
        open_cmd(&f)
    );
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), r.state["panelViews"][1]["state"]);
    let tabs = r.state["panelViews"][1]["state"]["tabs"].as_array().unwrap();
    assert_eq!(tabs.len(), 4, "{tabs:?}");
    for t in &tabs[..3] {
        assert_eq!(t["remote"], true, "{t}");
        assert!(!t["title"].as_str().unwrap_or("").contains("local"), "{t}");
    }
    assert_eq!(tabs[3]["remote"], false);
    assert!(tabs[3]["title"].as_str().unwrap().ends_with("(local)"));
}

/// The server's save is identity-guarded like a local save. Another program
/// changes the remote file — writes it, replaces it by rename, or renames it away and
/// creates a new file at its name — and the user presses Ctrl+S AT ONCE (before the
/// watcher's event was handled): the other program's text is never replaced silently; the
/// file is not touched, the document keeps its changes, and the normal "changed on disk"
/// question is asked. Nothing is left in the folder.
#[test]
fn remote_save_never_replaces_another_programs_text() {
    for mode in ["write-then-save-at-once", "replace-by-rename-then-save-at-once", "rename-away-new-file-then-save-at-once"] {
        let e = env();
        record_remote_trust(&e, false);
        let f = e.ws.join("notes.txt");
        let (fp, tmp, away) = (f.display().to_string(), e.ws.join("t.swp").display().to_string(), e.ws.join("renamed.txt").display().to_string());
        let (ext, want) = match mode {
            "write-then-save-at-once" => (format!("write-file {fp} WRITTEN BY ANOTHER PROGRAM\\n\nkey ctrl+s\n"), "WRITTEN BY ANOTHER PROGRAM\n"),
            "replace-by-rename-then-save-at-once" => (format!("write-file {tmp} WRITTEN BY ANOTHER PROGRAM\\n\nfs-rename {tmp} {fp}\nkey ctrl+s\n"), "WRITTEN BY ANOTHER PROGRAM\n"),
            _ => (format!("fs-rename {fp} {away}\nwrite-file {fp} A NEW FILE AT THE OLD NAME\\n\nkey ctrl+s\n"), "A NEW FILE AT THE OLD NAME\n"),
        };
        let script = format!("{}key ctrl+end\ntype MINE\n{ext}settle\nwait 2500\nsettle", open_cmd(&f));
        let r = run(&e, &script);
        let disk = std::fs::read_to_string(&f).unwrap_or_default();
        assert_eq!(disk, want, "{mode}: the other program's text was replaced; {}\n{}", r.state["active"], tail(&r.err));
        assert_eq!(r.state["active"]["dirty"], true, "{mode}: the document keeps its unsaved changes");
        let asked = r.state["modal"]["message"].as_str().is_some_and(|m| m.contains("has changed on disk since you opened it"));
        assert!(asked, "{mode}: the save asks: modal {} queue {} toasts {}", r.state["modal"]["message"], r.state["modalQueue"], r.state["toasts"]);
        if mode.starts_with("rename-away") {
            assert_eq!(std::fs::read_to_string(e.ws.join("renamed.txt")).ok().as_deref(), Some("a needle\nb changed\n"), "{mode}: the renamed file is untouched");
        }
        let mut files: Vec<String> = std::fs::read_dir(&e.ws).unwrap().flatten().map(|x| x.file_name().to_string_lossy().into_owned()).filter(|n| n.contains("ferrum-")).collect();
        files.sort();
        assert!(files.is_empty(), "{mode}: nothing is left in the folder: {files:?}");
    }
}

/// "Overwrite" after the question replaces the file the user was told
/// about — and the document is clean with the server's stamp of what it wrote.
#[test]
fn remote_overwrite_after_the_question_saves() {
    let e = env();
    record_remote_trust(&e, false);
    let f = e.ws.join("notes.txt");
    let fp = f.display().to_string();
    // The question appears; Overwrite is the dangerous button (a deliberate focus move).
    let script = format!("{}key ctrl+end\ntype MINE\nwrite-file {fp} WRITTEN BY ANOTHER PROGRAM\\n\nkey ctrl+s\nsettle\nwait-for 20000 /modal/message != null\nadvance 1000\nkey left\nkey left\nkey enter\nsettle\nwait 2500\nsettle", open_cmd(&f));
    let r = run(&e, &script);
    assert_eq!(std::fs::read_to_string(&f).unwrap_or_default(), "a needle\nb changed\nMINE", "{}\n{}", r.state["active"], tail(&r.err));
    assert_eq!(r.state["active"]["dirty"], false, "modal {} toasts {}", r.state["modal"]["message"], r.state["toasts"]);
    assert_eq!(r.state["active"]["conflict"], false);
}

/// Hover tooltips in a WSL-like window: a tab shows the Linux path after the delay; the
/// Explorer shows icons and twisties and ellipsizes a long name (screenshot into
/// `FERRUM_TEST_SHOTS` when set).
#[test]
fn tooltips_and_explorer_polish_in_a_remote_window() {
    let e = env();
    record_remote_trust(&e, false);
    let long = "a-really-very-long-file-name-that-does-not-fit-in-the-narrow-explorer-sidebar-at-all-1234567890.config.json";
    std::fs::write(e.ws.join(long), "{}\n").unwrap();
    let f = e.ws.join("src/main.rs");
    let shot = std::env::var_os("FERRUM_TEST_SHOTS").map(|d| PathBuf::from(d).join("remote-explorer.png")).unwrap_or_else(|| e.root.join("r.png"));
    let script = format!("{}settle\nmove 330 47\nwait 700\ndump-state {}/tip.json\nmove 120 120\nwait 700\nshot {}", open_cmd(&f), e.root.display(), shot.display());
    let r = run_with(&e, &script, &[], Some(&shot));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let tip: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("tip.json")).unwrap()).unwrap();
    assert_eq!(tip["tooltip"]["shown"].as_str().map(|t| t.replace('\n', "")).as_deref(), Some(f.display().to_string().as_str()), "{}", tip["tooltip"]);
    let rows = r.state["sidebarViews"][0]["state"]["rows"].as_array().expect("rows");
    assert!(rows.iter().any(|x| x["twistie"].is_array()) && rows.iter().all(|x| x["icon"].is_array()), "{rows:?}");
}

// ------------------------------------------------- Ctrl+click without a server, remotely

/// Opens `web/app.ts` with Quick Open in the remote window.
const OPEN_APP: &str = "wait-for 10000 /remote/tree contains \"src/\"\ncmd workbench.action.quickOpen\ntype app.ts\nwait-for 10000 /quickInput/items contains \"app.ts\"\nkey enter\nwait-for 10000 /active/path contains \"app.ts\"\nsettle";

fn click_files(e: &Env) {
    std::fs::create_dir_all(e.ws.join("web/lib")).unwrap();
    std::fs::write(e.ws.join("web/app.ts"), "import { util } from './util';\nhelper();\n").unwrap();
    std::fs::write(e.ws.join("web/util.ts"), "export const util = 1;\n").unwrap();
    std::fs::write(e.ws.join("web/lib/help.ts"), "export function helper() {}\n").unwrap();
}

/// The window point of (1-based line, column + 0.5) in the active editor of `r`.
fn point(r: &Run, line: u32, col: u32) -> (f64, f64) {
    let d = &r.state["active"]["display"];
    let (tx, ty) = (d["text"][0].as_f64().unwrap(), d["text"][1].as_f64().unwrap());
    let (lh, adv) = (d["lineH"].as_f64().unwrap(), d["adv"].as_f64().unwrap());
    (tx + (col as f64 - 0.5) * adv, ty + (line as f64 - 0.5) * lh)
}

/// Restricted Mode (no language server): Ctrl+click on an import opens the file and on a
/// call finds its definition in another file of the folder, both resolved on the remote host
/// with a bounded number of batched `PathProbe` requests from a worker thread.
// the fallback without a server finds definitions and import paths with the grammar (none is
// installed as a component in this test)
#[cfg(feature = "bundled-grammars")]
#[test]
fn ctrl_click_resolves_imports_and_definitions_in_a_remote_window() {
    let e = env();
    record_remote_trust(&e, false);
    click_files(&e);
    let r = run(&e, OPEN_APP);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let (ix, iy) = point(&r, 1, 25);
    let (hx, hy) = point(&r, 2, 3);
    let script = format!(
        "{OPEN_APP}\nctrlclick {ix} {iy}\nwait-for 10000 /active/path contains \"util.ts\"\nkey ctrl+alt+-\nwait-for 10000 /active/path contains \"app.ts\"\nsettle\n\
         ctrlclick {hx} {hy}\nwait-for 10000 /active/path contains \"help.ts\"\nwait-for 5000 /active/cursors/0/col == 17"
    );
    let r = run(&e, &script);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), r.state["lsp"]);
    let n = r.state["lsp"]["clickRequests"].as_u64().unwrap_or(999);
    assert!((1..=64).contains(&n), "remote requests of the last click: {n}");
}

/// A server without `path-probe` (an older build): no remote resolution, and the click
/// says so instead of failing silently.
#[test]
fn ctrl_click_on_an_older_server_says_no_definition() {
    let e = env();
    record_remote_trust(&e, false);
    click_files(&e);
    let r = run(&e, OPEN_APP);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let (ix, iy) = point(&r, 1, 25);
    let script = format!("{OPEN_APP}\nctrlclick {ix} {iy}\nwait-for 10000 /status contains \"No definition found for 'util'\"");
    let r = run_full(&e, &script, &[], None, &[("FERRUM_SERVER_WITHOUT_CAPS", "path-probe")], true);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), r.state["status"]);
}

/// A remote window on the worktrees fixture's main checkout: the app's folders beside the
/// fixture, the repository-open sizing scan off, the server's git isolated by `git_env`.
fn worktrees_env(fx: &worktrees_fixture::Fixture) -> Env {
    let root = fx.root().join("app");
    let (cfg, home) = (root.join("cfg"), root.join("home"));
    for d in [&cfg, &home] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(cfg.join("settings.json"), r#"{ "git.agentWorktrees.sizeReminder": 0 }"#).unwrap();
    // The fixture's directory is owned by its own TempDir, so `Env` gets a throwaway one.
    Env { _dir: tempfile::tempdir().unwrap(), root, ws: fx.main.clone(), cfg, home }
}

fn git_env_strs(fx: &worktrees_fixture::Fixture) -> Vec<(String, String)> {
    fx.git_env().into_iter().map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())).collect()
}

fn painted_texts(e: &Env, name: &str) -> Vec<String> {
    let t = std::fs::read_to_string(e.root.join(name)).expect("painted written");
    let v: Vec<Value> = serde_json::from_str(&t).unwrap();
    v.iter().filter(|i| i["kind"] == "text").filter_map(|i| i["text"].as_str().map(str::to_string)).collect()
}

fn worktrees_run(e: &Env, fx: &worktrees_fixture::Fixture, script: &str, caps: &[(&str, &str)]) -> Run {
    let mut env = git_env_strs(fx);
    env.extend(caps.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    let pairs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    run_full(e, script, &[], None, &pairs, true)
}

fn trust_fixture(e: &Env) {
    record_remote_trust(e, false);
}

#[test]
fn worktrees_in_a_remote_window() {
    let fx = worktrees_fixture::repo();
    let merged = fx.merged("m");
    fx.with_target(&merged);
    let unmerged = fx.unmerged("u");
    let e = worktrees_env(&fx);
    trust_fixture(&e);
    let wait = "wait-state 30000 /scm/worktrees/busy false\n";
    let script = format!(
        "cmd git.worktrees.show\n{wait}settle\nassert-state /scm/worktrees/unsupported false\n\
         assert-state /scm/worktrees/scans 1\ndump-painted {}\n\
         cmd git.worktrees.cleanSafe\nassert-state /modal/message \"Clean up 1 worktree?\"\nkey Tab\nkey Enter\n\
         wait-for 30000 /notifications contains \"Removed 1 worktree, freed \"\n{wait}",
        e.root.join("painted.json").display()
    );
    let r = worktrees_run(&e, &fx, &script, &[]);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let rows = r.state["scm"]["worktrees"]["rows"].as_array().expect("rows");
    let by = |p: &Path| -> Value {
        let want = ferrum_platform::paths::canonicalize(p).unwrap();
        rows.iter().find(|x| ferrum_platform::paths::canonicalize(Path::new(x["path"].as_str().unwrap())).is_ok_and(|q| ferrum_platform::paths::eq(&q, &want))).cloned().unwrap_or_else(|| panic!("no row for {}: {rows:?}", p.display()))
    };
    // After the clean-up: main and the unmerged one remain.
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(by(&fx.main)["protected"], true);
    assert_eq!(by(&fx.main)["creator"], "main");
    assert_eq!(by(&unmerged)["badge"], "hasWork");
    assert!(!merged.exists(), "the merged folder is gone on the server side");
    assert!(unmerged.exists());
    assert!(fx.git(&fx.main, &["branch", "--list", "claude/m"]).trim().is_empty());
    let texts = painted_texts(&e, "painted.json");
    assert!(texts.iter().any(|t| t.starts_with("Worktrees")), "{texts:?}");
    assert_eq!(texts.iter().filter(|t| t.contains("Safe to delete")).count(), 1, "one safe badge, the merged row: {texts:?}");
    assert!(texts.iter().any(|t| t.contains("Main worktree")) && texts.iter().any(|t| t.contains("Has work")), "{texts:?}");
}

#[test]
fn an_older_server_asks_to_reconnect() {
    let fx = worktrees_fixture::repo();
    fx.merged("m");
    let e = worktrees_env(&fx);
    trust_fixture(&e);
    let script = format!(
        "cmd git.worktrees.show\nwait-state 30000 /scm/worktrees/unsupported true\nsettle\ndump-painted {}\n",
        e.root.join("painted.json").display()
    );
    let r = worktrees_run(&e, &fx, &script, &[("FERRUM_SERVER_WITHOUT_CAPS", "git-worktrees")]);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.state["scm"]["worktrees"]["unsupported"], true);
    assert_eq!(r.state["scm"]["worktrees"]["rows"].as_array().map_or(0, Vec::len), 0);
    let texts = painted_texts(&e, "painted.json");
    assert!(texts.iter().any(|t| t.contains("Reconnect to update")), "{texts:?}");
}

// ---- a repository the remote git finds but cannot read (protocol 18, `git-problem`) ----------

/// A fake `git` for the server of a remote window: discovery works, `status` does what the file
/// `<root>/mode` says (`unsafe`, `fail`, `sleep`; anything else: an empty clean repository).
/// It is first on the server's PATH both from the start and through the login profile of the
/// (temp) home, and the global config is a temp file: no real Git or config is touched.
/// Returns the environment for [`run_full`].
fn fake_remote_git(e: &Env, mode: &str) -> Vec<(String, String)> {
    use std::os::unix::fs::PermissionsExt;
    let bin = e.root.join("fake-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = format!(
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in\n    -c|-C) shift 2;;\n    --*) shift;;\n    *) break;;\n  esac\ndone\n\
         sub=\"$1\"; WS='{ws}'; ROOT='{root}'\n\
         case \"$sub\" in\n\
           rev-parse)\n\
             if [ \"$(cat \"$ROOT/mode\" 2>/dev/null)\" = revparse-unsafe ]; then\n\
               printf \"fatal: detected dubious ownership in repository at '/srv/my repo'\\nTo add an exception for this directory, call:\\n\\n\\tgit config --global --add safe.directory '/srv/my repo'\\n\" >&2; exit 128\n\
             fi\n\
             printf '%s\\n%s\\n' \"$WS\" \"$WS/.git\"; exit 0;;\n\
           status)\n\
             case \"$(cat \"$ROOT/mode\" 2>/dev/null)\" in\n\
               unsafe) printf \"fatal: detected dubious ownership in repository at '/srv/my repo'\\nTo add an exception for this directory, call:\\n\\n\\tgit config --global --add safe.directory '/srv/my repo'\\n\" >&2; exit 128;;\n\
               fail) echo \"fatal: bad object HEAD of 'https://alice:s3cret@example.com/r.git'\" >&2; exit 128;;\n\
               sleep) exec sleep 600;;\n\
             esac\n\
             printf '# branch.oid 0123456789012345678901234567890123456789\\000# branch.head main\\000'; exit 0;;\n\
           *) exit 0;;\n\
         esac\n",
        ws = e.ws.display(),
        root = e.root.display(),
    );
    std::fs::write(bin.join("git"), script).unwrap();
    std::fs::set_permissions(bin.join("git"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(e.root.join("mode"), mode).unwrap();
    let gc = e.root.join("gitconfig");
    std::fs::write(e.home.join(".profile"), format!("export PATH=\"{}:$PATH\"\nexport GIT_CONFIG_GLOBAL=\"{}\"\n", bin.display(), gc.display())).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    vec![("PATH".into(), path), ("GIT_CONFIG_GLOBAL".into(), gc.display().to_string())]
}

fn run_fake(e: &Env, script: &str, mode: &str, caps: &[(&str, &str)]) -> Run {
    let mut env = fake_remote_git(e, mode);
    env.extend(caps.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    run_full(e, script, &[], None, &env, true)
}

/// A refused repository in a remote window: the view says so (it used to load for ever, or
/// offer Initialize Repository), with Retry only: the fix is on the remote host, and the
/// editor changes no Git configuration there. After the fix, Retry reads the repository.
#[test]
fn a_remote_repository_git_refuses_shows_a_notice_with_retry_only() {
    let e = env();
    record_remote_trust(&e, true);
    let script = format!(
        "settle\ncmd workbench.view.scm\nwait-state 20000 {SCM}/notice/kind \"unsafe\"\n\
         assert-state {SCM}/notice/actions [\"retry\"]\nassert-state {SCM}/repo null\n\
         write-file {root}/mode ok\nwait 500\nassert-state {SCM}/notice/kind \"unsafe\"\n\
         click-at {SCM}/noticeHits/retry\nwait-state 20000 {SCM}/branch \"main\"\nassert-state {SCM}/notice null",
        root = e.root.display()
    );
    let r = run_fake(&e, &script, "unsafe", &[]);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), r.state["sidebarViews"][2]["state"]["notice"]);
}

/// The wording: names the remote host and the exact command (quoted: the folder has a space),
/// no Trust button and no Reopen in WSL.
#[test]
fn the_remote_refusal_notice_names_the_fix_on_the_remote_host() {
    let e = env();
    record_remote_trust(&e, true);
    let r = run_fake(&e, &format!("settle\ncmd workbench.view.scm\nwait-state 20000 {SCM}/notice/kind \"unsafe\""), "unsafe", &[]);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let nt = &r.state["sidebarViews"][2]["state"]["notice"];
    assert_eq!(
        nt["text"],
        "Git on the remote host refused to open this repository because the folder is owned by someone else. To allow it, run: git config --global --add safe.directory '/srv/my repo' (on that host), then retry."
    );
    assert!(r.state["sidebarViews"][2]["state"]["noticeHits"].get("trust").is_none());
    assert!(r.state["sidebarViews"][2]["state"]["noticeHits"].get("reopenWsl").is_none());
}

/// A failing status says why (URL credentials removed) with Retry.
#[test]
fn a_remote_repository_whose_status_fails_says_why() {
    let e = env();
    record_remote_trust(&e, true);
    let script = format!(
        "settle\ncmd workbench.view.scm\nwait-state 20000 {SCM}/notice/kind \"failed\"\n\
         assert-state {SCM}/notice/text \"Git could not read this repository: fatal: bad object HEAD of 'https://example.com/r.git'\"\n\
         assert-state {SCM}/notice/actions [\"retry\"]"
    );
    let r = run_fake(&e, &script, "fail", &[]);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), r.state["sidebarViews"][2]["state"]["notice"]);
}

/// A slow first read: "still reading" with Cancel; Cancel ends it (the server kills git) and
/// Retry is offered.
#[test]
fn a_slow_remote_read_can_be_cancelled() {
    let e = env();
    record_remote_trust(&e, true);
    let script = format!(
        "settle\ncmd workbench.view.scm\nwait-state 20000 {SCM}/notice/text \"Loading repository… (still reading; this folder is slow)\"\n\
         assert-state {SCM}/notice/actions [\"cancel\"]\nclick-at {SCM}/noticeHits/cancel\n\
         wait-state 20000 {SCM}/notice/text \"Reading the repository was cancelled.\"\nassert-state {SCM}/notice/actions [\"retry\"]"
    );
    let r = run_fake(&e, &script, "sleep", &[]);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), r.state["sidebarViews"][2]["state"]["notice"]);
}

/// An older server (no `git-problem`) sends nothing about it: the view behaves as it always
/// did (a repository whose status fails keeps "Loading repository…", no Cancel), and a
/// readable repository still loads.
#[test]
fn an_older_server_leaves_todays_behaviour() {
    let e = env();
    record_remote_trust(&e, true);
    let script = "settle\ncmd workbench.view.scm\nwait 3000\nassert-state /sidebarViews/2/state/notice/kind \"loading\"\n\
                  assert-state /sidebarViews/2/state/notice/actions []";
    let r = run_fake(&e, script, "fail", &[("FERRUM_SERVER_WITHOUT_CAPS", "git-problem")]);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), r.state["sidebarViews"][2]["state"]["notice"]);
    // A readable repository loads as before.
    let r = run_fake(&e, &format!("settle\ncmd workbench.view.scm\nwait-state 20000 {SCM}/branch \"main\"\nassert-state {SCM}/notice null"), "ok", &[("FERRUM_SERVER_WITHOUT_CAPS", "git-problem")]);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
}

/// A real case: git refuses at DISCOVERY (`rev-parse`), so the server sends the
/// problem and then "no repository". The view must show the refusal, never Initialize
/// Repository (it would invite `git init` on an existing repository); once the problem on the
/// remote host is fixed, Retry reads the repository.
#[test]
fn a_remote_refusal_at_discovery_never_offers_initialize() {
    let e = env();
    record_remote_trust(&e, true);
    let script = format!(
        "settle\ncmd workbench.view.scm\nwait-state 20000 {SCM}/notice/kind \"unsafe\"\nwait 1000\n\
         assert-state {SCM}/notice/kind \"unsafe\"\nassert-state {SCM}/repo null\nassert-state {SCM}/notice/actions [\"retry\"]\n\
         write-file {root}/mode ok\nclick-at {SCM}/noticeHits/retry\nwait-state 20000 {SCM}/branch \"main\"\nassert-state {SCM}/notice null",
        root = e.root.display()
    );
    let r = run_fake(&e, &script, "revparse-unsafe", &[]);
    assert_eq!(r.code, 0, "{}\n{}", tail(&r.err), r.state["sidebarViews"][2]["state"]["notice"]);
}
