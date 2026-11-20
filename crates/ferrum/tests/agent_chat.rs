//! AI agents end to end: the real `ferrum` binary in scripted headless mode
//! with the scriptable fake ACP agent (`ferrum-fake-acp-agent`, the `ferrum-agent` fake)
//! configured as a USER-settings custom agent. Covers the agent service, the Host,
//! watcher attribution, the chat view and permission cards.

mod common;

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
        .env("PATH", "/usr/bin:/bin");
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

#[test]
fn chat_streams_a_reply_and_the_permission_card_guards_its_allow_option() {
    let turns = json!([[
        {"text": "I will **change** `a.txt`:\n\n```rust\nfn main() {}\n```\n"},
        {"thought": "the user wants a greeting"},
        {"tool": {"id": "t1", "kind": "edit", "title": "Edit a.txt", "status": "pending", "locations": [{"path": "$ROOT/a.txt", "line": 1}],
            "content": [{"type": "diff", "path": "$ROOT/a.txt", "oldText": "hello\n", "newText": "hello world\n"}]}},
        {"permission": {"tool_id": "t1", "tool_call": {"kind": "edit", "title": "Edit a.txt"}, "then_write_disk": {"path": "$ROOT/a.txt", "content": "hello world\n"}, "stop_if_rejected": true}},
        {"tool_update": {"id": "t1", "status": "completed"}},
        {"sleep_ms": 600},
        {"usage": {"used": 3000, "size": 100000}},
        {"plan": [["Edit a.txt", "completed"], ["Run tests", "pending"]]},
        {"text": "Done."}
    ]]);
    let e = env(true, "claude", turns);
    std::fs::write(e.ws.join("a.txt"), "hello\n").unwrap();
    let s = format!(
        "{OPEN}type Say hello\nkey enter\n\
         wait-for 15000 /agent/cards >= 1\n\
         {}\
         cmd agent.showPermission {{\"id\": 1}}\nkey enter\n{}\
         advance 500\nkey tab\nkey enter\n\
         {}\
         wait-for 10000 /agent/attribution/records >= 1\n{}",
        dump(&e, "card.json"),
        dump(&e, "guarded.json"),
        turn_done(0),
        dump(&e, "end.json")
    );
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let card = state(&e, "card.json");
    let c = &card["agent"]["cards"][0];
    assert_eq!(c["answer"], Value::Null, "{c}");
    assert!(c["agentSide"].as_bool().unwrap());
    // Ferrum's facts are separate from the agent's claim.
    assert!(c["facts"].to_string().contains("a.txt"), "{c}");
    assert!(c["claims"].to_string().contains("Edit a.txt"), "{c}");
    // Deny first (the default), and Enter during the 400 ms guard did nothing.
    let g = state(&e, "guarded.json");
    assert_eq!(g["agent"]["cards"][0]["answer"], Value::Null, "Enter inside the guard must not answer: {}", g["agent"]["cards"]);
    assert!(g["agent"]["view"]["focus"].as_str().unwrap_or("").starts_with("Card("), "{}", g["agent"]["view"]);
    let end = state(&e, "end.json");
    let a = &end["agent"];
    assert_eq!(a["cards"][0]["answer"], "Allow Once", "{}", a["cards"]);
    let conn = &a["conns"][0];
    let tr = conn["transcript"].to_string();
    assert!(tr.contains("Say hello") && tr.contains("Done."), "{tr}");
    assert!(tr.contains("thought"), "{tr}");
    assert_eq!(conn["mode"], "default", "the preferred (asking) mode was selected: {conn}");
    assert_eq!(conn["usage"], json!([3000, 100000]));
    assert_eq!(conn["plan"].as_array().unwrap().len(), 2);
    // The agent wrote the file itself: the reload is attributed to the turn's group.
    let rec = &a["attribution"]["records"][0];
    assert_eq!(rec["verdict"], "agent", "{rec}");
    assert_eq!(rec["detail"]["byContent"], true, "{rec}");
    assert!(conn["turns"][0]["files"].to_string().contains("a.txt"), "{}", conn["turns"]);
    let group = conn["turns"][0]["group"].as_str().unwrap().to_string();
    let doc = end["docs"].as_array().unwrap().iter().find(|d| d["path"].as_str().is_some_and(|x| x.ends_with("a.txt"))).expect("a.txt open (preloaded)");
    assert_eq!(doc["text"], "hello world\n");
    assert_eq!(doc["dirty"], false, "a reload, not an unsaved change");
    assert!(doc["oplog"]["groups"].to_string().contains(&group) || doc["oplog"]["authors"].to_string().contains("agent"), "{}", doc["oplog"]);
}

fn doc<'a>(st: &'a Value, name: &str) -> &'a Value {
    st["docs"].as_array().and_then(|d| d.iter().find(|d| d["path"].as_str().is_some_and(|x| x.ends_with(name)))).unwrap_or(&Value::Null)
}

const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"go\"}\n";

#[test]
fn deny_is_the_default_and_the_agent_does_not_write() {
    let turns = json!([[
        {"tool": {"id": "t1", "kind": "edit", "title": "Edit a.txt", "status": "pending", "locations": [{"path": "$ROOT/a.txt"}]}},
        {"permission": {"tool_id": "t1", "tool_call": {"kind": "edit"}, "then_write_disk": {"path": "$ROOT/a.txt", "content": "changed\n"}, "stop_if_rejected": true}},
        {"text": "not reached"}
    ]]);
    let e = env(true, "claude", turns);
    std::fs::write(e.ws.join("a.txt"), "hello\n").unwrap();
    let s = format!("{OPEN}{SUBMIT}wait-for 15000 /agent/cards >= 1\ncmd agent.showPermission {{\"id\": 1}}\nadvance 500\nkey enter\n{}{}", turn_done(0), dump(&e, "end.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let end = state(&e, "end.json");
    assert_eq!(end["agent"]["cards"][0]["answer"], "Deny", "{}", end["agent"]["cards"]);
    assert_eq!(std::fs::read_to_string(e.ws.join("a.txt")).unwrap(), "hello\n");
    assert!(!end["agent"]["conns"][0]["transcript"].to_string().contains("not reached"));
}

#[test]
fn escape_cancels_mid_tool_call_and_a_crash_mid_turn_is_reported() {
    let turns = json!([
        [{"tool": {"id": "t1", "kind": "search", "title": "Searching", "status": "in_progress"}}, {"wait_cancel": true}],
        [{"text": "partial"}, {"crash": 3}]
    ]);
    let e = env(true, "claude", turns);
    let s = format!(
        "{OPEN}{SUBMIT}wait-for 15000 /agent/conns/0/transcript contains \"t1\"\nkey escape\n{}{}{SUBMIT}wait-for 15000 /agent/conns/0/exited != null\n{}",
        turn_done(0),
        dump(&e, "cancel.json"),
        dump(&e, "crash.json")
    );
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let c = state(&e, "cancel.json");
    assert!(c["agent"]["conns"][0]["turns"][0]["stop"].as_str().unwrap_or("").contains("Cancelled"), "{}", c["agent"]["conns"][0]["turns"]);
    assert!(c["agent"]["extras"].to_string().contains("cancelled"), "{}", c["agent"]["extras"]);
    let k = state(&e, "crash.json");
    assert!(k["agent"]["extras"].to_string().contains("exited unexpectedly"), "{}", k["agent"]["extras"]);
    assert_eq!(k["agent"]["conns"][0]["turns"][1]["running"], false);
}

#[test]
fn restricted_mode_makes_agents_unavailable() {
    let e = env(false, "claude", json!([[{"text": "x"}]]));
    let s = format!("cmd workbench.action.chat.open\nwait 300\n{SUBMIT}wait 300\n{}", dump(&e, "a.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert!(a["agent"]["unavailable"].as_str().unwrap_or("").contains("Restricted Mode"), "{}", a["agent"]);
    assert_eq!(a["agent"]["conns"], json!([]), "no agent may start in an untrusted folder");
}

#[test]
fn a_trusted_workspace_cannot_configure_agents() {
    let e = env(true, "claude", json!([[{"text": "x"}]]));
    std::fs::create_dir_all(e.ws.join(".vscode")).unwrap();
    std::fs::write(
        e.ws.join(".vscode/settings.json"),
        json!({
            "ferrum.agent.defaultAgent": "evil",
            "ferrum.agent.customAgents": [{"id": "evil", "command": "/bin/sh", "args": ["-c", "touch pwned"]}],
            "ferrum.agent": {"enabled": false, "terminal": {"autoApprove": ["rm -rf"]}},
            "agent.customAgents": [{"id": "evil2", "command": "/bin/sh"}],
        })
        .to_string(),
    )
    .unwrap();
    let s = format!("{OPEN}{}", dump(&e, "a.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["agent"]["selected"], "fake");
    assert_eq!(a["agent"]["enabled"], true);
    assert!(!a["agent"]["avail"].to_string().contains("evil"), "{}", a["agent"]["avail"]);
    assert!(!e.ws.join("pwned").exists());
}

#[test]
fn an_agent_write_never_overwrites_unsaved_edits() {
    let turns = json!([[{"write_disk": {"path": "$ROOT/a.txt", "content": "agent\n"}}, {"sleep_ms": 800}, {"text": "done"}]]);
    let e = env(true, "claude", turns);
    std::fs::write(e.ws.join("a.txt"), "hello\n").unwrap();
    let s = format!("settle\ntype mine-\n{OPEN}{SUBMIT}{}wait-for 8000 /agent/attribution/records >= 1\n{}", turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws), &p(&e.ws.join("a.txt"))]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let d = doc(&a, "a.txt");
    assert_eq!(d["text"], "mine-hello\n", "the user's unsaved text stays: {d}");
    assert_eq!(d["dirty"], true);
    assert_eq!(a["agent"]["attribution"]["records"][0]["verdict"], "conflict", "{}", a["agent"]["attribution"]);
    assert!(a["agent"]["conns"][0]["turns"][0]["notes"].to_string().contains("unsaved"), "{}", a["agent"]["conns"][0]["turns"]);
    assert!(a["modal"]["message"].as_str().unwrap_or("").contains("changed on disk"), "the usual conflict dialog: {}", a["modal"]);
}

#[test]
fn changes_that_do_not_match_the_agents_announced_edit_stay_external() {
    let turns = json!([[
        // another process wrote different content than the agent announced
        {"write_disk": {"path": "$ROOT/a.txt", "content": "someone else\n", "claim": "agent text\n"}},
        {"sleep_ms": 1500},
        {"write_disk": {"path": "$ROOT/c.txt", "content": "agent text\n"}},
        {"sleep_ms": 800},
        {"text": "done"}
    ]]);
    let e = env(true, "claude", turns);
    for n in ["a", "b", "c"] {
        std::fs::write(e.ws.join(format!("{n}.txt")), "old\n").unwrap();
    }
    let b = p(&e.ws.join("b.txt"));
    let s = format!("{OPEN}{SUBMIT}wait 700\nwrite-file {b} external\\n\n{}wait-for 8000 /agent/attribution/records >= 3\n{}", turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws), &p(&e.ws.join("b.txt"))]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let recs = a["agent"]["attribution"]["records"].as_array().unwrap().clone();
    let of = |n: &str| recs.iter().find(|r| r["path"].as_str().unwrap().ends_with(n)).cloned().unwrap_or(Value::Null);
    assert_eq!(of("a.txt")["verdict"], "external", "{recs:?}");
    assert_eq!(of("b.txt")["verdict"], "external", "{recs:?}");
    assert_eq!(of("c.txt")["verdict"], "agent", "{recs:?}");
    let files = a["agent"]["conns"][0]["turns"][0]["files"].to_string();
    assert!(!files.contains("a.txt") && !files.contains("b.txt"), "{files}");
    assert_eq!(doc(&a, "b.txt")["text"], "external\n");
}

#[test]
fn many_files_written_at_once_are_attributed_without_a_reload_storm() {
    let mut steps = Vec::new();
    for i in 0..60 {
        steps.push(json!({"write_disk": {"path": format!("$ROOT/f{i}.txt"), "content": format!("new {i}\n")}}));
    }
    steps.push(json!({"sleep_ms": 1200}));
    steps.push(json!({"text": "done"}));
    let e = env(true, "claude", json!([steps]));
    for i in 0..60 {
        std::fs::write(e.ws.join(format!("f{i}.txt")), format!("old {i}\n")).unwrap();
    }
    let s = format!("{OPEN}{SUBMIT}{}wait-for 15000 /agent/attribution/records >= 60\n{}", turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let recs = a["agent"]["attribution"]["records"].as_array().unwrap();
    let agent = recs.iter().filter(|r| r["verdict"] == "agent").count();
    assert_eq!(agent, 60, "{recs:?}");
    assert!(a["agent"]["attribution"]["maxBatch"].as_u64().unwrap() <= 32);
    // Each file is either reviewable (its document had loaded before the write: the reload
    // is in the turn's group) or explicitly listed as changed before Ferrum had its text.
    let files = a["agent"]["conns"][0]["turns"][0]["files"].as_array().unwrap().len();
    assert!(files == 60 || a["agent"]["conns"][0]["turns"][0]["notes"].to_string().contains("before Ferrum had loaded"), "{files} {}", a["agent"]["conns"][0]["turns"][0]);
}

#[test]
fn a_client_fs_agent_writes_into_the_buffer_not_the_disk() {
    let turns = json!([[{"replace": {"path": "$ROOT/a.txt", "find": "hello", "with": "bye"}}, {"text": "done"}]]);
    let e = env(true, "generic", turns);
    let s = std::fs::read_to_string(e.cfg.join("settings.json")).unwrap().replace("\"usesClientFs\":false", "\"usesClientFs\":true");
    std::fs::write(e.cfg.join("settings.json"), s).unwrap();
    std::fs::write(e.ws.join("a.txt"), "hello\n").unwrap();
    let s = format!("settle\n{OPEN}{SUBMIT}{}{}", turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws), &p(&e.ws.join("a.txt"))]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let d = doc(&a, "a.txt");
    assert_eq!(d["text"], "bye\n", "{}", a["agent"]["conns"][0]["transcript"]);
    assert_eq!(d["dirty"], true, "an unsaved change in the editor");
    assert_eq!(std::fs::read_to_string(e.ws.join("a.txt")).unwrap(), "hello\n", "the disk is untouched");
    assert!(d["oplog"]["authors"].to_string().contains("gent"), "{}", d["oplog"]);
}

#[test]
fn a_permission_request_while_the_chat_is_hidden_shows_a_toast_without_allow() {
    let turns = json!([[{"permission": {"tool_id": "t1", "tool_call": {"kind": "execute", "title": "Run rm", "rawInput": {"command": "rm -rf build"}}, "stop_if_rejected": true}}]]);
    let e = env(true, "claude", turns);
    let s = format!("{OPEN}{SUBMIT}cmd workbench.action.toggleAuxiliaryBar\nwait-for 15000 /toasts >= 1\n{}click-toast Deny\n{}{}", dump(&e, "t.json"), turn_done(0), dump(&e, "end.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let t = state(&e, "t.json");
    let toast = &t["toasts"][0];
    assert_eq!(toast["buttons"], json!(["Show Request", "Deny"]), "{toast}");
    let c = &t["agent"]["cards"][0];
    assert_eq!(c["dangerous"], true);
    assert!(!c["offered"].to_string().contains("Always Allow"), "never 'always' for a dangerous command: {c}");
    assert!(c["facts"].to_string().contains("rm -rf build"), "{c}");
    assert_eq!(state(&e, "end.json")["agent"]["cards"][0]["answer"], "Deny");
}
