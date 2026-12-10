//! The chat's icon-only buttons name themselves on hover: the copy button of an agent
//! message ("I think it is copy the output": it drew the Open File page and said nothing),
//! the copy button of a code block, and the picture each one is painted with. The real
//! `ferrum` in scripted headless mode with the fake `claude`.
#![cfg(unix)]

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");
const OPEN_CLAUDE: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n";
const HELLO: &str = "cmd workbench.action.chat.submit {\"text\": \"hello user\"}\n";

fn chat_env(reply: &str) -> Env {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(FAKE_CLAUDE, bin.join("claude")).unwrap();
    std::fs::write(bin.join("claude.json"), json!({"turns": [[{"text": reply}]]}).to_string().replace("$ROOT", &e.ws.to_string_lossy())).unwrap();
    e
}

fn setup() -> String {
    format!("{OPEN_CLAUDE}{HELLO}{}settle\nwait 400\nsettle\n", turn_done(0))
}

fn go(e: &Env, script: &str) -> Value {
    let s = format!("{script}{}", dump(e, "end.json"));
    let (code, out) = run(e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    state(e, "end.json")
}

fn act_index(st: &Value, starts: &str) -> usize {
    st["agent"]["view"]["acts"].as_array().unwrap().iter().position(|a| a["act"].as_str().unwrap().starts_with(starts)).unwrap_or_else(|| panic!("no act {starts}: {}", st["agent"]["view"]["acts"]))
}

/// The copy button in the header of an agent's message: after the delay the tooltip is shown
/// and says "Copy"; a click still copies the message (no toast, no change of behaviour).
#[test]
fn the_copy_button_of_an_agent_message_says_copy() {
    let e = chat_env("alpha beta gamma");
    let st = go(&e, &setup());
    let i = act_index(&st, "Copy(\"alpha beta gamma\")");
    let st = go(&e, &format!("{}move 640 400\nwait 50\nmove-to /agent/view/acts/{i}/rect\nwait 700\n", setup()));
    assert_eq!(st["tooltip"]["shown"], "Copy", "{}", st["tooltip"]);
    assert_eq!(st["tooltip"]["armed"], false);
    // the tooltip leaves with the pointer
    let st = go(&e, &format!("{}move-to /agent/view/acts/{i}/rect\nwait 700\nmove 640 300\nwait 50\n", setup()));
    assert!(st["tooltip"]["shown"].is_null(), "{}", st["tooltip"]);
}

/// A code block's copy button (shown under the pointer) has the same tooltip.
#[test]
fn the_copy_button_of_a_code_block_says_copy() {
    let e = chat_env("```\nfn a() {\n    b();\n}\n```");
    let s = setup();
    let st = go(&e, &s);
    let b = &st["chat"]["transcript"]["codeBlocks"][0];
    let f = |v: &Value| v.as_f64().unwrap();
    let (cx, cy) = (f(&b[0]) + f(&b[2]) / 2.0, f(&b[1]) + f(&b[3]) / 2.0);
    let hover = format!("{s}move {cx} {cy}\nsettle\n");
    let st = go(&e, &hover);
    let i = act_index(&st, "Copy(\"fn a()");
    let st = go(&e, &format!("{hover}move-to /agent/view/acts/{i}/rect\nwait 700\n"));
    assert_eq!(st["tooltip"]["shown"], "Copy", "{}", st["tooltip"]);
}

// ---------------------------------------------------------------- state-dependent buttons
// (the fake ACP agent: a turn that waits on a permission card, so the chat is busy)

fn submit(text: &str) -> String {
    format!("cmd workbench.action.chat.submit {{\"text\": \"{text}\"}}\n")
}

fn card_turn(used: u64) -> Value {
    json!([[
        {"text": "I'll tighten a.txt."},
        {"usage": {"used": used, "size": 200000}},
        {"tool": {"id": "t1", "kind": "edit", "title": "Edit a.txt", "status": "pending", "locations": [{"path": "$ROOT/a.txt", "line": 2}],
            "content": [{"type": "diff", "path": "$ROOT/a.txt", "oldText": "one\ntwo\n", "newText": "one\n2\n"}]}},
        {"permission": {"tool_id": "t1", "tool_call": {"kind": "edit", "title": "Edit a.txt"}, "then_write_disk": {"path": "$ROOT/a.txt", "content": "one\n2\n"}}},
        {"tool_update": {"id": "t1", "status": "completed"}},
        {"text": "Done."}
    ], [{"text": "second done"}]])
}

/// Runs `script` in a fake-ACP chat with `a.txt` in the folder; returns the final dump.
fn acp_go(turns: Value, script: &str) -> Value {
    let e = env(true, "claude", turns);
    std::fs::write(e.ws.join("a.txt"), "one\ntwo\nthree\n").unwrap();
    let s = format!("{script}{}", dump(&e, "end.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    state(&e, "end.json")
}

/// The index of the act whose label starts with `starts` and contains `has` (when painted).
fn act_where(st: &Value, starts: &str, has: &str) -> Option<usize> {
    st["agent"]["view"]["acts"].as_array()?.iter().position(|a| a["act"].as_str().is_some_and(|l| l.starts_with(starts) && l.contains(has)))
}

/// `setup`, then the pointer arrives from elsewhere on the act whose label starts with
/// `starts` and contains `has`, rests 700 ms: the tooltip text shown.
fn hover_acp(turns: &Value, setup: &str, starts: &str, has: &str) -> Option<String> {
    let st = acp_go(turns.clone(), setup);
    let i = act_where(&st, starts, has).unwrap_or_else(|| panic!("no act {starts} {has}: {}", st["agent"]["view"]["acts"]));
    let st = acp_go(turns.clone(), &format!("{setup}move 640 300\nwait 50\nmove-to /agent/view/acts/{i}/rect\nwait 700\n"));
    assert_eq!(st["tooltip"]["armed"], false, "{starts} {has}: the timer fired");
    st["tooltip"]["shown"].as_str().map(str::to_string)
}

fn queued_setup() -> String {
    format!("{OPEN}{}wait-for 15000 /agent/cards >= 1\n{}wait-for 5000 /agent/send/queued >= 1\nsettle\n", submit("go"), submit("Also update the docs"))
}

/// The queued message's Edit, Send Now and Remove buttons say so where they are painted
/// (the middle one follows the painted action: Send Now while the agent works).
#[test]
fn the_queued_messages_buttons_show_their_tooltips() {
    let turns = card_turn(1000);
    for (has, want) in [("Edit", "Edit"), ("SendNow", "Send Now"), ("Remove", "Remove")] {
        assert_eq!(hover_acp(&turns, &queued_setup(), "Queue(", has).as_deref(), Some(want), "{has}");
    }
}

/// The gauge's popup Close button (a popup over the composer) says Close.
#[test]
fn the_gauge_popups_close_button_says_close() {
    let turns = card_turn(76000);
    let setup = format!("{OPEN}{}wait-for 15000 /agent/cards >= 1\nsettle\nclick-at /agent/view/acts/GAUGE/rect\nsettle\n", submit("go"));
    // the gauge act's index comes from a first dump
    let st = acp_go(turns.clone(), &format!("{OPEN}{}wait-for 15000 /agent/cards >= 1\nsettle\n", submit("go")));
    let g = act_where(&st, "Gauge", "").expect("the gauge act");
    let setup = setup.replace("GAUGE", &g.to_string());
    assert_eq!(hover_acp(&turns, &setup, "GaugeClose", "").as_deref(), Some("Close"));
}

/// The catch-up banner's Dismiss (an act over the banner's own toggle act): the tooltip
/// uses the topmost act, as clicks do.
#[test]
fn the_catch_up_banners_dismiss_says_dismiss() {
    let turns = json!([[
        {"tool": {"id": "r1", "kind": "read", "title": "Read a.txt", "status": "completed", "locations": [{"path": "$ROOT/a.txt"}]}},
        {"write_disk": {"path": "$ROOT/c.txt", "content": "changed\n"}},
        {"sleep_ms": 900},
        {"text": "done"}
    ]]);
    let setup = format!("settle\n{OPEN}{}blur\n{}wait 300\nfocus\nwait 100\nsettle\n", submit("go"), turn_done(0));
    assert_eq!(hover_acp(&turns, &setup, "CatchupDismiss", "").as_deref(), Some("Dismiss"));
}

// ---------------------------------------------------------------- the focus ring and the mouse

fn tool_turn() -> Value {
    let row = |id: &str| json!({"tool": {"id": id, "kind": "read", "title": format!("Read {id}"), "status": "completed", "locations": [{"path": "$ROOT/a.txt"}]}});
    json!([[row("t1"), row("t2"), row("t3"), {"text": "done"}]])
}

/// A press on a tool row leaves no keyboard ring on it; a key that moves the focus shows one.
#[test]
fn a_click_on_a_tool_row_shows_no_focus_ring_until_a_key_moves_the_focus() {
    let setup = format!("{OPEN}{}{}settle\n", submit("go"), turn_done(0));
    let st = acp_go(tool_turn(), &setup);
    let i = act_index_of(&st, "ToggleTool", "t2");
    let st = acp_go(tool_turn(), &format!("{setup}click-at /agent/view/acts/{i}/rect\nsettle\n"));
    assert!(st["agent"]["view"]["ring"].is_null(), "a click left a ring: {}", st["agent"]["view"]["ring"]);
    assert!(st["agent"]["view"]["focus"].is_string(), "the click still placed the focus: {}", st["agent"]["view"]);
    let st = acp_go(tool_turn(), &format!("{setup}click-at /agent/view/acts/{i}/rect\nsettle\nkey tab\nsettle\n"));
    assert!(st["agent"]["view"]["ring"].is_string(), "a key shows the ring: {}", st["agent"]["view"]);
}

fn act_index_of(st: &Value, starts: &str, has: &str) -> usize {
    act_where(st, starts, has).unwrap_or_else(|| panic!("no act {starts} {has}: {}", st["agent"]["view"]["acts"]))
}
