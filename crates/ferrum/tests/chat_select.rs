//! Selecting text in the agent chat: the message box (caret, drag, double and triple click,
//! Shift+click, Shift+arrows, word movement, Ctrl+A / C / X / V, undo, a selection replaced
//! by typing) and the conversation above it (drag over messages and rows, word and line,
//! Ctrl+C, Copy message, a copy button on code blocks, the right-click menu). The real
//! `ferrum` in scripted headless mode with the fake `claude`; the clipboard is the
//! in-process one of the offscreen window (what was copied is pasted into a new document).
#![cfg(unix)]

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");
const OPEN_CLAUDE: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n";

fn claude_env(script: Value) -> Env {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(FAKE_CLAUDE, bin.join("claude")).unwrap();
    std::fs::write(bin.join("claude.json"), script.to_string().replace("$ROOT", &e.ws.to_string_lossy())).unwrap();
    e
}

fn plain_env() -> Env {
    claude_env(json!({"turns": [[{"text": "ok"}], [{"text": "ok again"}]]}))
}

/// Run `script` in a fresh window and return its final dump.
fn go(e: &Env, script: &str) -> Value {
    let s = format!("{script}{}", dump(e, "end.json"));
    let (code, out) = run(e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    state(e, "end.json")
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}

/// The message box's text area as (x, y, w, h, line height) after `setup`.
fn box_of(e: &Env, setup: &str) -> (f64, f64, f64, f64, f64) {
    let st = go(e, setup);
    let c = &st["chat"]["composer"];
    let r = &c["textRect"];
    (f(&r[0]), f(&r[1]), f(&r[2]), f(&r[3]), f(&c["lineHeight"]))
}

/// A point of line `row` of the box, `fx` pixels from its left edge (negative: from its right).
fn at(b: (f64, f64, f64, f64, f64), row: usize, fx: f64) -> String {
    let x = if fx >= 0.0 { b.0 + fx } else { b.0 + b.2 + fx };
    format!("{} {}", x, b.1 + 3.0 + b.4 * (row as f64 + 0.5))
}

fn sel(st: &Value) -> (u64, u64, String) {
    let s = &st["chat"]["composer"]["selection"];
    (s["start"].as_u64().unwrap(), s["end"].as_u64().unwrap(), s["text"].as_str().unwrap().to_string())
}

fn input(st: &Value) -> String {
    st["agent"]["view"]["input"].as_str().unwrap_or("?").to_string()
}

/// What `script` leaves on the clipboard (pasted into a new document).
fn pasted(e: &Env, script: &str) -> String {
    let st = go(e, &format!("{script}cmd workbench.action.files.newUntitledFile\ncmd editor.action.clipboardPasteAction\nsettle\n"));
    let docs = st["docs"].as_array().unwrap();
    docs.iter().filter(|d| d["path"].is_null()).filter_map(|d| d["text"].as_str()).next_back().unwrap_or("").to_string()
}

const SETUP: &str = "text hello brave world\n";

// ------------------------------------------------------------------ the message box: mouse

#[test]
fn a_drag_in_the_message_box_selects() {
    let e = plain_env();
    let setup = format!("{OPEN_CLAUDE}{SETUP}");
    let b = box_of(&e, &setup);
    let st = go(&e, &format!("{setup}drag {} {}\n", at(b, 0, 1.0), at(b, 0, -2.0)));
    assert_eq!(sel(&st), (0, 17, "hello brave world".to_string()));
}

#[test]
fn a_drag_selects_part_of_the_line_and_the_caret_stays_after_it() {
    let e = plain_env();
    let setup = format!("{OPEN_CLAUDE}{SETUP}key home\n");
    let b = box_of(&e, &setup);
    // the pointer to the right of the text: the caret goes to the line's end
    let st = go(&e, &format!("{setup}click {}\n", at(b, 0, -2.0)));
    assert_eq!(sel(&st), (17, 17, String::new()), "a click places the caret");
    let st = go(&e, &format!("{setup}drag {} {}\nkey shift+left\n", at(b, 0, -2.0), at(b, 0, 1.0)));
    assert_eq!(sel(&st).2, "hello brave world", "dragging backwards selects too: {st}");
}

#[test]
fn double_click_selects_a_word_and_triple_click_a_line() {
    let e = plain_env();
    let setup = format!("{OPEN_CLAUDE}text one two\nkey shift+enter\ntext three four\n");
    let b = box_of(&e, &setup);
    let st = go(&e, &format!("{setup}dblclick {}\n", at(b, 0, 1.0)));
    assert_eq!(sel(&st).2, "one");
    let st = go(&e, &format!("{setup}tripleclick {}\n", at(b, 1, 1.0)));
    assert_eq!(sel(&st), (8, 18, "three four".to_string()));
    let st = go(&e, &format!("{setup}tripleclick {}\n", at(b, 0, 1.0)));
    assert_eq!(sel(&st).2, "one two");
}

#[test]
fn shift_click_extends_the_selection() {
    let e = plain_env();
    let setup = format!("{OPEN_CLAUDE}{SETUP}");
    let b = box_of(&e, &setup);
    let st = go(&e, &format!("{setup}click {}\nshiftclick {}\n", at(b, 0, 1.0), at(b, 0, -2.0)));
    assert_eq!(sel(&st).2, "hello brave world");
}

// ------------------------------------------------------------------ the message box: keys

#[test]
fn shift_arrows_home_end_and_words_select() {
    let e = plain_env();
    let base = format!("{OPEN_CLAUDE}{SETUP}");
    let st = go(&e, &format!("{base}key shift+left shift+left shift+left\n"));
    assert_eq!(sel(&st), (14, 17, "rld".to_string()));
    let st = go(&e, &format!("{base}key ctrl+shift+left\n"));
    assert_eq!(sel(&st).2, "world");
    let st = go(&e, &format!("{base}key ctrl+shift+left ctrl+shift+left\n"));
    assert_eq!(sel(&st).2, "brave world");
    let st = go(&e, &format!("{base}key home\nkey ctrl+shift+right\n"));
    assert_eq!(sel(&st).2, "hello");
    let st = go(&e, &format!("{base}key shift+home\n"));
    assert_eq!(sel(&st).2, "hello brave world");
    let st = go(&e, &format!("{base}key home\nkey shift+end\n"));
    assert_eq!(sel(&st).2, "hello brave world");
}

#[test]
fn shift_up_and_down_select_across_lines() {
    let e = plain_env();
    let base = format!("{OPEN_CLAUDE}text abc\nkey shift+enter\ntext def\nkey shift+enter\ntext ghi\n");
    let st = go(&e, &format!("{base}key shift+up\n"));
    assert_eq!(sel(&st).2, "\nghi", "{st}");
    let st = go(&e, &format!("{base}key shift+up shift+up\n"));
    assert_eq!(sel(&st).2, "\ndef\nghi");
    let st = go(&e, &format!("{base}key ctrl+home\nkey shift+down\n"));
    assert_eq!(sel(&st).2, "abc\n");
}

#[test]
fn select_all_and_a_plain_arrow_or_escape_collapses() {
    let e = plain_env();
    let base = format!("{OPEN_CLAUDE}{SETUP}");
    let st = go(&e, &format!("{base}key ctrl+a\n"));
    assert_eq!(sel(&st).2, "hello brave world");
    let st = go(&e, &format!("{base}key ctrl+a\nkey left\n"));
    assert_eq!(sel(&st), (0, 0, String::new()), "Left collapses to the start");
    let st = go(&e, &format!("{base}key ctrl+a\nkey right\n"));
    assert_eq!(sel(&st), (17, 17, String::new()), "Right collapses to the end");
    let st = go(&e, &format!("{base}key ctrl+a\nkey escape\n"));
    assert_eq!(sel(&st).2, "", "Escape collapses");
    assert_eq!(input(&st), "hello brave world", "and leaves the text");
}

#[test]
fn escape_with_a_selection_does_not_stop_the_turn() {
    let e = claude_env(json!({"turns": [[{"wait_interrupt": [{"text": "interrupted"}]}]]}));
    let st = go(&e, &format!("{OPEN_CLAUDE}cmd workbench.action.chat.submit {{\"text\": \"go\"}}\nwait-for 15000 /agent/conns/0/turns/0/running == true\ntext abc\nkey ctrl+a\nkey escape\nwait 300\n"));
    assert_eq!(st["agent"]["conns"][0]["turns"][0]["running"], true, "the turn goes on");
    assert_eq!(sel(&st).2, "");
    assert_eq!(input(&st), "abc");
}

#[test]
fn copy_cut_and_paste_round_trip_through_the_clipboard() {
    let e = plain_env();
    let base = format!("{OPEN_CLAUDE}{SETUP}");
    assert_eq!(pasted(&e, &format!("{base}key ctrl+shift+left\nkey ctrl+c\n")), "world");
    let st = go(&e, &format!("{base}key ctrl+shift+left\nkey ctrl+x\n"));
    assert_eq!(input(&st), "hello brave ");
    let st = go(&e, &format!("{base}key ctrl+shift+left\nkey ctrl+x\nkey home\nkey ctrl+v\n"));
    assert_eq!(input(&st), "worldhello brave ");
    // paste replaces the selection
    let st = go(&e, &format!("{base}key ctrl+shift+left\nkey ctrl+c\nkey ctrl+a\nkey ctrl+v\n"));
    assert_eq!(input(&st), "world");
}

#[test]
fn typing_backspace_and_delete_replace_or_remove_the_selection() {
    let e = plain_env();
    let base = format!("{OPEN_CLAUDE}{SETUP}");
    let st = go(&e, &format!("{base}key ctrl+shift+left\ntype X\n"));
    assert_eq!(input(&st), "hello brave X");
    assert_eq!(sel(&st), (13, 13, String::new()));
    let st = go(&e, &format!("{base}key ctrl+shift+left\nkey backspace\n"));
    assert_eq!(input(&st), "hello brave ");
    let st = go(&e, &format!("{base}key ctrl+shift+left\nkey delete\n"));
    assert_eq!(input(&st), "hello brave ");
    let st = go(&e, &format!("{base}key ctrl+backspace\n"));
    assert_eq!(input(&st), "hello brave ", "Ctrl+Backspace removes a word");
    let st = go(&e, &format!("{base}key ctrl+a\ntext Y\n"));
    assert_eq!(input(&st), "Y", "text from an input method replaces it too");
}

#[test]
fn a_selection_edit_is_one_undo_step() {
    let e = plain_env();
    let base = format!("{OPEN_CLAUDE}{SETUP}");
    let st = go(&e, &format!("{base}key ctrl+shift+left\ntype X\nkey ctrl+z\n"));
    assert_eq!(input(&st), "hello brave world");
    assert_eq!(sel(&st).2, "world", "the selection comes back with the text");
    let st = go(&e, &format!("{base}key ctrl+shift+left\ntype X\nkey ctrl+z\nkey ctrl+shift+z\n"));
    assert_eq!(input(&st), "hello brave X");
    let st = go(&e, &format!("{base}key ctrl+a\nkey ctrl+x\nkey ctrl+z\n"));
    assert_eq!(input(&st), "hello brave world", "a cut undoes in one step");
}

#[test]
fn enter_still_sends_and_shift_enter_still_inserts_a_line() {
    let e = plain_env();
    let st = go(&e, &format!("{OPEN_CLAUDE}text hello\nkey ctrl+a\nkey enter\n{}", turn_done(0)));
    assert_eq!(input(&st), "", "Enter sent the text, selection or not");
    assert!(st["agent"]["conns"][0]["transcript"].to_string().contains("hello"), "{st}");
    let st = go(&e, &format!("{OPEN_CLAUDE}text one two\nkey ctrl+shift+left\nkey shift+enter\n"));
    assert_eq!(input(&st), "one \n", "Shift+Enter replaces the selection with a line break");
}

#[test]
fn up_and_down_still_recall_history_but_never_through_a_selection() {
    let e = plain_env();
    let first = format!("{OPEN_CLAUDE}cmd workbench.action.chat.submit {{\"text\": \"earlier\"}}\n{}", turn_done(0));
    let st = go(&e, &format!("{first}key up\n"));
    assert_eq!(input(&st), "earlier", "Up recalls");
    let st = go(&e, &format!("{first}text abc\nkey ctrl+a\nkey up\n"));
    assert_eq!(input(&st), "abc", "Up with a selection collapses it, it does not recall");
    let st = go(&e, &format!("{first}text abc\nkey shift+left\nkey shift+up\n"));
    assert_eq!(input(&st), "abc", "Shift+Up selects");
    assert_eq!(sel(&st).2, "abc");
}

#[test]
fn the_at_picker_and_slash_commands_work_after_a_selection_edit() {
    let e = plain_env();
    let st = go(&e, &format!("{OPEN_CLAUDE}text some words\nkey ctrl+a\ntext @\nwait 300\n"));
    assert_eq!(input(&st), "", "@ opens the file picker and is not typed");
    assert!(!st["quickInput"].is_null(), "the picker is open: {}", st["quickInput"]);
    let st = go(&e, &format!("{OPEN_CLAUDE}text some words\nkey ctrl+a\ntext /\nwait 300\n"));
    assert_eq!(input(&st), "/");
    assert!(st["agent"]["slash"]["items"].as_array().is_some_and(|a| !a.is_empty()) || st["agent"]["slash"]["cards"].is_number(), "{}", st["agent"]["slash"]);
}

#[test]
fn the_dump_names_the_selection() {
    let e = plain_env();
    let st = go(&e, &format!("{OPEN_CLAUDE}{SETUP}key shift+left\n"));
    assert_eq!(st["chat"]["composer"]["selection"], json!({"start": 16, "end": 17, "text": "d"}));
}

#[test]
fn a_selection_costs_no_wake_no_redraw_and_no_timer_while_idle() {
    let e = plain_env();
    let s = format!("{OPEN_CLAUDE}{SETUP}key ctrl+a\nsettle\nwait 500\n{}wait 3000\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(b["chat"]["composer"]["selection"]["text"], "hello brave world");
    assert_eq!(a["wakes"], b["wakes"], "the selection woke the UI");
    assert_eq!(a["redraws"], b["redraws"], "the selection (or its caret) redraws on its own");
    assert_eq!(b["timers"], a["timers"], "a timer is armed: {}", b["timers"]);
}
