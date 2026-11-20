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
