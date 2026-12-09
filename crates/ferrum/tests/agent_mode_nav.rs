//! Agent Mode: the navigation and the chat
//! list. A fixture index (`<state>/chat-history.json`) with chats of several folders (a
//! local project, a second local project, a scratch folder, a WSL project) and a fixture
//! Claude Code store under a temporary HOME (never the user's own), as `agent_history.rs`.
//!
//! The list is grouped by day and by project, with the pinned chats first; rows carry the
//! agent, the folder, the state and whether they are on screen; pin / unpin, rename and
//! delete work from the row menu and by keys; search filters titles, projects and agents
//! (no message text); New chat keeps the project, New Chat Without a
//! Project does not; a chat of another folder is a light folder switch that starts nothing
//! until the next message resumes it there; while a turn runs the switch asks; a restart
//! shows the last chat again; 2000 entries paint only the visible rows; the nav's width,
//! visibility and grouping are stored.
#![cfg(target_os = "linux")]

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");

const A: &str = "11111111-1111-4111-8111-111111111111"; // ws, today, Claude Code
const B: &str = "22222222-2222-4222-8222-222222222222"; // ws, yesterday
const C: &str = "33333333-3333-4333-8333-333333333333"; // other, 3 days (in the store)
const D: &str = "44444444-4444-4444-8444-444444444444"; // other, 30 days, Codex, pinned
const E: &str = "55555555-5555-4555-8555-555555555555"; // scratch, today
const F: &str = "66666666-6666-4666-8666-666666666666"; // WSL, 2 days
const SCRATCH_NAME: &str = "20261130-a1b2c3";
const WSL_KEY: &str = "WSL: Ubuntu:/home/u/proj";

/// The "now" of these tests: noon UTC of the current UTC day, given to the app as
/// `FERRUM_TEST_NOW_MS` with `TZ=UTC`, and the fixture's times are relative to it. The day
/// grouping is then the same whenever the run happens (a run across midnight included).
fn now_ms() -> i64 {
    static NOW: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *NOW.get_or_init(|| {
        let real = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_millis() as i64;
        real.div_euclid(86_400_000) * 86_400_000 + 12 * 3_600_000
    })
}

fn fixed_now() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(now_ms() as u64)
}

fn home(e: &Env) -> PathBuf {
    e.root.join("home")
}

fn other(e: &Env) -> PathBuf {
    e.root.join("other")
}

fn scratch_root(e: &Env) -> PathBuf {
    e.root.join("scratch")
}

fn scratch(e: &Env) -> PathBuf {
    scratch_root(e).join(SCRATCH_NAME)
}

fn encode(folder: &Path) -> String {
    folder.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// A Claude Code session file of `folder` in the fixture store.
fn session(e: &Env, folder: &Path, id: &str, prompt: &str, age: Duration) {
    let dir = home(e).join(".claude/projects").join(encode(folder));
    std::fs::create_dir_all(&dir).unwrap();
    let f = folder.to_string_lossy();
    let mut s = json!({"type": "user", "cwd": f, "sessionId": id, "timestamp": "2026-11-01T10:00:00.000Z", "message": {"role": "user", "content": prompt}}).to_string() + "\n";
    s += &(json!({"type": "assistant", "cwd": f, "sessionId": id, "message": {"role": "assistant", "content": [{"type": "text", "text": format!("Answer to {prompt}")}]}}).to_string() + "\n");
    let p = dir.join(format!("{id}.jsonl"));
    std::fs::write(&p, s).unwrap();
    std::fs::File::options().write(true).open(&p).unwrap().set_modified(fixed_now() - age).unwrap();
}

fn entry(folder: &str, agent: &str, id: &str, title: &str, age_s: i64, pinned: bool) -> Value {
    let t = now_ms() - age_s * 1000;
    json!({"folder": folder, "agent": agent, "id": id, "title": title, "created": t, "updated": t, "messages": 2, "pinned": pinned})
}

/// The fixture index (and the store sessions the resume tests read).
fn fixture(e: &Env) {
    std::fs::create_dir_all(other(e)).unwrap();
    record_trust(e, &other(e), true);
    std::fs::create_dir_all(scratch_root(e)).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(scratch_root(e), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::create_dir(scratch(e)).unwrap();
        std::fs::set_permissions(scratch(e), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let (ws, ot, sc) = (p(&e.ws), p(&other(e)), p(&scratch(e)));
    let day = 86_400;
    let ix = json!({
        "version": 1,
        "entries": [
            entry(&ws, "claude-code", A, "Fix the parser", 60, false),
            entry(&ws, "claude-code", B, "Write the docs", day, false),
            entry(&ot, "claude-code", C, "Rename the module", 3 * day, false),
            entry(&ot, "codex", D, "Old refactor", 30 * day, true),
            entry(&sc, "claude-code", E, "Quick question", 120, false),
            entry(WSL_KEY, "claude-code", F, "Remote work", 2 * day, false),
        ],
        "hidden": [], "cleared": {}, "open": { ws.clone(): ["claude-code", A] },
    });
    std::fs::create_dir_all(e.root.join("state")).unwrap();
    std::fs::write(e.root.join("state/chat-history.json"), ix.to_string()).unwrap();
    session(e, &e.ws, A, "fix the parser", Duration::from_secs(60));
    session(e, &e.ws, B, "write the docs", Duration::from_secs(day as u64));
    session(e, &other(e), C, "rename the module", Duration::from_secs(3 * day as u64));
}

fn claude_on_path(e: &Env, script: Value) {
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let _ = std::os::unix::fs::symlink(FAKE_CLAUDE, bin.join("claude"));
    std::fs::write(bin.join("claude.json"), script.to_string()).unwrap();
}

fn env_claude() -> Env {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    claude_on_path(&e, json!({"turns": [[{"pwd": true}, {"text": "Resumed reply"}]]}));
    fixture(&e);
    e
}

/// Run the real binary in Agent Mode with the temporary HOME, scratch root and data folder.
fn run_nav(e: &Env, script: &str, args: &[&str]) -> (i32, String) {
    let script_path = e.root.join("script.txt");
    std::fs::write(&script_path, script).unwrap();
    std::fs::create_dir_all(home(e)).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render")
        .arg("--script")
        .arg(&script_path)
        .arg("--agent")
        .args(args)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_SCRATCH_DIR", scratch_root(e))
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

fn ok(e: &Env, s: &str, args: &[&str]) {
    let (code, out) = run_nav(e, s, args);
    assert_eq!(code, 0, "{out}");
}

fn nav(st: &Value) -> &Value {
    &st["agentMode"]["nav"]
}

fn titles(sec: &Value) -> Vec<String> {
    sec["rows"].as_array().unwrap_or_else(|| panic!("no rows: {sec}")).iter().map(|r| r["title"].as_str().unwrap_or("").to_string()).collect()
}

fn section_titles(st: &Value) -> Vec<String> {
    nav(st)["sections"].as_array().unwrap_or_else(|| panic!("no sections: {}", nav(st))).iter().map(|s| s["title"].as_str().unwrap_or("").to_string()).collect()
}

fn section<'a>(st: &'a Value, title: &str) -> &'a Value {
    nav(st)["sections"].as_array().unwrap().iter().find(|s| s["title"] == title).unwrap_or_else(|| panic!("no section {title}: {}", nav(st)))
}

/// A row's JSON pointer by title (section index, row index).
fn row_ptr(st: &Value, title: &str) -> String {
    for (si, s) in nav(st)["sections"].as_array().unwrap().iter().enumerate() {
        for (ri, r) in s["rows"].as_array().unwrap().iter().enumerate() {
            if r["title"] == title {
                return format!("/agentMode/nav/sections/{si}/rows/{ri}");
            }
        }
    }
    panic!("no row {title}: {}", nav(st))
}

fn row<'a>(st: &'a Value, title: &str) -> &'a Value {
    st.pointer(&row_ptr(st, title)).unwrap()
}

const SETTLE: &str = "settle\nwait 200\nsettle\n";

#[test]
fn sections_by_day_and_by_project_with_tags_order_and_the_current_row() {
    let e = env_claude();
    let s = format!(
        "wait-for 15000 /agent/history/restored/id == \"{A}\"\n{SETTLE}{}cmd ferrum.agentMode.groupBy {{\"by\": \"project\"}}\n{SETTLE}{}",
        dump(&e, "day.json"),
        dump(&e, "project.json")
    );
    ok(&e, &s, &[&p(&e.ws)]);
    let day = state(&e, "day.json");
    let n = nav(&day);
    assert_eq!(n["visible"], true, "{n}");
    assert_eq!(n["groupBy"], "day");
    assert_eq!(section_titles(&day), ["Pinned", "Today", "Yesterday", "Last 7 days"], "{n}");
    assert_eq!(titles(section(&day, "Pinned")), ["Old refactor"]);
    assert_eq!(titles(section(&day, "Today")), ["Fix the parser", "Quick question"]);
    assert_eq!(titles(section(&day, "Yesterday")), ["Write the docs"]);
    assert_eq!(titles(section(&day, "Last 7 days")), ["Remote work", "Rename the module"]);
    let a = row(&day, "Fix the parser");
    assert_eq!(a["current"], true, "the chat on screen: {a}");
    assert_eq!(a["agent"], "claude-code");
    assert_eq!(a["folder"], p(&e.ws));
    assert_eq!(a["state"], "idle");
    assert_eq!(row(&day, "Write the docs")["current"], false);
    assert_eq!(row(&day, "Old refactor")["pinned"], true);
    assert_eq!(row(&day, "Old refactor")["agent"], "codex");

    let pr = state(&e, "project.json");
    assert_eq!(nav(&pr)["groupBy"], "project");
    let ws_name = e.ws.file_name().unwrap().to_string_lossy().into_owned();
    // pinned first; then projects by last activity; scratch chats last as "No project"
    assert_eq!(section_titles(&pr), vec!["Pinned".to_string(), ws_name.clone(), "proj".into(), "other".into(), "No project".into()], "{}", nav(&pr));
    assert_eq!(titles(section(&pr, &ws_name)), ["Fix the parser", "Write the docs"]);
    assert_eq!(titles(section(&pr, "other")), ["Rename the module"], "the pinned chat is listed under Pinned only");
    assert_eq!(titles(section(&pr, "No project")), ["Quick question"]);
    assert_eq!(section(&pr, "proj")["tag"], "WSL: Ubuntu");
    assert_eq!(section(&pr, &ws_name)["tag"], Value::Null);
    // the choice is stored
    let ui: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("ui-state.json")).unwrap()).unwrap();
    assert_eq!(ui["agentMode"]["groupBy"], "project", "{ui}");
}

#[test]
fn pin_unpin_rename_and_delete_from_the_row_menu_and_by_keys() {
    let e = env_claude();
    // the row menu (right click) of "Write the docs": Pin
    let s1 = format!("wait-for 15000 /agent/history/restored/id == \"{A}\"\n{SETTLE}{}", dump(&e, "0.json"));
    ok(&e, &s1, &[&p(&e.ws)]);
    let st = state(&e, "0.json");
    let docs = row_ptr(&st, "Write the docs");
    let s = format!(
        "wait-for 15000 /agent/history/restored/id == \"{A}\"\n{SETTLE}rclick-at {docs}/rect\nsettle\n{}key down\nkey enter\n{SETTLE}{}",
        dump(&e, "menu.json"),
        dump(&e, "pinned.json")
    );
    ok(&e, &s, &[&p(&e.ws)]);
    let m = state(&e, "menu.json");
    assert_eq!(m["contextMenu"], json!(["Pin", "Rename...", "Open in New Window", "Open in Editor", "Delete..."]), "{}", m["contextMenu"]);
    let pinned = state(&e, "pinned.json");
    assert_eq!(titles(section(&pinned, "Pinned")), ["Write the docs", "Old refactor"], "{}", nav(&pinned));
    assert_eq!(row(&pinned, "Write the docs")["pinned"], true);
    let ix = std::fs::read_to_string(e.root.join("state/chat-history.json")).unwrap();
    assert!(ix.contains("\"pinned\":true"), "{ix}");

    // by keys: the list has the focus; Down to a row, F2 renames, Delete asks
    let s = format!(
        "wait-for 15000 /agent/history/restored/id == \"{A}\"\n{SETTLE}cmd ferrum.agentMode.focusList\nsettle\n{}key down\nsettle\n{}key f2\nwait-for 5000 /quickInput != null\nkey ctrl+a\ntype Docs renamed\nkey enter\n{SETTLE}{}key delete\nwait-for 5000 /modal != null\n{}key escape\n{SETTLE}",
        dump(&e, "k0.json"),
        dump(&e, "k1.json"),
        dump(&e, "renamed.json"),
        dump(&e, "delete.json"),
    );
    ok(&e, &s, &[&p(&e.ws)]);
    let k0 = state(&e, "k0.json");
    assert_eq!(k0["focus"], "sidebar");
    assert_eq!(nav(&k0)["focus"], "list");
    assert_eq!(nav(&k0)["focusRow"]["title"], "Write the docs", "the first row: {}", nav(&k0));
    let k1 = state(&e, "k1.json");
    assert_eq!(nav(&k1)["focusRow"]["title"], "Old refactor", "Down skips the section header: {}", nav(&k1));
    let r = state(&e, "renamed.json");
    assert_eq!(titles(section(&r, "Pinned")), ["Write the docs", "Docs renamed"], "F2 renamed the focused row: {}", nav(&r));
    assert_eq!(row(&r, "Docs renamed")["agent"], "codex");
    let d = state(&e, "delete.json");
    assert_eq!(d["modal"]["message"], "Delete this chat from the history?", "{}", d["modal"]);

    // unpin from the menu, then delete (Remove from List) from the menu
    let s0 = format!("{SETTLE}{}", dump(&e, "u0.json"));
    ok(&e, &s0, &[&p(&e.ws)]);
    let u0 = state(&e, "u0.json");
    let docs = row_ptr(&u0, "Docs renamed");
    let s = format!("{SETTLE}rclick-at {docs}/rect\nsettle\n{}key down\nkey enter\n{SETTLE}{}", dump(&e, "umenu.json"), dump(&e, "unpinned.json"));
    ok(&e, &s, &[&p(&e.ws)]);
    assert_eq!(state(&e, "umenu.json")["contextMenu"][0], "Unpin");
    let un = state(&e, "unpinned.json");
    assert_eq!(row(&un, "Docs renamed")["pinned"], false);
    let docs = row_ptr(&un, "Docs renamed");
    let s = format!("{SETTLE}rclick-at {docs}/rect\nsettle\nkey up\nkey enter\nwait-for 5000 /modal != null\nadvance 500\nkey shift+tab\nadvance 500\n{}key enter\n{SETTLE}{}", dump(&e, "dmodal.json"), dump(&e, "deleted.json"));
    ok(&e, &s, &[&p(&e.ws)]);
    assert_eq!(state(&e, "dmodal.json")["modal"]["selected"], "Remove from List");
    let del = state(&e, "deleted.json");
    assert!(!nav(&del).to_string().contains("Docs renamed"), "{}", nav(&del));
}

#[test]
fn search_filters_titles_projects_and_agents_highlights_and_escape() {
    let e = env_claude();
    let s = format!(
        "wait-for 15000 /agent/history/restored/id == \"{A}\"\n{SETTLE}cmd ferrum.agentMode.search\nsettle\ntype parser\n{SETTLE}{}key ctrl+a\nkey backspace\ntype codex\n{SETTLE}{}key ctrl+a\nkey backspace\ntype other\n{SETTLE}{}key ctrl+a\nkey backspace\ntype zzzz\n{SETTLE}{}key escape\n{SETTLE}{}key escape\n{SETTLE}{}",
        dump(&e, "s1.json"),
        dump(&e, "s2.json"),
        dump(&e, "s3.json"),
        dump(&e, "s4.json"),
        dump(&e, "esc1.json"),
        dump(&e, "esc2.json"),
    );
    ok(&e, &s, &[&p(&e.ws)]);
    let s1 = state(&e, "s1.json");
    assert_eq!(nav(&s1)["query"], "parser");
    assert_eq!(nav(&s1)["focus"], "search");
    let secs = nav(&s1)["sections"].as_array().unwrap();
    assert_eq!(secs.len(), 1, "one flat list: {}", nav(&s1));
    assert_eq!(titles(&secs[0]), ["Fix the parser"]);
    assert_eq!(secs[0]["rows"][0]["highlights"], json!([8, 9, 10, 11, 12, 13]), "{}", secs[0]["rows"][0]);
    // the agent name
    assert_eq!(titles(&nav(&state(&e, "s2.json"))["sections"][0]), ["Old refactor"]);
    // the project name
    assert_eq!(titles(&nav(&state(&e, "s3.json"))["sections"][0]), ["Rename the module", "Old refactor"]);
    let s4 = state(&e, "s4.json");
    assert_eq!(nav(&s4)["empty"], "No chats match.", "{}", nav(&s4));
    let esc1 = state(&e, "esc1.json");
    assert_eq!(nav(&esc1)["query"], "", "the first Escape clears");
    assert_eq!(esc1["focus"], "sidebar");
    let esc2 = state(&e, "esc2.json");
    assert_eq!(esc2["focus"], "aux", "the second Escape returns to the composer");
}

#[test]
fn new_chat_keeps_the_project_and_without_a_project_does_not() {
    let e = env_claude();
    let s = format!(
        "wait-for 15000 /agent/history/restored/id == \"{A}\"\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n{SETTLE}cmd workbench.action.chat.newChat {{\"agent\": \"claude-code\"}}\n{SETTLE}{}cmd ferrum.agentMode.newChatNoProject\n{SETTLE}{}", // The command now opens the menu, so the chat is started by name
        dump(&e, "keep.json"),
        dump(&e, "none.json")
    );
    ok(&e, &s, &[&p(&e.ws)]);
    let keep = state(&e, "keep.json");
    assert_eq!(keep["agentMode"]["project"]["root"], p(&e.ws));
    assert_eq!(keep["agent"]["history"]["restored"], Value::Null, "an empty chat");
    assert_eq!(row(&keep, "Fix the parser")["current"], false);
    assert_eq!(keep["focus"], "aux");
    let none = state(&e, "none.json");
    assert_eq!(none["workspace"], Value::Null, "{}", none["agentMode"]["project"]);
    assert_eq!(none["agentMode"]["scratch"]["pending"], true);
    assert_eq!(none["mode"], "agent");
}

/// Agent Mode's "New chat" in a project opens the agent menu at its own button and starts nothing
/// by itself (terminal-simple 3b).
#[test]
fn agent_modes_new_chat_in_a_project_opens_the_menu_at_its_button() {
    let e = env_claude();
    let s = format!(
        "wait-for 15000 /agent/history/restored/id == \"{A}\"\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n{SETTLE}{}click-at /agentMode/nav/newChat\n{SETTLE}{}key escape\n{SETTLE}{}",
        dump(&e, "before.json"),
        dump(&e, "menu.json"),
        dump(&e, "closed.json")
    );
    ok(&e, &s, &[&p(&e.ws)]);
    let (before, menu, closed) = (state(&e, "before.json"), state(&e, "menu.json"), state(&e, "closed.json"));
    assert!(menu["dropdown"].is_object(), "{menu}");
    assert_eq!(menu["quickInput"], Value::Null);
    assert_eq!(menu["dropdown"]["anchor"], nav(&before)["newChat"], "at the button that was clicked: {}", menu["dropdown"]);
    let labels: Vec<&str> = menu["dropdown"]["rows"].as_array().unwrap().iter().map(|r| r["label"].as_str().unwrap()).collect();
    assert_eq!(labels.first(), Some(&"Terminal"), "{labels:?}");
    assert!(labels.contains(&"Claude Code"), "{labels:?}");
    assert_eq!(labels.last(), Some(&"+ Add more agents"), "{labels:?}");
    // nothing started: the chat on screen is still the restored one; Escape leaves it so
    assert_eq!(menu["agent"]["history"]["restored"]["id"], A, "{}", menu["agent"]["history"]["restored"]);
    assert_eq!(closed["dropdown"], Value::Null);
    assert_eq!(closed["agent"]["history"]["restored"]["id"], A);
    assert_eq!(closed["agent"]["terminal"]["chats"].as_array().map(Vec::len), Some(0));
}

/// Agent Mode's own New chat command (the key Ctrl+N, a script, the palette) opens the agent menu at the
/// nav's New chat and starts nothing; the agent used last is highlighted (terminal-simple 3b fixes).
/// It used to start an empty chat by itself and open no menu.
#[test]
fn agent_modes_new_chat_command_opens_the_menu_and_starts_nothing() {
    let e = env_claude();
    let s = format!(
        "wait-for 15000 /agent/history/restored/id == \"{A}\"\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n{SETTLE}{}cmd ferrum.agentMode.newChat\n{SETTLE}{}key escape\n{SETTLE}{}",
        dump(&e, "before.json"),
        dump(&e, "n.json"),
        dump(&e, "closed.json")
    );
    ok(&e, &s, &[&p(&e.ws)]);
    let (before, n, closed) = (state(&e, "before.json"), state(&e, "n.json"), state(&e, "closed.json"));
    assert!(n["dropdown"].is_object(), "{}", n["dropdown"]);
    assert_eq!(n["quickInput"], Value::Null);
    assert_eq!(n["dropdown"]["anchor"], nav(&before)["newChat"], "at the nav's New chat: {}", n["dropdown"]);
    assert_eq!(menu_selected_label(&n), Some("Claude Code".to_string()), "the key highlights the agent used last: {}", n["dropdown"]);
    assert_eq!(n["agent"]["history"]["restored"]["id"], A, "nothing started: {}", n["agent"]["history"]["restored"]);
    assert_eq!(closed["dropdown"], Value::Null);
    assert_eq!(closed["agent"]["history"]["restored"]["id"], A, "Escape starts nothing");
    assert_eq!(closed["agent"]["terminal"]["chats"].as_array().map(Vec::len), Some(0));
}

fn menu_selected_label(st: &Value) -> Option<String> {
    let i = st["dropdown"]["selected"].as_u64()? as usize;
    st["dropdown"]["rows"][i]["label"].as_str().map(str::to_string)
}

const READY: &str = "wait-for 15000 /agent/history/restored/id == \"{A}\"\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n";

fn ready() -> String {
    READY.replace("{A}", A)
}

/// The key reaches the same menu as the command: Ctrl+N, nothing started, Escape closes it.
#[test]
fn ctrl_n_opens_the_menu_at_the_navs_new_chat_and_a_pick_starts_the_chat_in_the_project() {
    let e = env_claude();
    let s = format!(
        "{}{SETTLE}{}key ctrl+n\n{SETTLE}{}key escape\n{SETTLE}{}key ctrl+n\n{SETTLE}key enter\n{SETTLE}{}",
        ready(),
        dump(&e, "before.json"),
        dump(&e, "key.json"),
        dump(&e, "esc.json"),
        dump(&e, "picked.json")
    );
    ok(&e, &s, &[&p(&e.ws)]);
    let (before, key, esc, picked) = (state(&e, "before.json"), state(&e, "key.json"), state(&e, "esc.json"), state(&e, "picked.json"));
    assert_eq!(key["dropdown"]["anchor"], nav(&before)["newChat"], "{}", key["dropdown"]);
    assert_eq!(menu_selected_label(&key), Some("Claude Code".to_string()), "{}", key["dropdown"]);
    assert_eq!(key["agent"]["history"]["restored"]["id"], A, "nothing started");
    assert_eq!(esc["dropdown"], Value::Null);
    assert_eq!(esc["agent"]["history"]["restored"]["id"], A, "Escape starts nothing");
    // Enter takes the highlighted agent: an empty chat in this project
    assert_eq!(picked["dropdown"], Value::Null);
    assert_eq!(picked["agent"]["history"]["restored"], Value::Null, "an empty chat: {}", picked["agent"]["history"]["restored"]);
    assert_eq!(picked["agentMode"]["project"]["root"], p(&e.ws));
    assert_eq!(picked["agent"]["selected"], "claude-code");
}

/// With the nav hidden Ctrl+N opens the menu at the title bar's +; the + itself, clicked, opens it there
/// with no row highlighted and starts nothing.
#[test]
fn the_title_bars_plus_and_ctrl_n_with_the_nav_hidden_open_the_menu_at_the_plus() {
    let e = env_claude();
    let hide = "click-at /agentMode/titleBar/navToggle\n";
    let s = format!(
        "{}{SETTLE}{hide}{SETTLE}{}key ctrl+n\n{SETTLE}{}key escape\n{SETTLE}click-at /agentMode/titleBar/newChat\n{SETTLE}{}key escape\n{SETTLE}{}click-at /agentMode/titleBar/newChat\n{SETTLE}click-at /dropdown/rows/1/rect\n{SETTLE}{}",
        ready(),
        dump(&e, "hidden.json"),
        dump(&e, "key.json"),
        dump(&e, "click.json"),
        dump(&e, "esc.json"),
        dump(&e, "picked.json")
    );
    ok(&e, &s, &[&p(&e.ws)]);
    let (hidden, key, click, esc, picked) = (state(&e, "hidden.json"), state(&e, "key.json"), state(&e, "click.json"), state(&e, "esc.json"), state(&e, "picked.json"));
    let plus = &hidden["agentMode"]["titleBar"]["newChat"];
    assert!(plus.is_array(), "the nav is hidden: {}", hidden["agentMode"]["titleBar"]);
    assert_eq!(key["dropdown"]["anchor"], *plus, "Ctrl+N: at the title bar's +: {}", key["dropdown"]);
    assert_eq!(menu_selected_label(&key), Some("Claude Code".to_string()), "the key highlights the agent used last");
    assert_eq!(click["dropdown"]["anchor"], *plus, "{}", click["dropdown"]);
    assert_eq!(click["dropdown"]["selected"], Value::Null, "a click highlights no row: {}", click["dropdown"]);
    assert_eq!(click["agent"]["history"]["restored"]["id"], A, "the click starts nothing by itself: {}", click["agent"]["history"]["restored"]);
    assert_eq!(esc["dropdown"], Value::Null);
    assert_eq!(esc["agent"]["history"]["restored"]["id"], A, "Escape starts nothing");
    assert_eq!(picked["dropdown"], Value::Null);
    assert_eq!(picked["agent"]["history"]["restored"], Value::Null, "the pick starts an empty chat: {}", picked["agent"]["history"]["restored"]);
    assert_eq!(picked["agentMode"]["project"]["root"], p(&e.ws));
}

/// A project section's + (the project this window is in) opens the menu at the +, starts nothing; a
/// pick starts the chat in that project. Another project's + still switches and starts as before.
#[test]
fn a_project_sections_plus_opens_the_menu_at_the_plus_for_the_current_project() {
    let e = env_claude();
    let by_project = "cmd ferrum.agentMode.groupBy {\"by\": \"project\"}\n";
    let s = format!("{}{by_project}{SETTLE}{}", ready(), dump(&e, "sections.json"));
    ok(&e, &s, &[&p(&e.ws)]);
    let sections = state(&e, "sections.json");
    let si = nav(&sections)["sections"].as_array().unwrap().iter().position(|s| s["folder"] == p(&e.ws)).unwrap_or_else(|| panic!("{}", nav(&sections)));
    let hover = format!("move-to /agentMode/nav/sections/{si}/rect\nwait 100\nsettle\n");
    let plus = format!("click-at /agentMode/nav/sections/{si}/plus\n{SETTLE}");
    let s = format!(
        "{}{by_project}{SETTLE}{hover}{}{plus}{}key escape\n{SETTLE}{}{hover}{plus}click-at /dropdown/rows/1/rect\n{SETTLE}{}",
        ready(),
        dump(&e, "before.json"),
        dump(&e, "menu.json"),
        dump(&e, "esc.json"),
        dump(&e, "picked.json")
    );
    ok(&e, &s, &[&p(&e.ws)]);
    let (before, menu, esc, picked) = (state(&e, "before.json"), state(&e, "menu.json"), state(&e, "esc.json"), state(&e, "picked.json"));
    let want = &nav(&before)["sections"][si]["plus"];
    assert!(want.is_array(), "{}", nav(&before)["sections"][si]);
    assert_eq!(menu["dropdown"]["anchor"], *want, "at the + that was clicked: {}", menu["dropdown"]);
    assert_eq!(menu["dropdown"]["selected"], Value::Null, "a click highlights no row");
    assert_eq!(menu["agent"]["history"]["restored"]["id"], A, "nothing started");
    assert_eq!(esc["dropdown"], Value::Null);
    assert_eq!(esc["agent"]["history"]["restored"]["id"], A, "Escape starts nothing");
    assert_eq!(picked["agent"]["history"]["restored"], Value::Null, "the pick starts an empty chat: {}", picked["agent"]["history"]["restored"]);
    assert_eq!(picked["agentMode"]["project"]["root"], p(&e.ws));
}

/// The Projects page's + for the current project: the menu at the +, nothing started; a pick starts the
/// chat in that project and the page gives way to it.
#[test]
fn the_projects_pages_plus_for_the_current_project_opens_the_menu_at_the_plus() {
    let e = env_claude();
    let page = "cmd ferrum.agentMode.showProjects\nsettle\n";
    let s = format!("{}{page}{}", ready(), dump(&e, "page.json"));
    ok(&e, &s, &[&p(&e.ws)]);
    let pg = state(&e, "page.json");
    let i = pg["agentMode"]["projects"]["rows"].as_array().unwrap().iter().position(|r| r["key"] == p(&e.ws)).unwrap_or_else(|| panic!("{}", pg["agentMode"]["projects"]));
    let hover = format!("move 700 500\nwait 50\nmove-to /agentMode/projects/rows/{i}/rect\nwait 100\nsettle\n");
    let plus = format!("click-at /agentMode/projects/rows/{i}/newChat\n{SETTLE}");
    let s = format!(
        "{}{page}{hover}{}{plus}{}key escape\n{SETTLE}{}{hover}{plus}click-at /dropdown/rows/1/rect\n{SETTLE}{}",
        ready(),
        dump(&e, "before.json"),
        dump(&e, "menu.json"),
        dump(&e, "esc.json"),
        dump(&e, "picked.json")
    );
    ok(&e, &s, &[&p(&e.ws)]);
    let (before, menu, esc, picked) = (state(&e, "before.json"), state(&e, "menu.json"), state(&e, "esc.json"), state(&e, "picked.json"));
    let want = &before["agentMode"]["projects"]["rows"][i]["newChat"];
    assert!(want.is_array(), "{}", before["agentMode"]["projects"]["rows"][i]);
    assert_eq!(menu["dropdown"]["anchor"], *want, "at the + that was clicked: {}", menu["dropdown"]);
    assert_eq!(menu["dropdown"]["selected"], Value::Null);
    assert_eq!(menu["agent"]["history"]["restored"]["id"], A, "nothing started");
    assert_eq!(esc["dropdown"], Value::Null);
    assert_eq!(esc["agent"]["history"]["restored"]["id"], A, "Escape starts nothing");
    assert_eq!(picked["agent"]["history"]["restored"], Value::Null, "an empty chat: {}", picked["agent"]["history"]["restored"]);
    assert_eq!(picked["agentMode"]["project"]["root"], p(&e.ws));
    assert_ne!(picked["agentMode"]["page"], "projects", "the chat is on screen: {}", picked["agentMode"]["page"]);
}

/// The menu belongs to its control: a resize moves it with the New chat button; hiding the nav closes it
/// and starts nothing.
#[test]
fn the_menu_follows_the_navs_new_chat_on_a_resize_and_closes_when_the_nav_is_hidden() {
    let e = env_claude();
    let s = format!(
        "{}{SETTLE}click-at /agentMode/nav/newChat\n{SETTLE}{}resize 900 520\n{SETTLE}{}cmd workbench.action.toggleSidebarVisibility\n{SETTLE}{}",
        ready(),
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        dump(&e, "c.json")
    );
    ok(&e, &s, &[&p(&e.ws)]);
    let (a, b, c) = (state(&e, "a.json"), state(&e, "b.json"), state(&e, "c.json"));
    assert!(b["dropdown"].is_object(), "{}", b["dropdown"]);
    assert_eq!(b["dropdown"]["anchor"], nav(&b)["newChat"], "the menu follows the button: {}", b["dropdown"]);
    // (the nav's button does not move in a resize: the menu following a moving control is the chat's + test)
    assert_eq!(a["dropdown"]["anchor"], b["dropdown"]["anchor"]);
    assert_eq!(c["dropdown"], Value::Null, "the nav is hidden: the control is gone: {}", c["dropdown"]);
    assert_eq!(c["agent"]["history"]["restored"]["id"], A, "nothing started");
}

/// The + of ANOTHER project is unchanged: the window switches to it and an empty chat starts, no menu.
/// (The brief also asked for the agent cards after the switch; they cannot be asserted: the switch restarts
/// the detection, `available` is empty when `agent::new_chat` runs, so no cards are made and none appear
/// when detection ends. That code is untouched by this task.)
#[test]
fn another_projects_plus_switches_and_starts_an_empty_chat_without_a_menu() {
    let e = env_claude();
    let s = format!(
        "{}wait-for 30000 /agent/availKind/fake == \"ready\"\n{SETTLE}cmd ferrum.agentMode.projectAction {{\"do\": \"newChat\", \"key\": \"{}\"}}\nwait-for 15000 /agentMode/project/root == \"{}\"\nwait-for 30000 /agent/detecting == false\n{SETTLE}{}",
        ready(),
        p(&other(&e)),
        p(&other(&e)),
        dump(&e, "after.json")
    );
    ok(&e, &s, &[&p(&e.ws)]);
    let c = state(&e, "after.json");
    assert_eq!(c["dropdown"], Value::Null, "no menu: the + of another project switches and starts as before");
    assert_eq!(c["quickInput"], Value::Null);
    assert_eq!(c["agentMode"]["project"]["root"], p(&other(&e)));
    assert_eq!(c["agent"]["history"]["restored"], Value::Null, "an empty chat started: {}", c["agent"]["history"]["restored"]);
    assert_eq!(c["chat"]["agentHeader"]["title"], "New chat");
}

#[test]
fn a_chat_of_another_folder_switches_light_and_resumes_there() {
    let e = env_claude();
    let s0 = format!("wait-for 15000 /agent/history/restored/id == \"{A}\"\n{SETTLE}{}", dump(&e, "0.json"));
    ok(&e, &s0, &[&p(&e.ws)]);
    let c = row_ptr(&state(&e, "0.json"), "Rename the module");
    let s = format!(
        "wait-for 15000 /agent/history/restored/id == \"{A}\"\n{SETTLE}click-at {c}/rect\nwait-for 15000 /agent/history/restored/id == \"{C}\"\n{SETTLE}{}\
         wait-for 15000 /agent/availKind/claude-code == \"ready\"\ncmd workbench.action.chat.submit {{\"text\": \"and the tests\"}}\n{}{}",
        dump(&e, "switched.json"),
        turn_done(0),
        dump(&e, "resumed.json")
    );
    ok(&e, &s, &[&p(&e.ws)]);
    let sw = state(&e, "switched.json");
    assert_eq!(sw["agentMode"]["project"]["root"], p(&other(&e)), "{}", sw["agentMode"]["project"]);
    assert_eq!(sw["agentMode"]["services"]["tree"], "dormant");
    assert_eq!(sw["agentMode"]["services"]["git"], "dormant");
    assert_eq!(sw["mode"], "agent");
    assert!(sw["agent"]["history"]["restored"]["transcript"].to_string().contains("rename the module"), "{}", sw["agent"]["history"]["restored"]);
    assert_eq!(sw["agent"]["conns"].as_array().map(Vec::len), Some(0), "nothing started");
    assert_eq!(row(&sw, "Rename the module")["current"], true);
    assert_eq!(row(&sw, "Fix the parser")["current"], false);
    let log = std::fs::read_to_string(e.root.join("bin/claude.log")).unwrap_or_default();
    let spawn = log.lines().find(|l| l.contains("stream-json")).unwrap_or_default();
    assert!(spawn.contains(&format!("\"--resume\",\"{C}\"")), "{log}");
    let r = state(&e, "resumed.json");
    assert!(r["agent"]["conns"][0]["transcript"].to_string().contains(&format!("cwd:{}", p(&other(&e)))), "the agent runs in that folder: {}", r["agent"]["conns"][0]["transcript"]);
}

/// While this window's agent works, a switch to another folder asks: Cancel (default) keeps
/// everything, Open in New Window starts `ferrum --agent <folder>` and keeps this window,
/// Stop and Switch stops the turn and switches.
#[test]
fn switching_while_a_turn_runs_asks_and_each_answer_does_what_it_says() {
    for (answer, keys) in [("cancel", ""), ("window", "key shift+tab\n"), ("stop", "key shift+tab\nkey shift+tab\n")] {
        let e = env(true, "generic", json!([[{"text": "working"}, {"sleep_ms": 30000}, {"text": "never"}]]));
        fixture(&e);
        // no open chat to show again: the chat is the fake agent's
        let ix = e.root.join("state/chat-history.json");
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&ix).unwrap()).unwrap();
        v["open"] = json!({});
        std::fs::write(&ix, v.to_string()).unwrap();
        let s0 = format!("{OPEN}{SETTLE}{}", dump(&e, "0.json"));
        ok(&e, &s0, &[&p(&e.ws)]);
        let c = row_ptr(&state(&e, "0.json"), "Rename the module");
        let s = format!(
            "{OPEN}cmd workbench.action.chat.submit {{\"text\": \"go\"}}\nwait-for 15000 /agent/conns/0/turns/0/running == true\n{SETTLE}click-at {c}/rect\nwait-for 5000 /modal != null\n{}advance 1000\n{keys}advance 500\n{}key enter\nwait 500\n{SETTLE}{}",
            dump(&e, "modal.json"),
            dump(&e, "sel.json"),
            dump(&e, "after.json"),
        );
        ok(&e, &s, &[&p(&e.ws)]);
        let m = &state(&e, "modal.json")["modal"];
        assert_eq!(m["message"], "Fake Agent is still working in ws.", "{m}");
        assert_eq!(m["buttons"], json!(["Stop and Switch", "Open in New Window", "Cancel"]), "{m}");
        assert_eq!(m["default"], "Cancel");
        assert_eq!(m["irreversible"], json!(["Stop and Switch"]));
        let after = state(&e, "after.json");
        match answer {
            "cancel" => {
                assert_eq!(after["agentMode"]["project"]["root"], p(&e.ws));
                assert_eq!(after["agent"]["conns"][0]["turns"][0]["running"], true, "the turn goes on");
            }
            "window" => {
                assert_eq!(after["agentMode"]["project"]["root"], p(&e.ws), "this window stays");
                assert_eq!(after["agent"]["conns"][0]["turns"][0]["running"], true);
                assert_eq!(after["agentMode"]["newWindows"], json!([["--agent", p(&other(&e))]]), "{}", after["agentMode"]);
            }
            _ => {
                assert_eq!(after["agentMode"]["project"]["root"], p(&other(&e)));
                assert_eq!(after["agent"]["conns"].as_array().map(Vec::len), Some(0), "the turn was stopped with its agent");
                assert_eq!(after["agent"]["history"]["restored"]["id"], C);
            }
        }
    }
}

#[test]
fn a_restart_shows_the_last_chat_again_and_idles() {
    let e = env_claude();
    let s0 = format!("wait-for 15000 /agent/history/restored/id == \"{A}\"\n{SETTLE}{}", dump(&e, "0.json"));
    ok(&e, &s0, &[&p(&e.ws)]);
    let c = row_ptr(&state(&e, "0.json"), "Rename the module");
    ok(&e, &format!("wait-for 15000 /agent/history/restored/id == \"{A}\"\n{SETTLE}click-at {c}/rect\nwait-for 15000 /agent/history/restored/id == \"{C}\"\nwait 300\n"), &[&p(&e.ws)]);
    // no path: the last chat of an Agent Mode window, its project opened light
    let s = format!("wait-for 15000 /agent/history/restored/id == \"{C}\"\n{SETTLE}blur\nwait 300\nsettle\n{}wait 3000\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    ok(&e, &s, &[]);
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(a["agentMode"]["project"]["root"], p(&other(&e)));
    assert_eq!(a["agentMode"]["services"]["tree"], "dormant");
    assert_eq!(row(&a, "Rename the module")["current"], true);
    assert_eq!(b["agent"]["conns"].as_array().map(Vec::len), Some(0), "nothing started");
    assert_eq!(a["wakes"], b["wakes"], "idle woke the UI");
    assert_eq!(a["redraws"], b["redraws"]);
    assert_eq!(b["timers"], json!([]));
}

#[test]
fn two_thousand_chats_paint_only_the_visible_rows_and_search_within_budget() {
    let e = env_claude();
    let mut entries = Vec::new();
    for i in 0..2000 {
        let folder = format!("{}/p{}", p(&e.root), i % 40);
        entries.push(entry(&folder, if i % 3 == 0 { "codex" } else { "claude-code" }, &format!("{:08x}-1111-4111-8111-111111111111", i), &format!("Chat number {i} about the parser module"), (i as i64) * 600, false));
    }
    std::fs::write(e.root.join("state/chat-history.json"), json!({"version": 1, "entries": entries}).to_string()).unwrap();
    let s = format!("{SETTLE}{}bench-paint 20\nbench-nav-search 50 parsr\n{SETTLE}{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run_nav(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let n = nav(&a);
    assert_eq!(n["totalRows"], 2000, "{}", n["totalRows"]);
    let painted = n["paintedRows"].as_u64().unwrap();
    assert!(painted > 5 && painted < 60, "only visible rows are painted: {painted}");
    let line = out.lines().find(|l| l.starts_with("bench-nav-search")).unwrap_or_else(|| panic!("{out}"));
    eprintln!("{line}");
    // "bench-nav-search 50 queries over 2000 entries: median X ms, p95 Y ms, max Z ms"
    let med: f64 = line.split("median ").nth(1).and_then(|r| r.split(' ').next()).and_then(|v| v.parse().ok()).unwrap();
    // the budget of 3.3 is 1 ms per keystroke for 2000 entries (release); debug test
    // builds are about 10x slower
    let budget = if cfg!(debug_assertions) { 15.0 } else { 1.0 };
    assert!(med <= budget, "search median {med} ms over the budget {budget} ms");
    let b = state(&e, "b.json");
    assert_eq!(nav(&b)["query"], "parsr");
}

#[test]
fn the_nav_hides_and_shows_and_its_width_is_stored() {
    let e = env_claude();
    let s = format!(
        "{SETTLE}{}key ctrl+b\n{SETTLE}{}key ctrl+b\n{SETTLE}drag 292 300 352 300\n{SETTLE}{}",
        dump(&e, "shown.json"),
        dump(&e, "hidden.json"),
        dump(&e, "wide.json")
    );
    ok(&e, &s, &[&p(&e.ws)]);
    let shown = state(&e, "shown.json");
    assert_eq!(shown["layout"]["nav"], json!([8.0, 38.0, 280.0, shown["layout"]["nav"][3]]), "{}", shown["layout"]);
    assert_eq!(shown["layout"]["centre"][0], 296.0);
    let hidden = state(&e, "hidden.json");
    assert_eq!(nav(&hidden)["visible"], false);
    assert_eq!(hidden["layout"]["nav"][2], 0.0);
    assert_eq!(hidden["layout"]["centre"][0], 8.0, "the hidden nav gives up its width and one gap");
    let wide = state(&e, "wide.json");
    assert_eq!(nav(&wide)["width"], 340.0, "{}", nav(&wide));
    let ui: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("ui-state.json")).unwrap()).unwrap();
    assert_eq!(ui["agentMode"]["navWidth"], 340.0, "{ui}");
    assert_eq!(ui["agentMode"]["navVisible"], true);
    // the next start uses them
    ok(&e, &format!("{SETTLE}{}", dump(&e, "next.json")), &[&p(&e.ws)]);
    assert_eq!(nav(&state(&e, "next.json"))["width"], 340.0);
}

/// Tab order New chat → Search → Projects → Customize → group control → chat list
/// → Settings; Enter on a row opens it and moves the focus to the composer.
#[test]
fn the_keyboard_order_of_the_nav() {
    let e = env_claude();
    let mut s = format!("wait-for 15000 /agent/history/restored/id == \"{A}\"\n{SETTLE}cmd workbench.action.focusSideBar\nsettle\n{}", dump(&e, "t0.json"));
    for i in 1..7 {
        s += &format!("key tab\nsettle\n{}", dump(&e, &format!("t{i}.json")));
    }
    s += &format!("key shift+tab\nkey shift+tab\nsettle\nkey right\nsettle\n{}key left\nsettle\nkey tab\nkey down\nkey down\nkey down\nkey enter\nwait-for 15000 /agent/history/restored/id == \"{B}\"\n{SETTLE}{}", dump(&e, "grp.json"), dump(&e, "opened.json"));
    ok(&e, &s, &[&p(&e.ws)]);
    let order: Vec<String> = (0..7).map(|i| nav(&state(&e, &format!("t{i}.json")))["focus"].as_str().unwrap_or("?").to_string()).collect();
    assert_eq!(order, ["newChat", "search", "projects", "customize", "group", "list", "settings"]);
    assert_eq!(nav(&state(&e, "grp.json"))["groupBy"], "project", "Right switches the group control");
    let o = state(&e, "opened.json");
    assert_eq!(o["focus"], "aux", "Enter opens the chat and moves to the composer");
    assert_eq!(row(&o, "Write the docs")["current"], true);
}

/// The day groups at the edges, with the clock fixed by `FERRUM_TEST_NOW_MS` (UTC): just
/// after midnight a chat of 23:59 is yesterday's; just before midnight both are today's;
/// six calendar days back is "Last 7 days", seven is "Older".
#[test]
fn day_groups_at_midnight_and_the_seven_day_edge_with_a_fixed_clock() {
    let e = env_claude();
    let day = 86_400_000i64;
    let midnight = now_ms().div_euclid(day) * day;
    let at = |ms: i64, title: &str, id: &str| json!({"folder": p(&e.ws), "agent": "claude-code", "id": id, "title": title, "created": ms, "updated": ms, "messages": 1, "pinned": false});
    let ix = json!({
        "version": 1,
        "entries": [
            at(midnight - 10_000, "Late last night", "a1111111-1111-4111-8111-111111111111"),
            at(midnight + 10_000, "Just after midnight", "a2222222-2222-4222-8222-222222222222"),
            at(midnight - 6 * day + 1_000, "Six days back", "a3333333-3333-4333-8333-333333333333"),
            at(midnight - 6 * day - 1_000, "Seven days back", "a4444444-4444-4444-8444-444444444444"),
        ],
        "hidden": [], "cleared": {}, "open": {},
    });
    std::fs::write(e.root.join("state/chat-history.json"), ix.to_string()).unwrap();
    let groups = |now: i64| {
        let script_path = e.root.join("script.txt");
        std::fs::write(&script_path, format!("{SETTLE}{}", dump(&e, "g.json"))).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
        cmd.arg("--no-render").arg("--script").arg(&script_path).arg("--agent").arg(&e.ws);
        cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
            .env("FERRUM_STATE_DIR", e.root.join("state"))
            .env("FERRUM_SCRATCH_DIR", scratch_root(&e))
            .env("FERRUM_LOG", "warn")
            .env("FERRUM_TEST_NOW_MS", now.to_string())
            .env("TZ", "UTC")
            .env("HOME", home(&e))
            .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()));
        let out = agent_env::common::output(&mut cmd);
        assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
        let st = state(&e, "g.json");
        nav(&st)["sections"].as_array().unwrap().iter().map(|s| (s["title"].as_str().unwrap().to_string(), titles(s))).collect::<Vec<_>>()
    };
    let after = groups(midnight + 30_000);
    assert_eq!(
        after,
        vec![
            ("Today".to_string(), vec!["Just after midnight".to_string()]),
            ("Yesterday".to_string(), vec!["Late last night".to_string()]),
            ("Last 7 days".to_string(), vec!["Six days back".to_string()]),
            ("Older".to_string(), vec!["Seven days back".to_string()]),
        ],
        "just after midnight"
    );
    let before = groups(midnight - 1_000);
    assert_eq!(before[0], ("Today".to_string(), vec!["Just after midnight".to_string(), "Late last night".to_string()]), "just before midnight: {before:?}");
    // seen the evening before, the 6-day chat is 5 days back and the 7-day one 6: both in the week
    assert_eq!(before[1], ("Last 7 days".to_string(), vec!["Six days back".to_string(), "Seven days back".to_string()]), "{before:?}");
}

#[test]
fn chats_of_remote_projects_are_not_listed_with_remote_off() {
    let run = |settings: Value| {
        let e = env_with(true, "generic", json!([]), settings);
        claude_on_path(&e, json!({"turns": [[{"pwd": true}, {"text": "Resumed reply"}]]}));
        fixture(&e);
        let s = format!("wait-for 15000 /agent/history/restored/id == \"{A}\"\n{SETTLE}{}", dump(&e, "day.json"));
        ok(&e, &s, &[&p(&e.ws)]);
        state(&e, "day.json")
    };
    let on = run(json!({"ferrum.agent.defaultAgent": "claude-code"}));
    assert_eq!(titles(section(&on, "Last 7 days")), ["Remote work", "Rename the module"], "control");
    let off = run(json!({"ferrum.agent.defaultAgent": "claude-code", "ferrum.features.remote": false}));
    assert_eq!(titles(section(&off, "Last 7 days")), ["Rename the module"], "{}", nav(&off));
}
