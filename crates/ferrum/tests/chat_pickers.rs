//! The IDE chat's pickers where they are clicked: the History tab lists the folder's past
//! chats IN the panel (search, By project / By day, rows with title and relative time,
//! virtualised), and the model / mode / option controls of the composer open a dropdown
//! anchored to the control. The command palette routes still open the Quick Pick.
//! Fixture index and session store under a temporary HOME; the fake agents only.

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");
const A: &str = "11111111-1111-4111-8111-111111111111"; // today, the chat on screen
const B: &str = "22222222-2222-4222-8222-222222222222"; // yesterday
const OTHER: &str = "33333333-3333-4333-8333-333333333333"; // another folder: never listed
const SETTLE: &str = "settle\nwait 200\nsettle\n";
const OPEN_CLAUDE: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n";
const SHOWN: &str = "wait-for 15000 /agent/history/restored/id == \"11111111-1111-4111-8111-111111111111\"\n";

fn now_ms() -> i64 {
    static NOW: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *NOW.get_or_init(|| {
        let real = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_millis() as i64;
        real.div_euclid(86_400_000) * 86_400_000 + 12 * 3_600_000
    })
}

fn home(e: &Env) -> PathBuf {
    e.root.join("home")
}

fn encode(folder: &Path) -> String {
    folder.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

fn session(e: &Env, id: &str, prompt: &str, age: Duration) {
    let dir = home(e).join(".claude/projects").join(encode(&e.ws));
    std::fs::create_dir_all(&dir).unwrap();
    let f = e.ws.to_string_lossy();
    let mut s = json!({"type": "user", "cwd": f, "sessionId": id, "timestamp": "2026-11-01T10:00:00.000Z", "message": {"role": "user", "content": prompt}}).to_string() + "\n";
    s += &(json!({"type": "assistant", "cwd": f, "sessionId": id, "message": {"role": "assistant", "content": [{"type": "text", "text": format!("Answer to {prompt}")}]}}).to_string() + "\n");
    let p = dir.join(format!("{id}.jsonl"));
    std::fs::write(&p, s).unwrap();
    let fixed = SystemTime::UNIX_EPOCH + Duration::from_millis(now_ms() as u64);
    std::fs::File::options().write(true).open(&p).unwrap().set_modified(fixed - age).unwrap();
}

fn entry(folder: &str, id: &str, title: &str, age_s: i64) -> Value {
    let t = now_ms() - age_s * 1000;
    json!({"folder": folder, "agent": "claude-code", "id": id, "title": title, "created": t, "updated": t, "messages": 2, "pinned": false})
}

fn write_index(e: &Env, entries: Vec<Value>) {
    std::fs::create_dir_all(e.root.join("state")).unwrap();
    let open = if entries.is_empty() { json!({}) } else { json!({ p(&e.ws): ["claude-code", A] }) };
    std::fs::write(e.root.join("state/chat-history.json"), json!({"version": 1, "entries": entries, "hidden": [], "cleared": {}, "open": open}).to_string()).unwrap();
}

fn env_claude() -> Env {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let _ = std::os::unix::fs::symlink(FAKE_CLAUDE, bin.join("claude"));
    std::fs::write(bin.join("claude.json"), json!({"turns": [[{"text": "Resumed reply"}]]}).to_string()).unwrap();
    let ws = p(&e.ws);
    let other = p(&e.root.join("other"));
    write_index(&e, vec![entry(&ws, A, "Fix the parser", 60), entry(&ws, B, "Write the docs", 86_400), entry(&other, OTHER, "Another project", 30)]);
    session(&e, A, "fix the parser", Duration::from_secs(60));
    session(&e, B, "write the docs", Duration::from_secs(86_400));
    e
}

/// The real binary (the IDE) with the temporary HOME and a fixed "now".
fn run_ide(e: &Env, script: &str) -> (i32, String) {
    let script_path = e.root.join("script.txt");
    std::fs::write(&script_path, script).unwrap();
    std::fs::create_dir_all(home(e)).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render")
        .arg("--script")
        .arg(&script_path)
        .arg(p(&e.ws))
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn")
        .env("FERRUM_TEST_NOW_MS", now_ms().to_string())
        .env("TZ", "UTC")
        .env("HOME", home(e))
        .env_remove("CLAUDE_CONFIG_DIR")
        .env("CODEX_HOME", home(e).join(".codex"))
        .env("XDG_DATA_HOME", e.root.join("xdg"))
        .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()));
    let out = agent_env::common::output(&mut cmd);
    (out.status.code().unwrap_or(-1), format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

fn ok(e: &Env, s: &str) {
    let (code, out) = run_ide(e, s);
    assert_eq!(code, 0, "{out}");
}

fn titles(st: &Value) -> Vec<String> {
    st["chat"]["historyTab"]["rows"].as_array().map(|r| r.iter().map(|x| x["title"].as_str().unwrap_or("").to_string()).collect()).unwrap_or_default()
}

fn headers(st: &Value) -> Vec<String> {
    st["chat"]["historyTab"]["headers"].as_array().map(|r| r.iter().map(|x| x["title"].as_str().unwrap_or("").to_string()).collect()).unwrap_or_default()
}

const TAB: &str = "click-at /chat/header/tabs/2/rect\nsettle\nwait 200\nsettle\n";

#[test]
fn clicking_history_lists_the_chats_in_the_panel_not_in_the_quick_pick() {
    let e = env_claude();
    ok(&e, &format!("{OPEN_CLAUDE}{SHOWN}{SETTLE}{TAB}{}", dump(&e, "h.json")));
    let h = state(&e, "h.json");
    assert_eq!(h["quickInput"], Value::Null, "no Quick Pick: {}", h["quickInput"]);
    let t = &h["chat"]["historyTab"];
    assert!(t.is_object(), "the list is in the tab: {}", h["chat"]);
    assert_eq!(h["chat"]["header"]["tabs"][2]["active"], true);
    assert_eq!(h["chat"]["header"]["tabs"][0]["active"], false);
    assert_eq!(t["search"]["focused"], true, "{t}");
    assert_eq!(t["search"]["placeholder"], "Search chats\u{2026}");
    assert_eq!(titles(&h), ["fix the parser", "write the docs"], "this folder's chats only, newest first");
    assert_eq!(t["rows"][0]["time"], "1 min ago");
    assert_eq!(t["rows"][1]["time"], "1 d ago");
    assert_eq!(t["rows"][0]["current"], true, "the chat on screen is highlighted: {t}");
    assert_eq!(t["rows"][1]["current"], false);
    assert_eq!(headers(&h), [e.ws.file_name().unwrap().to_string_lossy().to_string()], "grouped by project by default");
    // the list sits under the header, inside the panel
    let (hr, lr) = (&h["chat"]["header"]["rect"], &t["list"]);
    assert!(lr[1].as_f64().unwrap() >= hr[1].as_f64().unwrap() + hr[3].as_f64().unwrap(), "{hr} {lr}");
    assert_eq!(h["chat"]["composer"], Value::Null, "the chat's composer is not shown: {}", h["chat"]);
}

#[test]
fn typing_filters_and_escape_clears_then_returns_to_the_chat() {
    let e = env_claude();
    let s = format!(
        "{OPEN_CLAUDE}{SHOWN}{SETTLE}{TAB}type docs\n{SETTLE}{}type zzzz\n{SETTLE}{}key escape\n{SETTLE}{}key escape\n{SETTLE}{}",
        dump(&e, "docs.json"),
        dump(&e, "none.json"),
        dump(&e, "cleared.json"),
        dump(&e, "back.json")
    );
    ok(&e, &s);
    assert_eq!(titles(&state(&e, "docs.json")), ["write the docs"]);
    let n = state(&e, "none.json");
    assert!(titles(&n).is_empty());
    assert_eq!(n["chat"]["historyTab"]["empty"], "No chats match");
    let c = state(&e, "cleared.json");
    assert_eq!(c["chat"]["historyTab"]["search"]["text"], "", "the first Escape clears the text: {}", c["chat"]["historyTab"]);
    assert_eq!(titles(&c).len(), 2);
    let b = state(&e, "back.json");
    assert_eq!(b["chat"]["historyTab"], Value::Null, "the second Escape returns to the chat");
    assert_eq!(b["chat"]["header"]["tabs"][0]["active"], true);
    assert!(b["chat"]["composer"].is_object());
}

#[test]
fn the_toggle_groups_by_day_and_back() {
    let e = env_claude();
    let s = format!("{OPEN_CLAUDE}{SHOWN}{SETTLE}{TAB}click-at /chat/historyTab/toggle/1/rect\n{SETTLE}{}click-at /chat/historyTab/toggle/0/rect\n{SETTLE}{}", dump(&e, "day.json"), dump(&e, "proj.json"));
    ok(&e, &s);
    let d = state(&e, "day.json");
    assert_eq!(headers(&d), ["Today", "Yesterday"]);
    assert_eq!(d["chat"]["historyTab"]["toggle"][1]["active"], true);
    assert_eq!(headers(&state(&e, "proj.json")).len(), 1);
    // remembered like Agent Mode's grouping
    let ui: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("state/ui-state.json")).or_else(|_| std::fs::read_to_string(e.cfg.join("ui-state.json"))).unwrap_or_default()).unwrap_or(Value::Null);
    assert_eq!(ui["agentMode"]["historyGroupBy"], "project", "{ui}");
}

#[test]
fn enter_and_click_open_the_chat_and_switch_to_the_chat_tab() {
    let e = env_claude();
    let s = format!(
        "{OPEN_CLAUDE}{SHOWN}{SETTLE}{TAB}key down\nkey enter\nwait-for 15000 /agent/history/restored/id == \"{B}\"\n{SETTLE}{}{TAB}click-at /chat/historyTab/rows/0/rect\nwait-for 15000 /agent/history/restored/id == \"{A}\"\n{SETTLE}{}",
        dump(&e, "enter.json"),
        dump(&e, "click.json")
    );
    ok(&e, &s);
    let a = state(&e, "enter.json");
    assert_eq!(a["chat"]["historyTab"], Value::Null);
    assert_eq!(a["chat"]["header"]["tabs"][0]["active"], true);
    assert_eq!(a["chat"]["view"], "workbench.panel.chat");
    let b = state(&e, "click.json");
    assert_eq!(b["chat"]["historyTab"], Value::Null);
}

#[test]
fn right_click_offers_rename_and_delete() {
    let e = env_claude();
    ok(&e, &format!("{OPEN_CLAUDE}{SHOWN}{SETTLE}{TAB}rclick-at /chat/historyTab/rows/1/rect\nsettle\n{}", dump(&e, "m.json")));
    assert_eq!(state(&e, "m.json")["contextMenu"], json!(["Rename", "Delete"]));
}

#[test]
fn an_empty_history_says_so() {
    let e = env_claude();
    write_index(&e, vec![]);
    std::fs::remove_dir_all(home(&e).join(".claude")).unwrap();
    ok(&e, &format!("{OPEN_CLAUDE}{SETTLE}{TAB}{}", dump(&e, "e.json")));
    let t = &state(&e, "e.json")["chat"]["historyTab"];
    assert_eq!(t["empty"], "No chats yet", "{t}");
}

#[test]
fn two_thousand_chats_lay_out_only_the_visible_rows() {
    let e = env_claude();
    let ws = p(&e.ws);
    let entries: Vec<Value> = (0..2000).map(|i| entry(&ws, &format!("{:08x}-1111-4111-8111-111111111111", i + 100), &format!("Chat number {i} about the parser"), 600 * (i as i64 + 1))).collect();
    write_index(&e, entries);
    ok(&e, &format!("{OPEN_CLAUDE}{SETTLE}{TAB}{}", dump(&e, "big.json")));
    let t = &state(&e, "big.json")["chat"]["historyTab"];
    assert_eq!(t["totalRows"], 2002, "{t}");
    let painted = t["paintedRows"].as_u64().unwrap();
    assert!(painted > 3 && painted < 60, "{painted}");
    assert_eq!(t["rows"].as_array().unwrap().len() as u64, painted);
}

#[test]
fn the_history_command_still_opens_the_quick_pick() {
    let e = env_claude();
    ok(&e, &format!("{OPEN_CLAUDE}{SHOWN}{SETTLE}cmd workbench.action.chat.history\nwait-for 15000 /quickInput != null\n{}", dump(&e, "q.json")));
    let q = state(&e, "q.json");
    assert!(q["quickInput"] != Value::Null);
    assert_eq!(q["chat"]["historyTab"], Value::Null);
}
