//! The IDE chat's pickers where they are clicked: the History tab lists the folder's past
//! chats IN the panel (search, By project / By day, rows with title and relative time,
//! virtualised), and the model / mode / option controls of the composer open a dropdown
//! anchored to the control. The command palette routes still open the Quick Pick.
//! Fixture index and session store under a temporary HOME; the fake agents only.

mod fake_program;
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
    let _ = fake_program::install(FAKE_CLAUDE, bin.join("claude"));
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
        .env("USERPROFILE", home(e)) // what Windows calls it
        .env_remove("CLAUDE_CONFIG_DIR")
        .env("CODEX_HOME", home(e).join(".codex"))
        .env("XDG_DATA_HOME", e.root.join("xdg"))
        .env("PATH", agent_env::test_path(&e.root.join("bin")));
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

fn ui_state(e: &Env) -> Value {
    let raw = std::fs::read_to_string(e.root.join("state/ui-state.json")).or_else(|_| std::fs::read_to_string(e.cfg.join("ui-state.json"))).unwrap_or_default();
    serde_json::from_str(&raw).unwrap_or(Value::Null)
}

#[test]
fn the_toggle_groups_by_day_and_back() {
    let e = env_claude();
    let s = format!("{OPEN_CLAUDE}{SHOWN}{SETTLE}{TAB}click-at /chat/historyTab/toggle/1/rect\n{SETTLE}{}", dump(&e, "day.json"));
    ok(&e, &s);
    let d = state(&e, "day.json");
    assert_eq!(headers(&d), ["Today", "Yesterday"]);
    assert_eq!(d["chat"]["historyTab"]["toggle"][1]["active"], true);
    // remembered like Agent Mode's grouping: on disk after the first toggle
    let ui = ui_state(&e);
    assert_eq!(ui["agentMode"]["historyGroupBy"], "day", "{ui}");
    // a new window starts grouped by day; the toggle goes back and is saved again
    let s = format!("{OPEN_CLAUDE}{SHOWN}{SETTLE}{TAB}{}click-at /chat/historyTab/toggle/0/rect\n{SETTLE}{}", dump(&e, "again.json"), dump(&e, "proj.json"));
    ok(&e, &s);
    assert_eq!(headers(&state(&e, "again.json")), ["Today", "Yesterday"], "the saved grouping is used");
    assert_eq!(headers(&state(&e, "proj.json")).len(), 1);
    assert_eq!(ui_state(&e)["agentMode"]["historyGroupBy"], "project");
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

/// The row of B (yesterday) is the second one; its context menu's Delete is the second entry.
const DELETE_B: &str = "rclick-at /chat/historyTab/rows/1/rect\nsettle\nkey down\nkey down\nkey enter\nwait-for 5000 /modal != null\nadvance 700\n";

fn index_has(e: &Env, id: &str) -> bool {
    let idx: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("state/chat-history.json")).unwrap()).unwrap();
    let hidden = idx["hidden"].as_array().map(|h| h.iter().any(|x| x.to_string().contains(id))).unwrap_or(false);
    !hidden && idx["entries"].as_array().unwrap().iter().any(|x| x["id"] == id)
}

#[test]
fn delete_from_the_row_menu_asks_first_and_cancel_keeps_the_row() {
    let e = env_claude();
    ok(&e, &format!("{OPEN_CLAUDE}{SHOWN}{SETTLE}{TAB}{DELETE_B}{}key escape\n{SETTLE}{}", dump(&e, "ask.json"), dump(&e, "kept.json")));
    let a = state(&e, "ask.json");
    assert_eq!(a["modal"]["message"], "Delete this chat from the history?", "{}", a["modal"]);
    assert_eq!(titles(&a).len(), 2, "nothing is removed before the answer");
    let k = state(&e, "kept.json");
    assert_eq!(k["modal"], Value::Null);
    assert_eq!(titles(&k), ["fix the parser", "write the docs"], "Cancel keeps the row");
    assert!(index_has(&e, B));
}

#[test]
fn delete_from_the_row_menu_removes_the_row_when_confirmed() {
    let e = env_claude();
    // the first button removes the chat from the list (the default is Cancel, the last)
    let s = format!("{OPEN_CLAUDE}{SHOWN}{SETTLE}{TAB}{DELETE_B}{}", dump(&e, "ask.json"));
    ok(&e, &s);
    let buttons = state(&e, "ask.json")["modal"]["buttons"].as_array().unwrap().len();
    let s = format!("{OPEN_CLAUDE}{SHOWN}{SETTLE}{TAB}{DELETE_B}{}key enter\n{SETTLE}{}", "key left\n".repeat(buttons - 1), dump(&e, "gone.json"));
    ok(&e, &s);
    let g = state(&e, "gone.json");
    assert_eq!(g["modal"], Value::Null);
    assert_eq!(titles(&g), ["fix the parser"], "the row is gone: {}", g["chat"]["historyTab"]);
    assert!(!index_has(&e, B), "and the index no longer lists it");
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

// ------------------------------------------------------------------ the dropdowns

fn submit(text: &str) -> String {
    format!("cmd workbench.action.chat.submit {{\"text\": \"{text}\"}}\n")
}

/// A chat with a session (the fake agent offers modes and a model).
fn env_fake() -> Env {
    env(true, "claude", json!([[{"text": "hello"}]]))
}

fn started() -> String {
    format!("{OPEN}{}{}settle\n", submit("hi"), turn_done(0))
}

fn chip(st: &Value, act: &str) -> usize {
    st["chat"]["composer"]["chips"].as_array().and_then(|c| c.iter().position(|x| x["act"] == act)).unwrap_or_else(|| panic!("no {act} chip: {}", st["chat"]["composer"]))
}

fn rect(v: &Value) -> [f64; 4] {
    [v[0].as_f64().unwrap(), v[1].as_f64().unwrap(), v[2].as_f64().unwrap(), v[3].as_f64().unwrap()]
}

/// The chip indices the composer has with a session: Attach, mode, model.
const MODE: usize = 1;

/// The fake agent also offers a reasoning-effort select.
fn effort(e: &Env) {
    let f = e.root.join("fake.json");
    let mut script: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
    script["effort_option"] = json!(true);
    std::fs::write(&f, script.to_string()).unwrap();
}
const MODEL: usize = 2;

fn plain_run(e: &Env, s: &str) {
    let (code, out) = run(e, s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
}

#[test]
fn the_model_control_opens_a_dropdown_right_above_it() {
    let e = env_fake();
    let s = format!("{}{}click-at /chat/composer/chips/{MODEL}/rect\nsettle\n{}type fas\nsettle\n{}", started(), dump(&e, "c.json"), dump(&e, "d.json"), dump(&e, "typed.json"));
    plain_run(&e, &s);
    let c = state(&e, "c.json");
    assert_eq!(chip(&c, "PickModel"), MODEL);
    let d = state(&e, "d.json");
    assert_eq!(d["quickInput"], Value::Null, "no Quick Pick");
    let dd = &d["dropdown"];
    assert!(dd.is_object(), "{d}");
    let (a, r) = (rect(&c["chat"]["composer"]["chips"][MODEL]["rect"]), rect(&dd["rect"]));
    assert!(r[1] + r[3] <= a[1] && a[1] - (r[1] + r[3]) <= 12.0, "directly above the control: popup {r:?} control {a:?}");
    // the model control sits at the right edge: the popup is shifted left to end 8 px inside the window
    let win_w = rect(&d["layout"]["status"])[2];
    assert!((r[0] + r[2] - (win_w - 8.0)).abs() < 0.5, "shifted left to stay inside: {r:?} window {win_w}");
    assert!(r[0] < a[0], "{r:?} {a:?}");
    assert_eq!(dd["input"]["placeholder"], "Select an option\u{2026}");
    let rows = dd["rows"].as_array().unwrap();
    let labels: Vec<&str> = rows.iter().map(|x| x["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["Default", "Fast"]);
    assert_eq!(rows[0]["checked"], true, "the current option is checked: {dd}");
    assert_eq!(rows[1]["checked"], false);
    assert_eq!(rows[1]["description"], "fast", "the Quick Pick's secondary text");
    // the filter field takes the typing
    let t = state(&e, "typed.json");
    assert_eq!(t["dropdown"]["input"]["text"], "fas", "{}", t["dropdown"]);
    assert_eq!(t["dropdown"]["count"], 1);
}

#[test]
fn choosing_a_model_applies_it_closes_the_popup_and_focuses_the_composer() {
    let e = env_fake();
    let s = format!(
        "{}click-at /chat/composer/chips/{MODEL}/rect\nsettle\n{}click-at /dropdown/rows/1/rect\nsettle\nwait-for 15000 /agent/conns/0/configOptions/0/current == \"fast\"\n{}",
        started(),
        dump(&e, "open.json"),
        dump(&e, "after.json")
    );
    plain_run(&e, &s);
    assert_eq!(state(&e, "open.json")["chat"]["composer"]["inputFocused"], false, "the composer input does not have the focus while the dropdown is open");
    let a = state(&e, "after.json");
    assert_eq!(a["chat"]["composer"]["inputFocused"], true, "the composer INPUT has the focus after the choice: {}", a["chat"]["composer"]);
    assert_eq!(a["dropdown"], Value::Null);
    assert_eq!(a["agent"]["conns"][0]["configOptions"][0]["current"], "fast");
    assert_eq!(a["agent"]["view"]["focus"], Value::Null, "the composer has the focus: {}", a["agent"]["view"]["focus"]);
    assert_eq!(a["focus"], "aux");
}

#[test]
fn typing_filters_enter_chooses_escape_changes_nothing() {
    let e = env_fake();
    let s = format!(
        "{}click-at /chat/composer/chips/{MODEL}/rect\nsettle\ntype fas\nsettle\n{}key escape\nsettle\n{}click-at /chat/composer/chips/{MODEL}/rect\nsettle\ntype fas\nkey enter\nwait-for 15000 /agent/conns/0/configOptions/0/current == \"fast\"\nsettle\n{}",
        started(),
        dump(&e, "filtered.json"),
        dump(&e, "esc.json"),
        dump(&e, "enter.json")
    );
    plain_run(&e, &s);
    let f = state(&e, "filtered.json");
    assert_eq!(f["dropdown"]["rows"].as_array().unwrap().len(), 1, "{}", f["dropdown"]);
    let esc = state(&e, "esc.json");
    assert_eq!(esc["dropdown"], Value::Null);
    assert_eq!(esc["chat"]["composer"]["inputFocused"], true, "Escape also returns to the composer input: {}", esc["chat"]["composer"]);
    assert_eq!(esc["agent"]["conns"][0]["configOptions"][0]["current"], "default", "Escape changes nothing");
    assert_eq!(state(&e, "enter.json")["dropdown"], Value::Null);
}

#[test]
fn the_mode_control_opens_its_own_dropdown_aligned_with_it() {
    let e = env_fake();
    // (with an effort control too, the mode control is far enough from the window's edge to align)
    effort(&e);
    let s = format!("{}click-at /chat/composer/chips/{MODE}/rect\nsettle\n{}", started(), dump(&e, "m.json"));
    plain_run(&e, &s);
    let m = state(&e, "m.json");
    assert_eq!(chip(&m, "PickMode"), MODE);
    assert_eq!(m["quickInput"], Value::Null);
    let dd = &m["dropdown"];
    let (a, r) = (rect(&m["chat"]["composer"]["chips"][MODE]["rect"]), rect(&dd["rect"]));
    assert!(r[1] + r[3] <= a[1] && a[1] - (r[1] + r[3]) <= 12.0, "{r:?} {a:?}");
    assert!((r[0] - a[0]).abs() < 0.5, "left edges aligned: {r:?} {a:?}");
    let labels: Vec<&str> = dd["rows"].as_array().unwrap().iter().map(|x| x["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["Manual", "Accept edits", "Plan", "Auto"]);
    let checked: Vec<&str> = dd["rows"].as_array().unwrap().iter().filter(|x| x["checked"] == true).map(|x| x["id"].as_str().unwrap()).collect();
    assert_eq!(checked, [m["agent"]["conns"][0]["mode"].as_str().unwrap()], "exactly the current mode is checked: {dd}");
    assert!(dd["rows"][0]["description"].as_str().unwrap().len() > 3, "the mode's one-line description: {dd}");
}

#[test]
fn in_a_short_window_the_popup_stays_inside_it() {
    let e = env_fake();
    let s = format!("{}resize 1100 320\nsettle\nwait 200\nsettle\n{OPEN_MODEL}{}", started(), dump(&e, "s.json"));
    plain_run(&e, &s);
    let d = state(&e, "s.json");
    let r = rect(&d["dropdown"]["rect"]);
    assert!(r[0] >= 0.0 && r[1] >= 0.0 && r[0] + r[2] <= 1100.5 && r[1] + r[3] <= 320.5, "inside 1100x320: {r:?}");
}

#[test]
fn in_a_narrow_window_no_chip_reaches_under_send_and_the_one_left_opens_its_dropdown() {
    // 420 x 300: the panel is ~140 px wide. The chips used to be laid out wider than the room
    // (the model chip painted under Send), and the empty group's welcome rows, wider than the
    // empty group itself, took the clicks over the composer.
    let e = env_fake();
    let s = format!("{}resize 420 300\nsettle\nwait 200\nsettle\n{}", started(), dump(&e, "pre.json"));
    plain_run(&e, &s);
    let c = state(&e, "pre.json");
    let comp = &c["chat"]["composer"];
    let send = rect(&comp["send"]["rect"]);
    let chips = comp["chips"].as_array().unwrap();
    assert!(chips.len() >= 2, "Attach and one control are left: {comp}");
    for ch in chips.iter().filter(|x| x["act"] != "Attach") {
        let r = rect(&ch["rect"]);
        assert!(r[0] + r[2] <= send[0] + 0.5, "{} chip {r:?} is under Send {send:?}", ch["act"]);
    }
    let last = chips.len() - 1;
    let s = format!("{}resize 420 300\nsettle\nwait 200\nsettle\nclick-at /chat/composer/chips/{last}/rect\nsettle\n{}", started(), dump(&e, "post.json"));
    plain_run(&e, &s);
    let d = state(&e, "post.json");
    assert!(d["dropdown"].is_object(), "the click reached the chat and opened the dropdown: {}", d["chat"]["composer"]);
    let r = rect(&d["dropdown"]["rect"]);
    assert!(r[0] >= 0.0 && r[1] >= 0.0 && r[0] + r[2] <= 420.5 && r[1] + r[3] <= 300.5, "inside 420x300: {r:?}");
}

#[test]
fn a_chat_of_an_agent_without_a_history_is_not_reopened_with_a_notice() {
    // The folder remembers the chat it had open. For an agent that cannot continue a past chat
    // (a custom ACP agent) the reopening used to raise "Only Claude Code and Codex chats can be
    // continued from the history." as a toast on every start, over the composer in a narrow window.
    let e = env_fake();
    plain_run(&e, &started());
    let s = format!("{OPEN}settle\nwait 300\nsettle\n{}", dump(&e, "again.json"));
    plain_run(&e, &s);
    let a = state(&e, "again.json");
    assert_eq!(a["toasts"], json!([]), "no toast: {}", a["toasts"]);
}

#[test]
fn the_palette_routes_still_open_the_quick_pick() {
    let e = env_fake();
    let s = format!("{}cmd workbench.action.chat.selectModel\nwait-for 5000 /quickInput != null\n{}key escape\ncmd workbench.action.chat.selectMode\nwait-for 5000 /quickInput != null\n{}", started(), dump(&e, "model.json"), dump(&e, "mode.json"));
    plain_run(&e, &s);
    for n in ["model.json", "mode.json"] {
        let d = state(&e, n);
        assert!(d["quickInput"] != Value::Null, "{n}");
        assert_eq!(d["dropdown"], Value::Null);
    }
}

/// The palette entry for the effort option opens its Quick Pick (nothing without the option).
#[test]
fn the_palette_entry_for_effort_opens_its_quick_pick_only_with_the_option() {
    let e = env_fake();
    effort(&e);
    let s = format!("{}cmd workbench.action.chat.selectEffort\nwait-for 5000 /quickInput != null\n{}", started(), dump(&e, "eff.json"));
    plain_run(&e, &s);
    let d = state(&e, "eff.json");
    assert!(d["quickInput"] != Value::Null);
    assert_eq!(d["dropdown"], Value::Null);
    assert_eq!(d["quickInput"]["items"], json!(["Low", "Medium", "High"]), "the effort values");
    let e2 = env_fake();
    let s = format!("{}cmd workbench.action.chat.selectEffort\nsettle\n{}", started(), dump(&e2, "none.json"));
    plain_run(&e2, &s);
    assert_eq!(state(&e2, "none.json")["quickInput"], Value::Null, "no effort option: nothing opens");
}

#[test]
fn an_effort_option_the_agent_offers_gets_the_same_dropdown() {
    let e = env_fake();
    effort(&e);
    let s = format!("{}{}click-at /chat/composer/chips/2/rect\nsettle\n{}click-at /dropdown/rows/2/rect\nwait-for 15000 /agent/conns/0/configOptions/0/current == \"high\"\nsettle\n{}", started(), dump(&e, "pre.json"), dump(&e, "open.json"), dump(&e, "done.json"));
    plain_run(&e, &s);
    let pre = state(&e, "pre.json");
    assert_eq!(pre["chat"]["composer"]["chips"][2]["act"], "PickOption(\"effort\")", "{}", pre["chat"]["composer"]["chips"]);
    let o = state(&e, "open.json");
    assert_eq!(o["quickInput"], Value::Null);
    let labels: Vec<&str> = o["dropdown"]["rows"].as_array().unwrap().iter().map(|x| x["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["Low", "Medium", "High"]);
    assert_eq!(o["dropdown"]["rows"][1]["checked"], true);
    assert_eq!(state(&e, "done.json")["dropdown"], Value::Null);
}

/// The effort control sits between the mode and the model (the composer's order), and its
/// dropdown opens right above it, not as the top Quick Pick.
#[test]
fn the_effort_control_sits_between_mode_and_model_and_its_dropdown_is_anchored_at_it() {
    let e = env_fake();
    effort(&e);
    let s = format!("{}{}click-at /chat/composer/chips/2/rect\nsettle\n{}", started(), dump(&e, "pre.json"), dump(&e, "open.json"));
    plain_run(&e, &s);
    let pre = state(&e, "pre.json");
    let chips = pre["chat"]["composer"]["chips"].as_array().unwrap();
    let acts: Vec<&str> = chips.iter().map(|c| c["act"].as_str().unwrap()).collect();
    let (mode, eff, model) = (acts.iter().position(|a| *a == "PickMode").unwrap(), acts.iter().position(|a| *a == "PickOption(\"effort\")").unwrap(), acts.iter().position(|a| *a == "PickModel").unwrap());
    assert!(mode < eff && eff < model, "mode, effort, model: {acts:?}");
    let o = state(&e, "open.json");
    assert_eq!(o["quickInput"], Value::Null, "no Quick Pick");
    let (a, r) = (rect(&pre["chat"]["composer"]["chips"][eff]["rect"]), rect(&o["dropdown"]["rect"]));
    assert!(r[1] + r[3] <= a[1] && a[1] - (r[1] + r[3]) <= 12.0, "directly above the control: popup {r:?} control {a:?}");
}

/// The remembered effort of the agent (`ferrum.agent.agents.<id>.effort`) is applied to a new
/// chat like the remembered model, only when the session lists that level.
#[test]
fn a_remembered_effort_is_applied_to_a_new_chat_when_the_session_lists_it() {
    for (level, want) in [("high", "high"), ("ultra", "medium")] {
        let e = agent_env::env_with(true, "claude", json!([[{"text": "hello"}]]), json!({ "ferrum.agent.agents.fake.effort": level }));
        effort(&e);
        let s = format!("{OPEN}{}{}settle\nwait 300\nsettle\n{}", submit("hi"), turn_done(0), dump(&e, "done.json"));
        plain_run(&e, &s);
        let d = state(&e, "done.json");
        let cur = d["agent"]["conns"][0]["configOptions"][0]["current"].clone();
        assert_eq!(cur, want, "remembered {level}: {}", d["agent"]["conns"][0]["configOptions"]);
    }
}

// ---- the dropdown's scrolling, lifecycle and overlay rules ----

/// The fake agent offers fourteen models (more than the dropdown shows at once).
fn many_models(e: &Env) {
    let f = e.root.join("fake.json");
    let mut script: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
    script["many_models"] = json!(true);
    std::fs::write(&f, script.to_string()).unwrap();
}

const OPEN_MODEL: &str = "click-at /chat/composer/chips/2/rect\nsettle\n";

#[test]
fn the_wheel_scrolls_a_long_list_to_its_last_row_and_it_stays_there() {
    let e = env_fake();
    many_models(&e);
    let wheel = "scroll-at /dropdown/rows/0/rect 1\nsettle\n".repeat(9);
    let s = format!("{}{OPEN_MODEL}{}{wheel}{}wait 200\nsettle\n{}", started(), dump(&e, "top.json"), dump(&e, "end.json"), dump(&e, "later.json"));
    plain_run(&e, &s);
    let t = state(&e, "top.json");
    assert_eq!(t["dropdown"]["count"], 14);
    assert_eq!(t["dropdown"]["scroll"], 0);
    let vis = t["dropdown"]["visible"].as_u64().unwrap();
    assert!(vis < 14, "a long list shows a window of it: {}", t["dropdown"]);
    for n in ["end.json", "later.json"] {
        let d = state(&e, n);
        assert_eq!(d["dropdown"]["scroll"].as_u64().unwrap(), 14 - vis, "{n}: scrolled to the end and not snapped back: {}", d["dropdown"]);
        let rows = d["dropdown"]["rows"].as_array().unwrap();
        assert_eq!(rows.last().unwrap()["label"], "Model 14", "{n}: the last row is reachable");
    }
}

/// A list that overflows has a thin scrollbar thumb that follows the scroll position and can be
/// dragged; a list that fits has none.
#[test]
fn an_overflowing_list_has_a_scrollbar_thumb_that_follows_and_drags() {
    let e = env_fake();
    many_models(&e);
    let wheel = "scroll-at /dropdown/rows/0/rect 1\nsettle\n".repeat(3);
    let s = format!("{}{OPEN_MODEL}{}{wheel}{}", started(), dump(&e, "top.json"), dump(&e, "mid.json"));
    plain_run(&e, &s);
    let top = state(&e, "top.json");
    let bar = &top["dropdown"]["scrollbar"];
    assert!(bar.is_object(), "14 models overflow: a scrollbar: {}", top["dropdown"]);
    let (track, thumb) = (rect(&bar["track"]), rect(&bar["thumb"]));
    assert!(thumb[3] < track[3] && thumb[3] > 0.0, "the thumb is a part of the track: {track:?} {thumb:?}");
    assert!((thumb[1] - track[1]).abs() < 0.5, "at the top: {track:?} {thumb:?}");
    assert!(thumb[0] >= track[0] && thumb[0] + thumb[2] <= track[0] + track[2] + 0.5, "thin, inside the track");
    let mid = rect(&state(&e, "mid.json")["dropdown"]["scrollbar"]["thumb"]);
    assert!(mid[1] > thumb[1] + 1.0, "the thumb follows the wheel: {thumb:?} -> {mid:?}");
    // dragging the thumb to the bottom of the track scrolls to the end
    let (x, y) = (thumb[0] + thumb[2] * 0.5, thumb[1] + thumb[3] * 0.5);
    let to = track[1] + track[3] + 40.0;
    let drag = format!("{}{OPEN_MODEL}drag {x} {y} {x} {to}\nsettle\n{}", started(), dump(&e, "dragged.json"));
    plain_run(&e, &drag);
    let d = state(&e, "dragged.json");
    let vis = d["dropdown"]["visible"].as_u64().unwrap();
    assert_eq!(d["dropdown"]["scroll"].as_u64().unwrap(), 14 - vis, "dragged to the end: {}", d["dropdown"]);
    // a list that fits has none
    let e2 = env_fake();
    plain_run(&e2, &format!("{}{OPEN_MODEL}{}", started(), dump(&e2, "few.json")));
    let few = state(&e2, "few.json");
    assert!(few["dropdown"]["scrollbar"].is_null(), "no scrollbar when everything fits: {}", few["dropdown"]);
}

#[test]
fn in_a_short_window_the_wheel_still_reaches_the_last_row() {
    let e = env_fake();
    many_models(&e);
    let wheel = "scroll-at /dropdown/rows/0/rect 1\nsettle\n".repeat(14);
    let s = format!("{}resize 1100 300\nsettle\nwait 200\nsettle\n{OPEN_MODEL}{}{wheel}{}", started(), dump(&e, "top.json"), dump(&e, "end.json"));
    plain_run(&e, &s);
    let t = state(&e, "top.json");
    let vis = t["dropdown"]["visible"].as_u64().unwrap();
    assert!(vis < 8, "fewer than eight rows fit under a 300 px window: {}", t["dropdown"]);
    let d = state(&e, "end.json");
    assert_eq!(d["dropdown"]["scroll"].as_u64().unwrap(), 14 - vis, "{}", d["dropdown"]);
    let rows = d["dropdown"]["rows"].as_array().unwrap();
    assert_eq!(rows.last().unwrap()["label"], "Model 14");
    let r = rect(&rows.last().unwrap()["rect"]);
    assert!(r[1] + r[3] <= 300.5, "the last row is inside the window: {r:?}");
}

#[test]
fn page_keys_move_by_a_page_and_home_end_need_an_empty_filter() {
    let e = env_fake();
    many_models(&e);
    let s = format!(
        "{}{OPEN_MODEL}key pagedown\nsettle\n{}key end\nsettle\n{}key home\ntype 1\nkey end\nsettle\n{}",
        started(),
        dump(&e, "pd.json"),
        dump(&e, "end.json"),
        dump(&e, "filtered.json")
    );
    plain_run(&e, &s);
    let pd = state(&e, "pd.json");
    assert!(pd["dropdown"]["selected"].as_u64().unwrap() >= 7, "PageDown moves a page: {}", pd["dropdown"]);
    assert_eq!(state(&e, "end.json")["dropdown"]["selected"], 13, "End goes to the last row");
    let f = state(&e, "filtered.json");
    assert_eq!(f["dropdown"]["input"]["text"], "1", "with a filter, Home and End edit the filter: {}", f["dropdown"]);
    assert_eq!(f["dropdown"]["selected"], 0);
}

#[test]
fn a_resize_moves_the_dropdown_with_its_control() {
    let e = env_fake();
    let s = format!("{}{OPEN_MODEL}{}resize 900 520\nsettle\nwait 200\nsettle\n{}", started(), dump(&e, "a.json"), dump(&e, "b.json"));
    plain_run(&e, &s);
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert!(b["dropdown"].is_object(), "still open and following its control: {b}");
    let (ca, cb) = (rect(&a["chat"]["composer"]["chips"][MODEL]["rect"]), rect(&b["chat"]["composer"]["chips"][MODEL]["rect"]));
    assert!(ca != cb, "the control moved with the window: {ca:?} {cb:?}");
    let r = rect(&b["dropdown"]["rect"]);
    assert!(r[1] + r[3] <= cb[1] && cb[1] - (r[1] + r[3]) <= 12.0, "directly above the control at its new place: popup {r:?} control {cb:?}");
    assert!(r[0] >= 0.0 && r[0] + r[2] <= 900.5, "{r:?}");
}

/// Two agents that can start a chat: `fake` and `fakeb`.
fn env_two() -> Env {
    let e = env_fake();
    let mut st: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    let mut b = st["ferrum.agent.customAgents"][0].clone();
    b["id"] = json!("fakeb");
    b["name"] = json!("Fake B");
    st["ferrum.agent.customAgents"].as_array_mut().unwrap().push(b);
    std::fs::write(e.cfg.join("settings.json"), st.to_string()).unwrap();
    e
}

const TWO_READY: &str = "wait-for 60000 /agent/availKind/fakeb == \"ready\"\n";

#[test]
fn new_chat_with_an_agent_argument_starts_that_agents_chat() {
    let e = env_two();
    let s = format!("{OPEN}{TWO_READY}cmd workbench.action.chat.newChat {{\"agent\": \"fakeb\"}}\nsettle\n{}", dump(&e, "n.json"));
    plain_run(&e, &s);
    let n = state(&e, "n.json");
    assert_eq!(n["chat"]["agent"], "fakeb", "{}", n["chat"]);
    assert!(n["chat"]["composer"]["placeholder"].as_str().is_some_and(|t| t.contains("Fake B")), "{}", n["chat"]["composer"]);
}

#[test]
#[cfg(unix)]
fn new_chat_with_the_terminal_id_starts_a_terminal_chat() {
    let e = env_two();
    let s = format!("{OPEN}{TWO_READY}cmd workbench.action.chat.newChat {{\"agent\": \"term:_shell\"}}\nsettle\n{}", dump(&e, "n.json"));
    plain_run(&e, &s);
    let n = state(&e, "n.json");
    let chats = n["agent"]["terminal"]["chats"].as_array().unwrap_or_else(|| panic!("{}", n["agent"]["terminal"]));
    assert_eq!(chats.len(), 1, "{chats:?}");
    assert_eq!(chats[0]["agent"], "term:_shell");
}

#[test]
fn new_chat_with_an_agent_that_is_not_ready_shows_its_step_and_keeps_the_selection() {
    let e = env_two();
    let s = format!("{}{TWO_READY}{}cmd workbench.action.chat.newChat {{\"agent\": \"codex\"}}\nsettle\nwait 200\nsettle\n{}", started(), dump(&e, "a.json"), dump(&e, "b.json"));
    plain_run(&e, &s);
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert!(b["agent"]["availKind"]["codex"] != "ready", "the test needs Codex not ready: {}", b["agent"]["availKind"]);
    assert_eq!(b["agent"]["welcome"]["forced"], true, "{}", b["agent"]["welcome"]);
    assert_eq!(b["agent"]["welcome"]["agent"], "codex", "{}", b["agent"]["welcome"]);
    assert_eq!(b["agent"]["selected"], a["agent"]["selected"], "the selection stays");
    assert_eq!(b["agent"]["conns"][0]["session"], a["agent"]["conns"][0]["session"], "the current chat is not ended");
}

#[test]
fn new_chat_with_an_unknown_id_starts_nothing() {
    let e = env_two();
    let s = format!("{}{TWO_READY}{TAB}{}cmd workbench.action.chat.newChat {{\"agent\": \"no-such-agent\"}}\nsettle\nwait 200\nsettle\n{}", started(), dump(&e, "a.json"), dump(&e, "b.json"));
    plain_run(&e, &s);
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(a["agent"]["conns"][0]["session"], b["agent"]["conns"][0]["session"], "the chat on screen is still the same: {}", b["agent"]["conns"]);
    assert_eq!(b["chat"]["choosing"], Value::Null, "{}", b["chat"]);
    assert_eq!(b["agent"]["selected"], a["agent"]["selected"], "the selection stays");
    assert!(b["chat"]["historyTab"] != Value::Null, "an open History tab stays open: {}", b["chat"]);
    assert_eq!(b["agent"]["welcome"]["forced"], false, "no setup step for an agent nobody knows: {}", b["agent"]["welcome"]);
    assert_eq!(b["agent"]["terminal"]["chats"].as_array().map(Vec::len), Some(0));
}

#[test]
fn another_chat_by_command_closes_the_dropdown_and_applies_nothing() {
    let e = env_fake();
    let s = format!("{}{OPEN_MODEL}cmd workbench.action.chat.newChat {{\"agent\": \"fake\"}}\nsettle\nwait 200\nsettle\n{}", started(), dump(&e, "n.json"));
    plain_run(&e, &s);
    let n = state(&e, "n.json");
    assert_eq!(n["dropdown"], Value::Null, "{n}");
    assert!(n["agent"]["conns"][0]["configOptions"][0]["current"] != "fast");
}

#[test]
fn switching_the_agent_off_closes_the_dropdown_and_forgets_the_history_tab() {
    let e = env_fake();
    let off = "cmd ferrum.features.disable {\"id\": \"agents\"}\nsettle\n";
    let on = "cmd ferrum.features.enable {\"id\": \"agents\"}\nsettle\n";
    // 1: the dropdown open when Agents go off
    let s = format!("{}{OPEN_MODEL}{off}{}", started(), dump(&e, "off.json"));
    plain_run(&e, &s);
    let o = state(&e, "off.json");
    assert_eq!(o["dropdown"], Value::Null, "{o}");
    // 2: the History tab open when Agents go off, then on again: the chat opens on its Chat tab
    let e = env_fake();
    let s = format!("{}{TAB}{off}{}{on}{OPEN}settle\n{}", started(), dump(&e, "off.json"), dump(&e, "on.json"));
    plain_run(&e, &s);
    assert_eq!(state(&e, "off.json")["dropdown"], Value::Null);
    let n = state(&e, "on.json");
    assert_eq!(n["chat"]["historyTab"], Value::Null, "no History tab after switching Agents back on: {}", n["chat"]);
    assert_eq!(n["chat"]["header"]["tabs"][0]["active"], true, "{}", n["chat"]["header"]);
}

#[test]
fn a_palette_command_while_the_dropdown_is_open_cancels_it() {
    let e = env_fake();
    let s = format!("{}{OPEN_MODEL}cmd workbench.action.chat.selectMode\nwait-for 5000 /quickInput != null\nsettle\n{}", started(), dump(&e, "q.json"));
    plain_run(&e, &s);
    let q = state(&e, "q.json");
    assert_eq!(q["dropdown"], Value::Null, "the Quick Pick took over: {q}");
    assert!(q["quickInput"] != Value::Null);
}

#[test]
fn a_click_outside_closes_and_acts_on_what_is_underneath_but_not_on_its_own_anchor() {
    let e = env_fake();
    // underneath: the chat's History tab
    let s = format!("{}{OPEN_MODEL}click-at /chat/header/tabs/2/rect\nsettle\nwait 200\nsettle\n{}", started(), dump(&e, "under.json"));
    plain_run(&e, &s);
    let u = state(&e, "under.json");
    assert_eq!(u["dropdown"], Value::Null);
    assert_eq!(u["chat"]["header"]["tabs"][2]["active"], true, "the click reached the History tab: {}", u["chat"]["header"]);
    assert_eq!(u["agent"]["conns"][0]["configOptions"][0]["current"], "default", "nothing was chosen");
    // on the anchor: closes, does not reopen
    let s = format!("{}{OPEN_MODEL}{OPEN_MODEL}{}", started(), dump(&e, "anchor.json"));
    plain_run(&e, &s);
    assert_eq!(state(&e, "anchor.json")["dropdown"], Value::Null, "the second click on the control closes it");
}

#[test]
fn the_wheel_and_the_mouse_outside_are_swallowed() {
    let e = env_fake();
    let s = format!("{}{OPEN_MODEL}scroll 40 200 3\nsettle\nmove 40 200\nsettle\n{}", started(), dump(&e, "w.json"));
    plain_run(&e, &s);
    let w = state(&e, "w.json");
    assert!(w["dropdown"].is_object(), "a wheel or a move outside does not close it: {w}");
    assert_eq!(w["dropdown"]["scroll"], 0);
}

#[test]
fn agent_modes_composer_has_the_same_dropdowns() {
    let e = env_fake();
    let s = format!(
        "{}click-at /chat/composer/chips/{MODEL}/rect\nsettle\n{}click-at /dropdown/rows/1/rect\nsettle\nwait-for 15000 /agent/conns/0/configOptions/0/current == \"fast\"\n{}",
        started(),
        dump(&e, "open.json"),
        dump(&e, "done.json")
    );
    let (code, out) = run(&e, &s, &["--agent", &p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let o = state(&e, "open.json");
    assert_eq!(o["mode"], "agent", "{}", o["mode"]);
    assert_eq!(o["quickInput"], Value::Null, "no Quick Pick");
    let dd = &o["dropdown"];
    assert!(dd.is_object(), "{o}");
    let labels: Vec<&str> = dd["rows"].as_array().unwrap().iter().map(|x| x["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["Default", "Fast"]);
    let (a, r) = (rect(&o["chat"]["composer"]["chips"][MODEL]["rect"]), rect(&dd["rect"]));
    assert!(r[1] + r[3] <= a[1] && a[1] - (r[1] + r[3]) <= 12.0, "directly above the control: {r:?} {a:?}");
    let d = state(&e, "done.json");
    assert_eq!(d["dropdown"], Value::Null);
    assert_eq!(d["agent"]["conns"][0]["configOptions"][0]["current"], "fast");
    assert_eq!(d["chat"]["composer"]["inputFocused"], true);
}

fn focus_of(st: &Value) -> Value {
    st["agent"]["view"]["focus"].clone()
}

fn selected_title(st: &Value) -> Option<String> {
    st["chat"]["historyTab"]["rows"].as_array()?.iter().find(|r| r["selected"] == true).map(|r| r["title"].as_str().unwrap_or("").to_string())
}

#[test]
fn tab_and_shift_tab_move_between_the_search_field_the_list_and_the_header_buttons() {
    let e = env_claude();
    let mut s = format!("{OPEN_CLAUDE}{SHOWN}{SETTLE}{TAB}{}", dump(&e, "z0.json"));
    for i in 1..=7 {
        s += &format!("key tab\nsettle\n{}", dump(&e, &format!("z{i}.json")));
    }
    s += &format!("key shift+tab\nsettle\n{}", dump(&e, "back.json"));
    ok(&e, &s);
    let z = |i: usize| state(&e, &format!("z{i}.json"));
    assert_eq!(z(0)["chat"]["historyTab"]["zone"], "search");
    assert_eq!(z(1)["chat"]["historyTab"]["zone"], "list", "Tab: search field to the list: {}", z(1)["chat"]["historyTab"]["zone"]);
    assert_eq!(z(1)["chat"]["historyTab"]["search"]["focused"], false);
    assert_eq!(focus_of(&z(1)), Value::Null);
    // then the header buttons, in their order
    for (i, act) in ["ChatTab", "ReviewTab", "History", "NewChat", "More"].iter().enumerate() {
        assert_eq!(focus_of(&z(i + 2)), *act, "Tab {}: {}", i + 2, focus_of(&z(i + 2)));
    }
    // and round to the search field
    assert_eq!(focus_of(&z(7)), Value::Null);
    assert_eq!(z(7)["chat"]["historyTab"]["zone"], "search");
    assert_eq!(z(7)["chat"]["historyTab"]["search"]["focused"], true);
    // Shift+Tab goes back: from the search field to the last header button
    assert_eq!(focus_of(&state(&e, "back.json")), "More");
}

#[test]
fn enter_on_a_focused_header_button_activates_that_button() {
    let e = env_claude();
    // Tab, Tab: the first header button (the Chat tab); Enter: back to the chat
    let s = format!("{OPEN_CLAUDE}{SHOWN}{SETTLE}{TAB}key tab\nkey tab\nsettle\n{}key enter\nsettle\n{}", dump(&e, "f.json"), dump(&e, "after.json"));
    ok(&e, &s);
    assert_eq!(focus_of(&state(&e, "f.json")), "ChatTab");
    let a = state(&e, "after.json");
    assert_eq!(a["chat"]["historyTab"], Value::Null, "Enter on the Chat tab button left the History tab: {}", a["chat"]);
    assert_eq!(a["chat"]["header"]["tabs"][0]["active"], true);
}

#[test]
fn home_and_end_go_to_the_list_only_when_the_filter_is_empty_or_the_list_has_the_focus() {
    let e = env_claude();
    // with a filter typed, End edits the field (the cursor), the selected row stays
    let s = format!(
        "{OPEN_CLAUDE}{SHOWN}{SETTLE}{TAB}{}key end\nsettle\n{}type e\nsettle\n{}key end\nsettle\n{}key tab\nkey end\nsettle\n{}key home\nsettle\n{}",
        dump(&e, "empty.json"),
        dump(&e, "end.json"),
        dump(&e, "typed.json"),
        dump(&e, "typed-end.json"),
        dump(&e, "list-end.json"),
        dump(&e, "list-home.json"),
    );
    ok(&e, &s);
    assert_eq!(selected_title(&state(&e, "empty.json")).as_deref(), Some("fix the parser"));
    assert_eq!(selected_title(&state(&e, "end.json")).as_deref(), Some("write the docs"), "empty filter: End goes to the last row");
    let t = state(&e, "typed.json");
    assert_eq!(t["chat"]["historyTab"]["search"]["text"], "e");
    assert_eq!(titles(&t).len(), 2);
    let sel = selected_title(&t);
    let te = state(&e, "typed-end.json");
    assert_eq!(selected_title(&te), sel, "with a filter in the field, End is the field's: {}", te["chat"]["historyTab"]["rows"]);
    assert_eq!(selected_title(&state(&e, "list-end.json")).as_deref(), Some("write the docs"), "the list has the focus: End goes to the last row");
    assert_eq!(selected_title(&state(&e, "list-home.json")).as_deref(), Some("fix the parser"));
}

const C: &str = "44444444-4444-4444-8444-444444444444"; // a chat without a title

/// Rename of row `n` from its context menu (Rename is the first entry).
fn rename_row(n: usize) -> String {
    format!("rclick-at /chat/historyTab/rows/{n}/rect\nsettle\nkey down\nkey enter\nsettle\n")
}

fn stored(e: &Env) -> String {
    std::fs::read_to_string(e.root.join("state/chat-history.json")).unwrap()
}

#[test]
fn rename_from_the_row_menu_edits_the_title_in_its_row() {
    let e = env_claude();
    let s = format!(
        "{OPEN_CLAUDE}{SHOWN}{SETTLE}{TAB}{}{}type Better docs\nkey enter\nsettle\n{}",
        rename_row(1),
        dump(&e, "edit.json"),
        dump(&e, "done.json")
    );
    ok(&e, &s);
    let ed = state(&e, "edit.json");
    let r = &ed["chat"]["historyTab"]["rename"];
    assert_eq!(r["text"], "write the docs", "prefilled with the real title: {r}");
    assert_eq!(r["id"], B);
    assert_eq!(ed["quickInput"], Value::Null, "no prompt at the top of the window");
    // the field is inside the row
    let (rr, row) = (rect(&r["rect"]), rect(&ed["chat"]["historyTab"]["rows"][1]["rect"]));
    assert!(rr[1] >= row[1] && rr[1] + rr[3] <= row[1] + row[3] + 0.5 && rr[0] >= row[0], "{rr:?} in {row:?}");
    let d = state(&e, "done.json");
    assert_eq!(d["chat"]["historyTab"]["rename"], Value::Null);
    assert_eq!(titles(&d), ["fix the parser", "Better docs"], "the title changed in the list");
    assert!(stored(&e).contains("Better docs"), "and in the store: {}", stored(&e));
}

#[test]
fn escape_and_a_click_elsewhere_cancel_the_rename() {
    let e = env_claude();
    let s = format!(
        "{OPEN_CLAUDE}{SHOWN}{SETTLE}{TAB}{}type Nope\nsettle\n{}key escape\nsettle\n{}{}type Nope\nclick-at /chat/historyTab/rows/0/rect\nsettle\n{}",
        rename_row(1),
        dump(&e, "typed.json"),
        dump(&e, "esc.json"),
        rename_row(1),
        dump(&e, "click.json")
    );
    ok(&e, &s);
    assert_eq!(state(&e, "typed.json")["chat"]["historyTab"]["rename"]["text"], "Nope", "the edit was open and took the typing");
    for n in ["esc.json", "click.json"] {
        let d = state(&e, n);
        assert_eq!(d["chat"]["historyTab"]["rename"], Value::Null, "{n}");
        assert_eq!(titles(&d), ["fix the parser", "write the docs"], "{n}: nothing renamed");
        assert!(!stored(&e).contains("Nope"));
    }
    // Escape cancelled the edit only: the tab is still there
    assert!(state(&e, "esc.json")["chat"]["historyTab"].is_object());
    // and the click did not open the row it hit
    assert!(state(&e, "click.json")["chat"]["historyTab"].is_object(), "the click only ended the edit");
}

/// While a title is being renamed, the edit field is the only thing that looks focused: not
/// the search field, not a row outline.
#[test]
fn while_renaming_only_the_edit_field_shows_focus() {
    let e = env_claude();
    let s = format!("{OPEN_CLAUDE}{SHOWN}{SETTLE}{TAB}{}{}key escape\nsettle\n{}", rename_row(1), dump(&e, "edit.json"), dump(&e, "after.json"));
    ok(&e, &s);
    let b = &state(&e, "edit.json")["chat"]["historyTab"]["focusBoxes"];
    assert_eq!(b["rename"], true);
    assert_eq!(b["search"], false, "the search field is not focused while renaming: {b}");
    assert_eq!(b["rowOutlines"], 0, "no row outline while renaming: {b}");
    let a = &state(&e, "after.json")["chat"]["historyTab"]["focusBoxes"];
    assert_eq!(a["rename"], false);
}

#[test]
fn an_untitled_chat_renames_from_an_empty_field_never_from_the_placeholder_text() {
    let e = env_claude();
    let ws = p(&e.ws);
    write_index(&e, vec![entry(&ws, A, "Fix the parser", 60), entry(&ws, C, "", 120)]);
    // (the list's order: newest first, so the untitled chat is the second row)
    let s = format!("{OPEN_CLAUDE}{SHOWN}{SETTLE}{TAB}{}{}key enter\nsettle\n{}", rename_row(1), dump(&e, "edit.json"), dump(&e, "empty.json"));
    ok(&e, &s);
    let ed = state(&e, "edit.json");
    assert_eq!(titles(&ed)[1], "(untitled chat)", "{:?}", titles(&ed));
    assert_eq!(ed["chat"]["historyTab"]["rename"]["text"], "", "an empty field, not the placeholder text: {}", ed["chat"]["historyTab"]["rename"]);
    // saving it empty leaves it untitled
    assert_eq!(titles(&state(&e, "empty.json"))[1], "(untitled chat)");
    assert!(!stored(&e).contains("(untitled chat)"), "{}", stored(&e));
    // a real title sticks
    let s = format!("{OPEN_CLAUDE}{SHOWN}{SETTLE}{TAB}{}type Named now\nkey enter\nsettle\n{}", rename_row(1), dump(&e, "named.json"));
    ok(&e, &s);
    assert_eq!(titles(&state(&e, "named.json"))[1], "Named now");
}

#[test]
fn the_palette_route_of_rename_keeps_its_prompt() {
    let e = env_claude();
    let s = format!("{OPEN_CLAUDE}{SHOWN}{SETTLE}cmd workbench.action.chat.renameChat\nwait-for 15000 /quickInput != null\n{}", dump(&e, "q.json"));
    ok(&e, &s);
    assert!(state(&e, "q.json")["quickInput"] != Value::Null);
}

#[test]
fn switching_the_folder_closes_the_history_tab_and_the_next_one_lists_the_new_folder() {
    let e = env_claude();
    let ws2 = e.root.join("ws2");
    std::fs::create_dir_all(&ws2).unwrap();
    record_trust(&e, &ws2, true);
    let s = format!(
        "{OPEN_CLAUDE}{SHOWN}{SETTLE}{TAB}{}cmd workbench.action.files.openFolder\nwait-for 5000 /dialog/open == true\ndialog pick {}\nwait-for 15000 /workspace == {}\nsettle\nwait 300\nsettle\n{}{OPEN_CLAUDE}{SETTLE}{TAB}{}",
        dump(&e, "before.json"),
        p(&ws2),
        serde_json::to_string(&p(&ws2)).unwrap(),
        dump(&e, "after.json"),
        dump(&e, "again.json")
    );
    ok(&e, &s);
    assert_eq!(titles(&state(&e, "before.json")).len(), 2);
    let a = state(&e, "after.json");
    assert_eq!(a["chat"]["historyTab"], Value::Null, "the tab of the old folder is closed: {}", a["chat"]);
    let g = state(&e, "again.json");
    assert!(titles(&g).is_empty(), "the old folder's chats are not listed under the new one: {:?}", titles(&g));
}

// ------------------------------------------------------------------ the agent menu

/// [`env_two`] with more user settings.
fn env_two_with(extra: Value) -> Env {
    let e = env_two();
    let mut st: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    for (k, v) in extra.as_object().unwrap() {
        st[k] = v.clone();
    }
    std::fs::write(e.cfg.join("settings.json"), st.to_string()).unwrap();
    e
}

/// A run as a release build makes it: no user-defined terminal agent is offered anywhere.
fn release_like_run(e: &Env, script: &str) {
    let (code, out) = run_local_env(e, script, &[&p(&e.ws)], &[("FERRUM_TEST_TERMINAL_NO_OLD_DEFINITIONS", "1")]);
    assert_eq!(code, 0, "{out}");
}

/// A click on the + button of the chat's header.
const PLUS: &str = "click-at /chat/header/newChat\nsettle\n";
const NEW_CHAT_KEY: &str = "cmd workbench.action.chat.newChat\nsettle\n";

fn menu_labels(st: &Value) -> Vec<String> {
    st["dropdown"]["rows"].as_array().unwrap_or_else(|| panic!("no menu: {}", st["dropdown"])).iter().map(|r| r["label"].as_str().unwrap().to_string()).collect()
}

fn menu_breaks(st: &Value) -> Vec<Value> {
    st["dropdown"]["rows"].as_array().unwrap().iter().map(|r| r["break"].clone()).collect()
}

fn session_of(st: &Value) -> Value {
    st["agent"]["conns"][0]["session"].clone()
}

fn no_terminal_chat(st: &Value) {
    assert_eq!(st["agent"]["terminal"]["chats"].as_array().map(Vec::len), Some(0), "{}", st["agent"]["terminal"]["chats"]);
}

#[test]
fn the_plus_button_opens_the_menu_at_itself_and_starts_nothing() {
    let e = env_two();
    let s = format!("{}{TWO_READY}{}{PLUS}{}", started(), dump(&e, "a.json"), dump(&e, "b.json"));
    plain_run(&e, &s);
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert!(b["dropdown"].is_object(), "the menu is open: {b}");
    assert_eq!(b["quickInput"], Value::Null, "not the Quick Pick");
    assert_eq!(b["dropdown"]["filter"], false, "a menu has no filter field");
    assert_eq!(b["dropdown"]["anchor"], a["chat"]["header"]["newChat"], "at the + button, not the top of the window: {}", b["dropdown"]);
    assert!(a["chat"]["header"]["newChat"][2].as_f64().unwrap() > 0.0, "{}", a["chat"]["header"]);
    // nothing started by itself
    assert_eq!(session_of(&b), session_of(&a), "the chat on screen is the same: {}", b["agent"]["conns"]);
    assert_eq!(b["agent"]["selected"], a["agent"]["selected"]);
    assert_eq!(b["chat"]["choosing"], Value::Null, "no cards: {}", b["chat"]);
    no_terminal_chat(&b);
}

#[test]
fn the_menu_lists_terminal_then_ai_agents_then_add_more() {
    let e = env_two();
    let s = format!("{}{TWO_READY}{PLUS}{}", started(), dump(&e, "m.json"));
    plain_run(&e, &s);
    let m = state(&e, "m.json");
    assert_eq!(menu_labels(&m), ["Terminal", "Fake Agent", "Fake B", "+ Add more agents"], "{}", m["dropdown"]);
    // the heading is drawn above the first agent (with its separator line), a separator above the last row
    assert_eq!(menu_breaks(&m), [Value::Null, json!({"kind": "heading", "text": "AI agents"}), Value::Null, json!({"kind": "separator"})]);
    let rows = m["dropdown"]["rows"].as_array().unwrap();
    assert_eq!(rows[0]["mark"]["kind"], "terminal", "{}", rows[0]);
    assert_eq!(rows[1]["mark"]["kind"], "acp", "{}", rows[1]);
    assert_eq!(rows[2]["mark"]["kind"], "acp");
    assert!(rows[3]["mark"].is_null(), "no mark on the add row: {}", rows[3]);
}

#[test]
fn add_more_agents_is_always_the_last_row() {
    // (settings, the rows before the last one): something left to add; nothing left to add (the
    // built-in agents added: Claude Code and Codex are listed with their state words); Terminal in chat off
    let cases = [
        (json!({}), vec!["Terminal", "Fake Agent", "Fake B"]),
        (json!({"ferrum.agent.addedAgents": ["claude-code", "codex"]}), vec!["Terminal", "Claude Code", "Codex", "Fake Agent", "Fake B"]),
        (json!({"ferrum.features.terminalAgents": false}), vec!["Fake Agent", "Fake B"]),
    ];
    for (extra, before) in cases {
        let e = env_two_with(extra.clone());
        plain_run(&e, &format!("{}{TWO_READY}{PLUS}{}", started(), dump(&e, "m.json")));
        let m = state(&e, "m.json");
        let labels = menu_labels(&m);
        assert_eq!(labels.last().map(String::as_str), Some("+ Add more agents"), "{extra}: {labels:?}");
        let mut got: Vec<&str> = labels[..labels.len() - 1].iter().map(String::as_str).collect();
        let mut want = before.clone();
        got.sort();
        want.sort();
        assert_eq!(got, want, "{extra}: {labels:?}");
    }
}

#[test]
fn opened_with_the_key_the_last_used_agent_is_highlighted_and_enter_takes_it() {
    let e = env_two();
    // Fake B is picked from the menu (it becomes the last used), another chat is started by name
    // (that does not count as a use), then the key: the row of Fake B is highlighted and Enter takes it
    let s = format!(
        "{}{TWO_READY}{PLUS}click-at /dropdown/rows/2/rect\nsettle\ncmd workbench.action.chat.newChat {{\"agent\": \"fake\"}}\nsettle\n{}{NEW_CHAT_KEY}{}key enter\nsettle\n{}",
        started(),
        dump(&e, "before.json"),
        dump(&e, "open.json"),
        dump(&e, "after.json")
    );
    plain_run(&e, &s);
    let (before, open, after) = (state(&e, "before.json"), state(&e, "open.json"), state(&e, "after.json"));
    assert_eq!(before["chat"]["agent"], "fake", "{}", before["chat"]);
    assert_eq!(menu_labels(&open)[2], "Fake B");
    assert_eq!(open["dropdown"]["selected"], 2, "the last used agent's row: {}", open["dropdown"]);
    assert_eq!(after["dropdown"], Value::Null, "Enter closed the menu: {after}");
    assert_eq!(after["chat"]["agent"], "fakeb", "Enter took the highlighted agent: {}", after["chat"]);
}

#[test]
fn opened_with_a_click_no_row_is_highlighted() {
    let e = env_two();
    let s = format!("{}{TWO_READY}{}{PLUS}{}key enter\nsettle\n{}", started(), dump(&e, "a.json"), dump(&e, "open.json"), dump(&e, "enter.json"));
    plain_run(&e, &s);
    let (a, open, enter) = (state(&e, "a.json"), state(&e, "open.json"), state(&e, "enter.json"));
    assert_eq!(open["dropdown"]["selected"], Value::Null, "{}", open["dropdown"]);
    // Enter with no row highlighted picks nothing
    assert_eq!(session_of(&enter), session_of(&a));
    assert_eq!(enter["chat"]["agent"], a["chat"]["agent"]);
    no_terminal_chat(&enter);
}

#[test]
fn a_click_on_a_break_picks_nothing_and_arrows_skip_it() {
    let e = env_two();
    let s = format!("{}{TWO_READY}{PLUS}key down\nkey down\n{}", started(), dump(&e, "arrows.json"));
    plain_run(&e, &s);
    // Down, Down from no highlight: the first row, then the second row (the heading is no row)
    let a = state(&e, "arrows.json");
    assert_eq!(a["dropdown"]["selected"], 1, "{}", a["dropdown"]);
    assert_eq!(menu_labels(&a)[1], "Fake Agent");
    // The clicks on a break itself. The heading sits between
    // the rows of Terminal and Fake Agent, the separator between Fake B and "+ Add more agents".
    let s = format!("{}{TWO_READY}{}{PLUS}{}", started(), dump(&e, "before.json"), dump(&e, "open.json"));
    plain_run(&e, &s);
    let (before, open) = (state(&e, "before.json"), state(&e, "open.json"));
    let rows = open["dropdown"]["rows"].as_array().unwrap();
    let mid = |a: &Value, b: &Value| {
        let (a, b) = (rect(&a["rect"]), rect(&b["rect"]));
        (a[0] + a[2] * 0.5, (a[1] + a[3] + b[1]) * 0.5)
    };
    let (heading, separator) = (mid(&rows[0], &rows[1]), mid(&rows[2], &rows[3]));
    for (what, (x, y)) in [("heading", heading), ("separator", separator)] {
        let s = format!("{}{TWO_READY}{PLUS}click {x} {y}\nsettle\n{}", started(), dump(&e, "click.json"));
        plain_run(&e, &s);
        let c = state(&e, "click.json");
        // the click is inside the menu: it stays open, picks nothing, starts nothing
        assert!(c["dropdown"].is_object(), "a click on the {what} leaves the menu open: {}", c["dropdown"]);
        assert_eq!(c["quickInput"], Value::Null, "{what}");
        assert_eq!(session_of(&c), session_of(&before), "a click on the {what} starts no chat");
        assert_eq!(c["chat"]["agent"], before["chat"]["agent"], "{what}");
        assert_eq!(c["agent"]["selected"], before["agent"]["selected"], "{what}");
        assert_eq!(c["chat"]["choosing"], Value::Null, "{what}");
        no_terminal_chat(&c);
    }
}

#[test]
fn picking_an_agent_starts_its_chat_without_the_cards() {
    let e = env_two();
    let s = format!("{}{TWO_READY}{PLUS}click-at /dropdown/rows/2/rect\nsettle\n{}", started(), dump(&e, "p.json"));
    plain_run(&e, &s);
    let p = state(&e, "p.json");
    assert_eq!(p["dropdown"], Value::Null);
    assert_eq!(p["chat"]["agent"], "fakeb", "{}", p["chat"]);
    assert_eq!(p["agent"]["selected"], "fakeb");
    assert_eq!(p["chat"]["choosing"], Value::Null, "the choice was made in the menu: no cards: {}", p["chat"]);
    assert_eq!(p["chat"]["choice"], Value::Null, "{}", p["chat"]["choice"]);
    no_terminal_chat(&p);
}

#[test]
fn add_more_agents_opens_at_the_same_control_not_the_quick_pick() {
    let e = env_two();
    let s = format!("{}{TWO_READY}{PLUS}{}click-at /dropdown/rows/3/rect\nsettle\n{}", started(), dump(&e, "m.json"), dump(&e, "add.json"));
    plain_run(&e, &s);
    let (m, add) = (state(&e, "m.json"), state(&e, "add.json"));
    assert_eq!(add["quickInput"], Value::Null, "not the Quick Pick: {}", add["quickInput"]);
    assert!(add["dropdown"].is_object(), "{add}");
    assert_eq!(add["dropdown"]["anchor"], m["dropdown"]["anchor"], "at the same control");
    let labels = menu_labels(&add);
    assert!(labels.iter().any(|l| l == "Claude Code") && labels.iter().any(|l| l == "Codex"), "{labels:?}");
    // when every agent is added it says so, in one row, at the same control
    // (a release-like run: "Add a terminal agent..." is only offered while the old definitions are read)
    let e = env_two_with(json!({"ferrum.agent.addedAgents": ["claude-code", "codex"]}));
    let s = format!("{}{TWO_READY}{PLUS}{}click-at /dropdown/rows/5/rect\nsettle\n{}", started(), dump(&e, "m.json"), dump(&e, "add.json"));
    release_like_run(&e, &s);
    let (m, add) = (state(&e, "m.json"), state(&e, "add.json"));
    assert_eq!(menu_labels(&add), ["Every agent Ferrum knows is already added."], "{}", add["dropdown"]);
    assert_eq!(add["dropdown"]["anchor"], m["dropdown"]["anchor"]);
    assert_eq!(add["quickInput"], Value::Null);
}

#[test]
fn escape_closes_the_menu_and_starts_nothing() {
    let e = env_two();
    let s = format!("{}{TWO_READY}{}{PLUS}key escape\nsettle\n{}", started(), dump(&e, "a.json"), dump(&e, "b.json"));
    plain_run(&e, &s);
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(b["dropdown"], Value::Null, "{b}");
    assert_eq!(session_of(&b), session_of(&a), "the current chat is untouched");
    assert_eq!(b["agent"]["selected"], a["agent"]["selected"]);
    no_terminal_chat(&b);
}

#[test]
fn select_agent_from_the_palette_uses_the_same_rows() {
    let e = env_two();
    let s = format!("{}{TWO_READY}{PLUS}{}key escape\ncmd workbench.action.chat.selectAgent\nsettle\n{}", started(), dump(&e, "plus.json"), dump(&e, "sel.json"));
    plain_run(&e, &s);
    let (plus, sel) = (state(&e, "plus.json"), state(&e, "sel.json"));
    assert_eq!(sel["quickInput"], Value::Null, "{}", sel["quickInput"]);
    assert_eq!(menu_labels(&sel), menu_labels(&plus));
    assert_eq!(menu_breaks(&sel), menu_breaks(&plus));
    assert_eq!(sel["dropdown"]["anchor"], plus["dropdown"]["anchor"], "at the + button");
}

#[test]
fn the_new_chat_command_without_a_control_on_screen_uses_the_quick_pick_with_the_rows() {
    // the chat is hidden: no + button is painted
    let e = env_two();
    let s = format!("{OPEN}{TWO_READY}cmd workbench.action.chat.close\nsettle\n{NEW_CHAT_KEY}{}", dump(&e, "q.json"));
    plain_run(&e, &s);
    let q = state(&e, "q.json");
    assert_eq!(q["dropdown"], Value::Null, "{}", q["dropdown"]);
    let labels: Vec<&str> = q["quickInput"]["items"].as_array().unwrap_or_else(|| panic!("{}", q["quickInput"])).iter().map(|i| i.as_str().unwrap()).collect();
    assert_eq!(labels, ["Terminal", "Fake Agent", "Fake B", "+ Add more agents"]);
    no_terminal_chat(&q);
}

// ---- the agent menu, more cases

/// The menu belongs to its control: a resize moves it with the + button.
#[test]
fn the_menu_follows_the_plus_button_when_the_window_is_resized() {
    let e = env_two();
    let s = format!("{}{TWO_READY}{PLUS}{}resize 900 520\nsettle\nwait 200\nsettle\n{}", started(), dump(&e, "a.json"), dump(&e, "b.json"));
    plain_run(&e, &s);
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert!(b["dropdown"].is_object(), "still open: {}", b["dropdown"]);
    assert_ne!(a["chat"]["header"]["newChat"], b["chat"]["header"]["newChat"], "the resize moved the button");
    assert_eq!(b["dropdown"]["anchor"], b["chat"]["header"]["newChat"], "at the button's new place: {}", b["dropdown"]);
    no_terminal_chat(&b);
}

/// The menu closes, starting nothing, when its control is gone (the chat hidden).
#[test]
fn hiding_the_chat_closes_the_menu_and_starts_nothing() {
    let e = env_two();
    let s = format!("{}{TWO_READY}{}{PLUS}cmd workbench.action.chat.close\nsettle\n{}", started(), dump(&e, "a.json"), dump(&e, "b.json"));
    plain_run(&e, &s);
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(b["dropdown"], Value::Null, "{}", b["dropdown"]);
    assert_eq!(b["quickInput"], Value::Null);
    assert_eq!(session_of(&b), session_of(&a), "no chat was made");
    assert_eq!(b["agent"]["selected"], a["agent"]["selected"]);
    no_terminal_chat(&b);
}

/// "+ Add more agents" opens at the same control and belongs to it too.
#[test]
fn the_add_list_follows_the_plus_button_and_closes_with_the_chat() {
    let e = env_two();
    let add = "click-at /dropdown/rows/3/rect\nsettle\n";
    let s = format!("{}{TWO_READY}{PLUS}{add}resize 900 520\nsettle\nwait 200\nsettle\n{}cmd workbench.action.chat.close\nsettle\n{}", started(), dump(&e, "b.json"), dump(&e, "c.json"));
    plain_run(&e, &s);
    let (b, c) = (state(&e, "b.json"), state(&e, "c.json"));
    let labels = menu_labels(&b);
    assert!(labels.iter().any(|l| l == "Claude Code"), "the add list: {labels:?}");
    assert_eq!(b["dropdown"]["anchor"], b["chat"]["header"]["newChat"], "{}", b["dropdown"]);
    assert_eq!(c["dropdown"], Value::Null, "{}", c["dropdown"]);
    no_terminal_chat(&c);
}

fn quick_selected(st: &Value) -> (usize, Vec<String>) {
    let q = &st["quickInput"];
    let items = q["items"].as_array().unwrap_or_else(|| panic!("no Quick Pick: {q}")).iter().map(|i| i.as_str().unwrap().to_string()).collect();
    (q["selected"].as_u64().unwrap_or_else(|| panic!("{q}")) as usize, items)
}

/// No default: the Quick Pick of the palette preselects the agent used last, never Terminal.
#[test]
fn the_quick_pick_fallback_preselects_the_agent_used_last_not_terminal() {
    let e = env_two();
    // the agent in use (Fake Agent) is the row to preselect: the second row
    let s = format!("{OPEN}{TWO_READY}cmd workbench.action.chat.close\nsettle\n{NEW_CHAT_KEY}{}", dump(&e, "q.json"));
    plain_run(&e, &s);
    let (sel, items) = quick_selected(&state(&e, "q.json"));
    assert_eq!(items[0], "Terminal");
    assert_eq!(items[sel], "Fake Agent", "{items:?}");
    // Fake B picked from the menu is the one used last
    let s = format!("{}{TWO_READY}{PLUS}click-at /dropdown/rows/2/rect\nsettle\ncmd workbench.action.chat.close\nsettle\n{NEW_CHAT_KEY}{}", started(), dump(&e, "q2.json"));
    plain_run(&e, &s);
    let q = state(&e, "q2.json");
    let (sel, items) = quick_selected(&q);
    assert_eq!(items[sel], "Fake B", "{items:?}");
    // Enter starts that agent's chat, not a terminal
    let s = format!("{}{TWO_READY}{PLUS}click-at /dropdown/rows/2/rect\nsettle\ncmd workbench.action.chat.close\nsettle\n{NEW_CHAT_KEY}key enter\nsettle\n{}", started(), dump(&e, "q3.json"));
    plain_run(&e, &s);
    let r = state(&e, "q3.json");
    assert_eq!(r["agent"]["selected"], "fakeb", "{}", r["agent"]["selected"]);
    no_terminal_chat(&r);
}

/// Keyboard-open with no last-used agent and the selected agent has no row: the first AI agent row is
/// highlighted (Enter does something predictable), never Terminal.
#[test]
fn opened_with_the_key_and_no_agent_used_the_first_ai_agent_row_is_highlighted() {
    // the default agent is one that is not added, so no row is the agent in use
    let e = env_two_with(json!({"ferrum.agent.defaultAgent": "nope"}));
    let s = format!("{OPEN}{TWO_READY}{NEW_CHAT_KEY}{}", dump(&e, "open.json"));
    plain_run(&e, &s);
    let open = state(&e, "open.json");
    let labels = menu_labels(&open);
    assert!(open["dropdown"].is_object(), "{open}");
    assert!(!open["dropdown"]["rows"].as_array().unwrap().iter().any(|r| r["id"] == open["agent"]["selected"]), "the agent in use has a row: {} {labels:?}", open["agent"]["selected"]);
    let sel = open["dropdown"]["selected"].as_u64().unwrap_or_else(|| panic!("nothing highlighted: {}", open["dropdown"])) as usize;
    assert_eq!(sel, 1, "the first AI agent row, not Terminal: {labels:?}");
}

/// The Quick Pick fallback: after a letter is typed and deleted (the filter is empty again) the
/// preselected row is again the agent used last, never Terminal (the first row).
#[test]
fn the_quick_pick_fallback_preselects_again_when_the_filter_is_emptied() {
    let e = env_two();
    let s = format!("{OPEN}{TWO_READY}cmd workbench.action.chat.close\nsettle\n{NEW_CHAT_KEY}type a\nsettle\nkey backspace\nsettle\n{}", dump(&e, "q.json"));
    plain_run(&e, &s);
    let q = state(&e, "q.json");
    assert_eq!(q["quickInput"]["text"], "", "{}", q["quickInput"]);
    let (sel, items) = quick_selected(&q);
    assert_eq!(items[0], "Terminal");
    assert_eq!(items[sel], "Fake Agent", "the agent used last again, not Terminal: {items:?}");
}

/// "The first AI row" (the keyboard highlight and the fallback preselect when no agent was used)
/// prefers an agent that is ready over one that cannot start; with none ready, the first AI row.
#[test]
fn the_first_ai_row_prefers_a_ready_agent() {
    // Codex is added but not installed here; the default agent has no row, so no agent counts as used
    let e = env_two_with(json!({"ferrum.agent.defaultAgent": "nope", "ferrum.agent.addedAgents": ["codex", "fake", "fakeb"]}));
    let s = format!("{OPEN}{TWO_READY}{NEW_CHAT_KEY}{}cmd workbench.action.chat.close\nsettle\n{NEW_CHAT_KEY}{}", dump(&e, "k.json"), dump(&e, "q.json"));
    plain_run(&e, &s);
    let k = state(&e, "k.json");
    let labels = menu_labels(&k);
    let codex = labels.iter().position(|l| l == "Codex").unwrap_or_else(|| panic!("{labels:?}"));
    let first_ready = labels.iter().position(|l| l.starts_with("Fake")).unwrap();
    assert!(codex < first_ready, "the not-ready agent is listed first, or the test shows nothing: {labels:?}");
    let sel = k["dropdown"]["selected"].as_u64().unwrap_or_else(|| panic!("{}", k["dropdown"])) as usize;
    assert_eq!(labels[sel], labels[first_ready], "a ready agent: {labels:?}");
    let (qsel, items) = quick_selected(&state(&e, "q.json"));
    assert_eq!(items[qsel], labels[first_ready], "{items:?}");
}

/// A not-ready agent picked from the menu is not remembered as the agent used last.
#[test]
fn a_not_ready_agent_picked_is_not_remembered_as_the_agent_used_last() {
    let e = env_two_with(json!({"ferrum.agent.addedAgents": ["codex"]}));
    // Codex is added but not installed here: its row shows its step. The agent used last stays Fake B.
    plain_run(&e, &format!("{}{TWO_READY}{PLUS}{}", started(), dump(&e, "m.json")));
    let labels = menu_labels(&state(&e, "m.json"));
    let codex = labels.iter().position(|l| l == "Codex").unwrap_or_else(|| panic!("{labels:?}"));
    let fakeb = labels.iter().position(|l| l == "Fake B").unwrap();
    let s = format!("{}{TWO_READY}{PLUS}click-at /dropdown/rows/{fakeb}/rect\nsettle\n{PLUS}click-at /dropdown/rows/{codex}/rect\nsettle\ncmd workbench.action.chat.newChat\nsettle\n{}", started(), dump(&e, "k.json"));
    plain_run(&e, &s);
    let k = state(&e, "k.json");
    let sel = k["dropdown"]["selected"].as_u64().unwrap_or_else(|| panic!("{}", k["dropdown"])) as usize;
    assert_eq!(menu_labels(&k)[sel], "Fake B", "the agent used last is the one that started, not the one that was not ready");
}

#[test]
fn with_terminal_in_chat_off_the_menu_has_no_terminal_row_and_no_first_separator() {
    let e = env_two_with(json!({"ferrum.features.terminalAgents": false}));
    plain_run(&e, &format!("{}{TWO_READY}{PLUS}{}", started(), dump(&e, "m.json")));
    let m = state(&e, "m.json");
    assert_eq!(menu_labels(&m), ["Fake Agent", "Fake B", "+ Add more agents"], "{}", m["dropdown"]);
    // the menu starts at the heading (the first row has no line above it) and ends with the separator
    assert_eq!(menu_breaks(&m), [json!({"kind": "heading", "text": "AI agents"}), Value::Null, json!({"kind": "separator"})]);
    // one agent and Terminal off: one agent row and "+ Add more agents"
    let e = env_fake();
    {
        let mut st: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
        st["ferrum.features.terminalAgents"] = json!(false);
        std::fs::write(e.cfg.join("settings.json"), st.to_string()).unwrap();
    }
    plain_run(&e, &format!("{}{PLUS}{}", started(), dump(&e, "one.json")));
    assert_eq!(menu_labels(&state(&e, "one.json")), ["Fake Agent", "+ Add more agents"]);
}

#[test]
fn restricted_mode_has_no_terminal_row() {
    let e = env(false, "claude", json!([]));
    let s = format!("cmd workbench.action.chat.open\nsettle\n{NEW_CHAT_KEY}{}", dump(&e, "r.json"));
    plain_run(&e, &s);
    let r = state(&e, "r.json");
    let rows: Vec<String> = match r["dropdown"].is_object() {
        true => menu_labels(&r),
        false => r["quickInput"]["items"].as_array().unwrap_or_else(|| panic!("{r}")).iter().map(|i| i.as_str().unwrap().to_string()).collect(),
    };
    assert!(!rows.iter().any(|l| l == "Terminal"), "{rows:?}");
    assert_eq!(rows.last().map(String::as_str), Some("+ Add more agents"));
    no_terminal_chat(&r);
}

#[test]
#[cfg(unix)]
fn the_cards_have_no_terminal_card_and_a_picked_terminal_never_becomes_the_selected_agent() {
    // the shell is `/bin/sh -c "sleep 20"`, chosen by the test's own user settings
    let sh = std::fs::canonicalize("/bin/sh").unwrap();
    let e = env_two_with(json!({"terminal.integrated.shell.linux": sh.to_string_lossy(), "terminal.integrated.shellArgs.linux": ["-c", "sleep 20"]}));
    // the cards (a chat started by name while two agents are ready), then Terminal from the menu
    let s = format!("{}{TWO_READY}cmd workbench.action.chat.newChat {{\"agent\": \"fake\"}}\nsettle\n{}{PLUS}click-at /dropdown/rows/0/rect\nwait-for 60000 /agent/terminal/chats/0/state == \"running\"\n{}",
        started(), dump(&e, "cards.json"), dump(&e, "term.json"));
    release_like_run(&e, &s);
    let (cards, term) = (state(&e, "cards.json"), state(&e, "term.json"));
    let ids: Vec<String> = cards["chat"]["choice"]["cards"].as_array().unwrap_or_else(|| panic!("no cards: {}", cards["chat"])).iter().map(|c| c["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(ids, ["fake", "fakeb"], "no Terminal card");
    assert!(!cards["agent"]["view"]["acts"].to_string().contains("AddTerminalAgent"), "no Add a terminal agent link in a release-like run");
    // the terminal chat is running and the selected agent is still an agent a handoff can continue with
    assert_eq!(term["agent"]["terminal"]["chats"][0]["agent"], "term:_shell");
    assert!(!term["agent"]["selected"].as_str().unwrap().starts_with("term:"), "selected: {}", term["agent"]["selected"]);
    assert_eq!(term["agent"]["selected"], cards["agent"]["selected"]);
}

/// Terminal started with the chat closed opens the chat: the shell is not left running in a hidden chat.
#[test]
#[cfg(unix)]
fn a_terminal_started_by_the_command_with_the_chat_closed_opens_the_chat() {
    let e = env_two();
    let s = format!("{OPEN}{TWO_READY}cmd workbench.action.chat.close\nsettle\n{}cmd workbench.action.chat.newChat {{\"agent\": \"term:_shell\"}}\nwait-for 60000 /agent/terminal/chats/0/state == \"running\"\nsettle\n{}", dump(&e, "q.json"), dump(&e, "n.json"));
    plain_run(&e, &s);
    let (q, n) = (state(&e, "q.json"), state(&e, "n.json"));
    assert_eq!(q["agent"]["chatVisible"], false, "the test needs the chat closed: {}", q["agent"]);
    assert_eq!(n["agent"]["chatVisible"], true, "{}", n["agent"]);
    assert_eq!(n["agent"]["terminal"]["chats"][0]["state"], "running");
}

/// The same through the Quick Pick fallback (the chat closed: no control to anchor at).
#[test]
#[cfg(unix)]
fn a_terminal_picked_in_the_quick_pick_with_the_chat_closed_opens_the_chat() {
    let e = env_two();
    let s = format!("{OPEN}{TWO_READY}cmd workbench.action.chat.close\nsettle\n{NEW_CHAT_KEY}{}key up\nkey enter\nwait-for 60000 /agent/terminal/chats/0/state == \"running\"\nsettle\n{}", dump(&e, "q.json"), dump(&e, "n.json"));
    plain_run(&e, &s);
    let (q, n) = (state(&e, "q.json"), state(&e, "n.json"));
    assert_eq!(q["agent"]["chatVisible"], false, "the test needs the chat closed: {}", q["agent"]);
    assert_eq!(quick_selected(&q).1[0], "Terminal");
    assert_eq!(n["agent"]["chatVisible"], true, "{}", n["agent"]);
    assert_eq!(n["agent"]["terminal"]["chats"][0]["state"], "running");
}
