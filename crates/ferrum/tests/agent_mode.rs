//! Agent Mode: `--agent` opens a chat-only
//! window whose workspace services are dormant (no tree, finder or git thread, no watch
//! of the folder, no `git` process), no language server and no per-document tree-sitter
//! start, not even for the files an agent turn writes; "Open in Editor" wakes them in a
//! fixed order without touching the agent (a streaming turn survives the switch) and the
//! switch back stops them again. Linux: the thread / child / watch lists are read from
//! /proc by the app (`/process`).
#![cfg(target_os = "linux")]

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};
use std::path::Path;

const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"go\"}\n";
const FAKE_LSP: &str = env!("CARGO_BIN_EXE_ferrum-fake-lsp");

/// Thread name prefixes that must not exist in Agent Mode.
const IDE_THREADS: &[&str] = &["ferrum-finder", "ferrum-git", "ferrum-tree-loader", "ferrum-syntax", "lsp-", "ferrum-term", "ferrum-folding", "ferrum-gutter"];

fn ide_threads(st: &Value) -> Vec<String> {
    st["process"]["threadNames"]
        .as_array()
        .unwrap_or_else(|| panic!("no /process/threadNames: {}", st["process"]))
        .iter()
        .filter_map(Value::as_str)
        .filter(|n| IDE_THREADS.iter().any(|p| n.starts_with(p)))
        .map(String::from)
        .collect()
}

fn children(st: &Value) -> Vec<String> {
    st["process"]["children"].as_array().unwrap_or_else(|| panic!("no /process/children: {}", st["process"])).iter().filter_map(Value::as_str).map(String::from).collect()
}

/// A git repository (so a live git service would run `git`), a fake `git` on the PATH that
/// logs each start and runs the real one, and the fake language server for Rust.
fn setup(turns: Value) -> Env {
    let e = env_with(true, "claude", turns, json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE_LSP, "args": [] } } }));
    std::fs::create_dir_all(e.ws.join("src")).unwrap();
    for i in 0..5 {
        std::fs::write(e.ws.join(format!("src/m{i}.rs")), format!("pub fn f{i}() {{}}\n")).unwrap();
    }
    let real_git = ["/usr/bin/git", "/bin/git"].into_iter().find(|p| Path::new(p).exists()).expect("git installed");
    let st = std::process::Command::new(real_git).arg("init").arg("-q").arg(&e.ws).status().unwrap();
    assert!(st.success());
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = e.root.join("git.log");
    let fake = bin.join("git");
    std::fs::write(&fake, format!("#!/bin/sh\necho \"$@\" >> '{}'\nexec {real_git} \"$@\"\n", log.display())).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    // the fake server's log: every message it received
    std::fs::write(e.root.join("lsp.json"), json!({ "log": e.root.join("lsp.log").to_string_lossy() }).to_string()).unwrap();
    e
}

fn run_with(e: &Env, script: &str, args: &[&str]) -> (i32, String) {
    let cfg = e.root.join("lsp.json");
    run_local_env(e, script, args, &[("FERRUM_FAKE_LSP", cfg.to_str().unwrap())])
}

fn git_runs(e: &Env) -> usize {
    std::fs::read_to_string(e.root.join("git.log")).unwrap_or_default().lines().count()
}

fn lsp_messages(e: &Env) -> usize {
    std::fs::read_to_string(e.root.join("lsp.log")).unwrap_or_default().lines().count()
}

/// A turn that writes the five Rust files on disk, announced (as Claude Code does).
fn edit_turn() -> Value {
    let mut steps: Vec<Value> = (0..5).map(|i| json!({"write_disk": {"path": format!("$ROOT/src/m{i}.rs"), "content": format!("pub fn f{i}() {{\n    let x = {i};\n}}\n"), "delay_ms": 400}})).collect();
    steps.push(json!({"sleep_ms": 600}));
    steps.push(json!({"text": "I edited five files."}));
    json!([steps])
}

fn assert_dormant(st: &Value, what: &str) {
    let s = &st["agentMode"]["services"];
    assert_eq!(st["mode"], "agent", "{what}");
    assert_eq!(s["tree"], "dormant", "{what}: {s}");
    assert_eq!(s["finder"], "dormant", "{what}: {s}");
    assert_eq!(s["git"], "dormant", "{what}: {s}");
    assert_eq!(s["lsp"], "gated", "{what}: {s}");
    assert_eq!(s["lspServers"], 0, "{what}: {s}");
    assert_eq!(s["syntax"], false, "{what}: {s}");
    assert_eq!(s["syntaxThreads"], 0, "{what}: {s}");
    assert_eq!(s["workspaceSettings"], false, "{what}: {s}");
    assert_eq!(ide_threads(st), Vec::<String>::new(), "{what}: no IDE thread");
    let kids = children(st);
    assert!(!kids.iter().any(|c| c == "git" || c.starts_with("ferrum-fake-lsp")), "{what}: no git or language server process: {kids:?}");
}

#[test]
fn agent_flag_opens_a_chat_only_window_with_dormant_services() {
    let e = setup(json!([]));
    std::fs::write(e.ws.join("src/main.rs"), "fn main() {}\n").unwrap();
    let s = format!("settle\nwait 500\nsettle\n{}", dump(&e, "a.json"));
    let (code, out) = run_with(&e, &s, &["--agent", &p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_dormant(&a, "--agent on a folder");
    assert_eq!(a["agentMode"]["services"]["journalScan"], false, "the leftover scan waits for the editor");
    assert_eq!(a["workspace"], p(&e.ws));
    assert_eq!(git_runs(&e), 0, "no git process was started");
    assert_eq!(lsp_messages(&e), 0, "no language server was started");
    // the chat is the window: no activity bar, editor, panel or status bar on screen; the
    // side bar's place is the navigation
    let l = &a["layout"];
    for k in ["activity", "editor", "panel", "status"] {
        assert!(l[k].as_array().unwrap().iter().all(|v| v.as_f64() == Some(0.0)) || l[k][2] == 0.0, "{k} is empty: {}", l[k]);
    }
    assert_eq!(l["sidebar"], l["nav"], "the side bar's rect is the nav");
    let aux = l["aux"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
    assert_eq!(aux[0], 296.0, "the centre starts after the nav (8 + 280 + 8): {aux:?}");
    assert!(aux[2] > 900.0, "the centre spans the rest of the window: {aux:?}");
    assert_eq!(a["auxVisible"], true);
    assert_eq!(a["chat"]["placement"]["header"], "agent", "the Agent header since A4: {}", a["chat"]["placement"]);
    assert!(a["chat"]["placement"]["columnW"].as_f64().unwrap() <= 760.0, "{}", a["chat"]["placement"]);
    assert_eq!(a["focus"], "aux");
    // the process holds the user files' watch only (settings.json and keybindings.json
    // share the config folder)
    assert_eq!(a["process"]["watches"], 1, "{}", a["process"]);
}

#[test]
fn ide_mode_on_the_same_folder_starts_the_services_it_always_did() {
    // the reference for the test above: the difference is the mode
    let e = setup(json!([]));
    std::fs::write(e.ws.join("src/main.rs"), "fn main() {}\n").unwrap();
    let s = format!("settle\nwait-for 10000 /agentMode/services/git == \"live\"\nwait 500\nsettle\n{}", dump(&e, "a.json"));
    let (code, out) = run_with(&e, &s, &[&p(&e.ws), &p(&e.ws.join("src/main.rs"))]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["mode"], "ide");
    let s = &a["agentMode"]["services"];
    assert_eq!(s["tree"], "live");
    assert_eq!(s["finder"], "live");
    assert_eq!(s["lsp"], "live");
    assert_eq!(s["journalScan"], true);
    assert!(git_runs(&e) > 0, "the IDE runs git in a repository");
}

#[test]
fn a_turn_that_edits_rust_files_starts_no_syntax_thread_and_no_server_in_agent_mode() {
    let modes = std::env::var("AM_MODES").unwrap_or_else(|_| "--agent,--ide".into());
    for mode in modes.split(',') {
        let e = setup(edit_turn());
        let s = format!(
            "settle\n{OPEN}{SUBMIT}{}wait-for 20000 /agent/conns/0/turns/0/scanned == true\nwait-for 20000 /agent/attribution/records >= 5\ncmd agent.reviewLastTurn\nwait 300\nsettle\n{}",
            turn_done(0),
            dump(&e, "a.json")
        );
        let (code, out) = run_with(&e, &s, &[mode, &p(&e.ws)]);
        assert_eq!(code, 0, "{mode}: {out}");
        let a = state(&e, "a.json");
        let files = a["agent"]["review"]["files"].as_array().unwrap_or_else(|| panic!("{mode}: no review: {}", a["agent"]["review"]));
        assert_eq!(files.len(), 5, "{mode}: Review lists the five files: {}", a["agent"]["review"]);
        assert!(files.iter().all(|f| f["hunks"].as_array().is_some_and(|h| !h.is_empty()) || f["hunks"].as_u64().is_some_and(|n| n > 0)), "{mode}: each file has its hunks: {files:?}");
        if mode == "--agent" {
            assert_dormant(&a, "after an agent turn that edited five Rust files");
            assert_eq!(lsp_messages(&e), 0, "no language server was started for the edited files");
            assert_eq!(git_runs(&e), 0, "no git process during the turn");
        } else {
            let s = &a["agentMode"]["services"];
            assert!(s["syntaxThreads"].as_u64().unwrap() > 0 || lsp_messages(&e) > 0, "the IDE parses / serves the files the agent edited: {s}");
            assert!(git_runs(&e) > 0);
        }
    }
}

#[test]
fn open_in_editor_during_a_streaming_turn_keeps_the_session_and_back_releases_the_services() {
    let e = setup(json!([[
        {"text": "working "},
        {"chunks": {"count": 300, "text": "token "}},
        {"sleep_ms": 1500},
        {"text": "finished"}
    ]]));
    // a previous IDE session of the folder with one tab (state.json, written at exit)
    let (code, out) = run_with(&e, "settle\n", &[&p(&e.ws), &p(&e.ws.join("src/m1.rs"))]);
    assert_eq!(code, 0, "{out}");
    let s = format!(
        "settle\n{}{OPEN}{SUBMIT}wait-for 20000 /agent/conns/0/turns/0/running == true\n{}\
         cmd ferrum.mode.openInEditor\n{}{}\
         wait-for 10000 /agentMode/services/git == \"live\"\nsettle\n{}\
         cmd workbench.action.focusActiveEditorGroup\ntype x\n\
         cmd ferrum.mode.agent\nwait 300\nsettle\n{}",
        dump(&e, "start.json"),
        dump(&e, "streaming.json"),
        dump(&e, "switched.json"),
        turn_done(0),
        dump(&e, "ide.json"),
        dump(&e, "back.json")
    );
    let (code, out) = run_with(&e, &s, &["--agent", &p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let (start, during, sw, ide, back) = (state(&e, "start.json"), state(&e, "streaming.json"), state(&e, "switched.json"), state(&e, "ide.json"), state(&e, "back.json"));
    assert_dormant(&start, "before the turn");
    // the switch: the IDE at once, the agent untouched
    assert_eq!(sw["mode"], "ide");
    assert_eq!(sw["agent"]["conns"][0]["turns"][0]["running"], true, "the turn still streams after the switch");
    for st in [&sw, &ide] {
        assert_eq!(st["agent"]["conns"][0]["id"], during["agent"]["conns"][0]["id"], "same connection");
        assert_eq!(st["agent"]["conns"][0]["session"], during["agent"]["conns"][0]["session"], "same session");
    }
    let t = ide["agent"]["conns"][0]["transcript"].to_string();
    assert!(t.contains("working") && t.contains("finished"), "the turn finished in the IDE with its whole transcript: {t}");
    assert_eq!(ide["agent"]["conns"][0]["turns"][0]["stop"], "EndTurn", "{}", ide["agent"]["conns"][0]["turns"][0]);
    let s = &ide["agentMode"]["services"];
    assert_eq!(s["tree"], "live");
    assert_eq!(s["finder"], "live");
    assert_eq!(s["git"], "live");
    assert_eq!(s["lsp"], "live");
    assert_eq!(s["syntax"], true);
    assert_eq!(s["journalScan"], true, "the deferred scan ran with the editor");
    assert_eq!(s["workspaceSettings"], true);
    assert!(ide["tabs"].to_string().contains("m1.rs"), "the folder's tabs were restored: {}", ide["tabs"]);
    assert_eq!(ide["auxVisible"], true, "the chat stays on screen as the Secondary Side Bar");
    let cost = ide["agentMode"]["lastSwitch"]["cpuNs"].as_u64().unwrap();
    eprintln!("Open in Editor: {:.2} ms UI-thread CPU, {} us wall", cost as f64 / 1e6, ide["agentMode"]["lastSwitch"]["wallUs"]);
    // back to Agent Mode: everything stops again; the dirty document stays
    assert_dormant(&back, "after the switch back");
    assert_eq!(back["agentMode"]["services"]["journalScan"], true);
    let doc = back["docs"].as_array().unwrap().iter().find(|d| d["path"].as_str().is_some_and(|p| p.ends_with("m1.rs"))).cloned().unwrap_or(Value::Null);
    assert_eq!(doc["dirty"], true, "the unsaved document stays open: {}", back["docs"]);
    assert_eq!(back["agentMode"]["titleBar"]["openInEditor"]["unsaved"], 1);
    // threads and watches back to the Agent Mode base: the user files' folder and the
    // folder of the document that stays open
    assert!(back["process"]["watches"].as_u64().unwrap() <= start["process"]["watches"].as_u64().unwrap() + 1, "watches: start {} back {}", start["process"], back["process"]);
    assert!(back["process"]["inotify"].as_u64() <= ide["process"]["inotify"].as_u64(), "{} {}", ide["process"], back["process"]);
}

#[test]
fn agent_and_ide_together_are_a_usage_error() {
    let out = common::output(std::process::Command::new(env!("CARGO_BIN_EXE_ferrum")).args(["--agent", "--ide", "--no-render", "--script", "/dev/null"]));
    assert_eq!(out.status.code(), Some(2), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--agent"), "{}", String::from_utf8_lossy(&out.stderr));
}
