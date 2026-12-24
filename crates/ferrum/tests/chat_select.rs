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
    // (updated for 9c76327b / c9c12deb: `@` is typed and opens the inline popup at the caret, no
    // Quick Pick; the selection it replaced is gone either way)
    assert_eq!(input(&st), "@", "@ replaced the selection and is typed");
    assert_eq!(st["agent"]["view"]["at"]["open"], true, "the @ popup is open: {}", st["agent"]["view"]["at"]);
    assert_eq!(st["agent"]["view"]["at"]["query"], "", "nothing typed after the @ yet: {}", st["agent"]["view"]["at"]);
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

// ------------------------------------------------------------------ the conversation

const HELLO: &str = "cmd workbench.action.chat.submit {\"text\": \"hello user\"}\n";

/// A chat with the user's "hello user" answered by `reply`, laid out.
fn chat_env(reply: &str) -> Env {
    claude_env(json!({"turns": [[{"text": reply}]]}))
}

fn chat_setup() -> String {
    format!("{OPEN_CLAUDE}{HELLO}{}settle\nwait 400\nsettle\n", turn_done(0))
}

/// The painted lines of selectable text after `setup`: (row, text, x of each char boundary, y).
fn lines_of(st: &Value) -> Vec<(String, String, Vec<f64>, f64)> {
    st["chat"]["transcript"]["lines"]
        .as_array()
        .unwrap_or_else(|| panic!("no painted lines: {}", st["chat"]["transcript"]))
        .iter()
        .map(|l| (l["row"].as_str().unwrap().to_string(), l["text"].as_str().unwrap().to_string(), l["xs"].as_array().unwrap().iter().map(f).collect(), f(&l["rect"][1]) + f(&l["rect"][3]) / 2.0))
        .collect()
}

fn find<'a>(ls: &'a [(String, String, Vec<f64>, f64)], text: &str) -> &'a (String, String, Vec<f64>, f64) {
    ls.iter().find(|l| l.1 == text).unwrap_or_else(|| panic!("no line {text:?} in {:?}", ls.iter().map(|l| &l.1).collect::<Vec<_>>()))
}

/// The point of byte `i` of a line (a little to its right, inside the glyph).
fn pt(l: &(String, String, Vec<f64>, f64), byte: usize) -> String {
    let k = l.1.char_indices().position(|(b, _)| b == byte).unwrap_or(l.1.chars().count());
    let x = l.2[k] + if k + 1 < l.2.len() { 1.0 } else { 0.0 };
    format!("{} {}", x, l.3)
}

fn tsel(st: &Value) -> Value {
    st["chat"]["transcript"]["selection"].clone()
}

fn seltext(st: &Value) -> String {
    tsel(st)["text"].as_str().unwrap_or("").to_string()
}

#[test]
fn a_drag_inside_one_reply_selects_its_text() {
    let e = chat_env("alpha beta gamma delta");
    let setup = chat_setup();
    let ls = lines_of(&go(&e, &setup));
    let r = find(&ls, "alpha beta gamma delta");
    let st = go(&e, &format!("{setup}drag {} {}\n", pt(r, 6), pt(r, 16)));
    assert_eq!(seltext(&st), "beta gamma", "{}", tsel(&st));
    // a click without movement clears it
    let st = go(&e, &format!("{setup}drag {} {}\nclick {}\n", pt(r, 6), pt(r, 16), pt(r, 2)));
    assert_eq!(tsel(&st), Value::Null);
}

#[test]
fn a_drag_across_a_user_message_and_a_reply_selects_both() {
    let e = chat_env("alpha beta gamma delta");
    let setup = chat_setup();
    let ls = lines_of(&go(&e, &setup));
    let (u, r) = (find(&ls, "hello user"), find(&ls, "alpha beta gamma delta"));
    let st = go(&e, &format!("{setup}drag {} {}\n", pt(u, 6), pt(r, 5)));
    assert_eq!(seltext(&st), "user\n\nalpha", "{}", tsel(&st));
    // backwards too
    let st = go(&e, &format!("{setup}drag {} {}\n", pt(r, 5), pt(u, 6)));
    assert_eq!(seltext(&st), "user\n\nalpha");
}

#[test]
fn double_click_selects_a_word_and_triple_click_a_paragraph() {
    let e = chat_env("first para here\n\nsecond para there");
    let setup = chat_setup();
    let ls = lines_of(&go(&e, &setup));
    let a = find(&ls, "first para here");
    let st = go(&e, &format!("{setup}dblclick {}\n", pt(a, 7)));
    assert_eq!(seltext(&st), "para");
    let st = go(&e, &format!("{setup}tripleclick {}\n", pt(a, 7)));
    assert_eq!(seltext(&st), "first para here");
}

#[test]
fn ctrl_c_copies_exactly_the_shown_text_and_ctrl_a_selects_the_conversation() {
    let e = chat_env("- one\n- two\n\n# Head\n\n```\nfn a() {\n    b();\n}\n```");
    let setup = chat_setup();
    let ls = lines_of(&go(&e, &setup));
    let u = find(&ls, "hello user");
    let want = "hello user\n\n\u{2022} one\n\u{2022} two\n\nHead\n\nfn a() {\n    b();\n}";
    // a click on the text gives the conversation the keys; Ctrl+A selects all of it
    let all = format!("{setup}click {}\nkey ctrl+a\n", pt(u, 2));
    let st = go(&e, &all);
    assert_eq!(seltext(&st), want, "{}", tsel(&st));
    assert_eq!(pasted(&e, &format!("{all}key ctrl+c\n")), want);
    // a drag over part of it
    let r = find(&ls, "fn a() {");
    let l2 = find(&ls, "    b();");
    assert_eq!(pasted(&e, &format!("{setup}drag {} {}\nkey ctrl+c\n", pt(r, 3), pt(l2, 8))), "a() {\n    b();");
    // Escape clears
    let st = go(&e, &format!("{all}key escape\n"));
    assert_eq!(tsel(&st), Value::Null);
}

#[test]
fn what_is_copied_is_what_is_shown_hidden_characters_stay_revealed() {
    let e = chat_env("abc\u{202e}def");
    let setup = chat_setup();
    let st = go(&e, &setup);
    let ls = lines_of(&st);
    let shown = ls.iter().find(|l| l.1.starts_with("abc") && l.1 != "hello user").unwrap().clone();
    assert!(!shown.1.contains('\u{202e}'), "the chat shows the character as a code: {:?}", shown.1);
    let u = find(&ls, "hello user");
    let copied = pasted(&e, &format!("{setup}click {}\nkey ctrl+a\nkey ctrl+c\n", pt(u, 2)));
    assert!(!copied.contains('\u{202e}'), "{copied:?}");
    assert_eq!(copied, format!("hello user\n\n{}", shown.1));
}

#[test]
fn a_width_change_keeps_the_selection_on_the_same_text() {
    let e = chat_env("alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau");
    let setup = chat_setup();
    let ls = lines_of(&go(&e, &setup));
    let r = ls.iter().find(|l| l.1.starts_with("alpha")).unwrap();
    let st = go(&e, &format!("{setup}drag {} {}\n", pt(r, 6), pt(r, 16)));
    let before = seltext(&st);
    assert_eq!(before, "beta gamma");
    let st = go(&e, &format!("{setup}drag {} {}\nresize 700 700\nsettle\nwait 300\nsettle\n", pt(r, 6), pt(r, 16)));
    assert_eq!(seltext(&st), before, "{}", tsel(&st));
    assert_eq!(tsel(&st)["anchor"], tsel(&go(&e, &format!("{setup}drag {} {}\n", pt(r, 6), pt(r, 16))))["anchor"], "the same positions in the model");
}

#[test]
fn a_code_block_has_a_copy_button_under_the_pointer_that_copies_its_exact_text() {
    let e = chat_env("```\nfn a() {\n    b();\n}\n```");
    let setup = chat_setup();
    let st = go(&e, &setup);
    let b = &st["chat"]["transcript"]["codeBlocks"][0];
    let (cx, cy) = (f(&b[0]) + f(&b[2]) / 2.0, f(&b[1]) + f(&b[3]) / 2.0);
    let has_copy = |st: &Value| st["agent"]["view"]["acts"].as_array().unwrap().iter().filter(|a| a["act"].as_str().unwrap().starts_with("Copy(\"fn a()")).count();
    assert_eq!(has_copy(&st), 0, "no button until the pointer is over the block");
    let hover = format!("{setup}move {cx} {cy}\nsettle\n");
    let st = go(&e, &hover);
    assert_eq!(has_copy(&st), 1, "the button shows under the pointer");
    let i = st["agent"]["view"]["acts"].as_array().unwrap().iter().position(|a| a["act"].as_str().unwrap().starts_with("Copy(\"fn a()")).unwrap();
    assert_eq!(pasted(&e, &format!("{hover}click-at /agent/view/acts/{i}/rect\n")), "fn a() {\n    b();\n}");
}

#[test]
fn the_right_click_menu_has_copy_copy_message_and_select_all() {
    let e = chat_env("alpha **beta** gamma");
    let setup = chat_setup();
    let ls = lines_of(&go(&e, &setup));
    let r = find(&ls, "alpha beta gamma");
    let st = go(&e, &format!("{setup}rclick {}\n", pt(r, 3)));
    assert_eq!(st["contextMenu"], json!(["Copy", "Copy message", "Select all"]));
    assert_eq!(st["popupMenu"]["disabled"], json!([0]), "Copy is dimmed with nothing selected");
    // with a selection it is enabled
    let sel = format!("{setup}drag {} {}\n", pt(r, 6), pt(r, 10));
    let st = go(&e, &format!("{sel}rclick {}\n", pt(r, 3)));
    assert_eq!(st["popupMenu"]["disabled"], json!([]));
    assert_eq!(pasted(&e, &format!("{sel}rclick {}\nclick-at /popupMenu/rows/0\n", pt(r, 3))), "beta");
    // Copy message: the reply as its Markdown source
    assert_eq!(pasted(&e, &format!("{setup}rclick {}\nclick-at /popupMenu/rows/1\n", pt(r, 3))), "alpha **beta** gamma");
    // Select all
    let st = go(&e, &format!("{setup}rclick {}\nclick-at /popupMenu/rows/2\n", pt(r, 3)));
    assert_eq!(seltext(&st), "hello user\n\nalpha beta gamma");
    // a dimmed Copy does nothing when clicked
    let st = go(&e, &format!("{setup}rclick {}\nclick-at /popupMenu/rows/0\n", pt(r, 3)));
    assert!(!st["contextMenu"].is_null(), "the menu stays open on a dimmed item");
}

#[test]
fn a_click_without_movement_on_a_tool_row_toggles_it_and_a_drag_from_it_does_not() {
    let tool = json!({"emit": {"type": "assistant", "message": {"id": "m1", "role": "assistant", "content": [{"type": "tool_use", "id": "tu1", "name": "Bash", "input": {"command": "ls"}}]}, "parent_tool_use_id": null, "session_id": "$SID"}});
    let e = claude_env(json!({"turns": [[{"text": "before the tool"}, tool, {"text": "after the tool"}]]}));
    let setup = chat_setup();
    let st = go(&e, &setup);
    let row = st["chat"]["tools"][0]["row"].clone();
    assert_eq!(st["chat"]["tools"][0]["expanded"], false);
    let (x, y) = (f(&row[0]) + 30.0, f(&row[1]) + f(&row[3]) / 2.0);
    let st = go(&e, &format!("{setup}click {x} {y}\n"));
    assert_eq!(st["chat"]["tools"][0]["expanded"], true, "a click toggles it");
    let ls = lines_of(&go(&e, &setup));
    let a = find(&ls, "after the tool");
    let st = go(&e, &format!("{setup}drag {x} {y} {}\n", pt(a, 5)));
    assert_eq!(st["chat"]["tools"][0]["expanded"], false, "a drag from the row does not toggle it");
}

#[test]
fn a_drag_over_a_permission_card_never_presses_its_buttons() {
    let ask = json!({"subtype": "can_use_tool", "tool_name": "Bash", "tool_use_id": "tb", "input": {"command": "ls"}});
    let e = claude_env(json!({"turns": [[{"text": "alpha beta gamma"}, {"ask": ask, "id": "r1", "allow": [{"text": "allowed"}], "deny": [{"text": "refused"}]}]]}));
    let setup = format!("{OPEN_CLAUDE}{HELLO}wait-for 20000 /agent/cards >= 1\nsettle\nwait 400\nadvance 600\nsettle\n");
    let st = go(&e, &setup);
    let acts = st["agent"]["view"]["acts"].as_array().unwrap();
    let allow = acts.iter().find(|a| a["act"].as_str().unwrap().contains("AllowOnce")).unwrap_or_else(|| panic!("no allow button: {acts:?}"))["rect"].clone();
    let (bx, by) = (f(&allow[0]) + f(&allow[2]) / 2.0, f(&allow[1]) + f(&allow[3]) / 2.0);
    let ls = lines_of(&st);
    let a = find(&ls, "alpha beta gamma");
    // from text onto Allow: selects the text, presses nothing
    let st = go(&e, &format!("{setup}drag {} {bx} {by}\nwait 300\n", pt(a, 6)));
    assert_eq!(st["agent"]["cards"].as_array().unwrap().len(), 1, "the card still waits");
    assert!(st["agent"]["cards"][0]["answer"].is_null(), "{}", st["agent"]["cards"][0]);
    assert!(seltext(&st).starts_with("beta"), "{}", tsel(&st));
    // from Allow onto text: selects nothing, presses nothing
    let st = go(&e, &format!("{setup}drag {bx} {by} {}\nwait 300\n", pt(a, 6)));
    assert!(st["agent"]["cards"][0]["answer"].is_null(), "{}", st["agent"]["cards"][0]);
    assert_eq!(tsel(&st), Value::Null);
}

#[test]
fn a_selection_in_the_conversation_costs_no_wake_no_redraw_and_no_timer_while_idle() {
    let e = chat_env("alpha beta gamma");
    // idle = after the turn and its grace period (the folder comparison of the turn ran)
    let setup = format!("{}wait-for 10000 /agent/conns/0/turns/0/scanned == true\nsettle\nwait 500\n", chat_setup());
    let ls = lines_of(&go(&e, &setup));
    let r = find(&ls, "alpha beta gamma");
    let s = format!("{setup}drag {} {}\nsettle\nwait 500\n{}wait 3000\n{}", pt(r, 0), pt(r, 10), dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(seltext(&b), "alpha beta");
    assert_eq!(a["wakes"], b["wakes"]);
    assert_eq!(a["redraws"], b["redraws"]);
    assert_eq!(b["timers"], a["timers"], "{}", b["timers"]);
}

/// With `FERRUM_SHOTS=dir` set: PNGs of the selection (box, conversation, menu, code block's
/// button) in each theme at 1x and 2x. Without it this test does nothing.
#[test]
fn screenshots_when_asked_for() {
    let Some(dir) = std::env::var_os("FERRUM_SHOTS").map(std::path::PathBuf::from) else { return };
    std::fs::create_dir_all(&dir).unwrap();
    for (theme, tag) in [("Ferrum Dark", "dark"), ("Ferrum Light", "light"), ("Ferrum Forge", "forge"), ("Ferrum Oxide", "oxide")] {
        let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code", "workbench.colorTheme": theme}));
        let bin = e.root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(FAKE_CLAUDE, bin.join("claude")).unwrap();
        let reply = "Here is the plan. I will change the greeting and keep the rest as it is.\n\n```rust\nfn main() {\n    println!(\"hello\");\n}\n```\n\nThat is all.";
        std::fs::write(bin.join("claude.json"), json!({"turns": [[{"text": reply}]]}).to_string()).unwrap();
        let setup = chat_setup();
        let st = {
            let s = format!("{setup}{}", dump(&e, "end.json"));
            let (code, out) = run(&e, &s, &[&p(&e.ws), "--size", "900x720"]);
            assert_eq!(code, 0, "{out}");
            state(&e, "end.json")
        };
        let ls = lines_of(&st);
        let (u, a, z) = (find(&ls, "hello user"), find(&ls, "Here is the plan. I will change the greeting and keep"), find(&ls, "That is all."));
        let b = &st["chat"]["transcript"]["codeBlocks"][0];
        let (bx, by) = (f(&b[0]) + f(&b[2]) / 2.0, f(&b[1]) + f(&b[3]) / 2.0);
        let boxr = &st["chat"]["composer"]["textRect"];
        let (tx, ty) = (f(&boxr[0]) + 40.0, f(&boxr[1]) + 9.0);
        for scale in ["1", "2"] {
            let shots = [
                ("box", format!("click {tx} {ty}\ntext some words in the message box\nkey ctrl+shift+left\nkey ctrl+shift+left\n")),
                ("conversation", format!("drag {} {}\n", pt(u, 6), pt(z, 7))),
                ("menu", format!("drag {} {}\nrclick {}\n", pt(a, 8), pt(a, 40), pt(a, 20))),
                ("code", format!("move {bx} {by}\n")),
            ];
            for (name, steps) in shots {
                let out = dir.join(format!("{tag}-{scale}x-{name}.png"));
                let script = format!("{setup}{steps}settle\nwait 200\nshot {}\n", out.display());
                std::fs::write(e.root.join("shots.txt"), &script).unwrap();
                let o = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"))
                    .args(["--size", "900x720", "--scale", scale, "--script"])
                    .arg(e.root.join("shots.txt"))
                    .arg(&e.ws)
                    .env("FERRUM_CONFIG_DIR", &e.cfg)
                    .env("FERRUM_STATE_DIR", e.root.join("state"))
                    .env("FERRUM_LOG", "warn")
                    .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                    .output()
                    .unwrap();
                assert!(o.status.success(), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            }
        }
    }
}

const TABLE_REPLY: &str = "Results:\n\n| Start (UTC) | Source location | Notes |\n|---|:---:|---:|\n| 2026-12-01 08:00 | S11E25 | **ok** |\n| 2026-12-01 12:00 | S11E26 | see [log](http://x) |\n\nThat is all.";

#[test]
fn a_table_in_an_answer_is_laid_out_as_a_grid_inside_the_message() {
    let e = chat_env(TABLE_REPLY);
    let st = go(&e, &chat_setup());
    let tables = st["chat"]["tables"].as_array().unwrap_or_else(|| panic!("no tables: {}", st["chat"]));
    assert_eq!(tables.len(), 1, "{tables:?}");
    let t = &tables[0];
    assert_eq!((t["rows"].as_u64(), t["cols"].as_u64()), (Some(2), Some(3)));
    let r = &t["rect"];
    assert!(f(&r[2]) > 100.0 && f(&r[3]) > 60.0, "{r}");
    // the cells are painted lines of selectable text inside the table's rect, a row to a
    // line of the grid, the paragraph after it below it
    let ls = lines_of(&st);
    let (a, b, last) = (find(&ls, "S11E25"), find(&ls, "S11E26"), find(&ls, "That is all."));
    assert!(a.3 >= f(&r[1]) && a.3 <= f(&r[1]) + f(&r[3]), "{a:?} in {r}");
    assert!(b.3 > a.3 && last.3 > f(&r[1]) + f(&r[3]), "rows in order, text below");
    assert_eq!(find(&ls, "2026-12-01 08:00").3, a.3, "the cells of a row share a line");
    // a narrow window wraps the cells instead of running past the message
    let st = go(&e, &format!("{}resize 520 700\nsettle\nwait 300\nsettle\n", chat_setup()));
    let t = &st["chat"]["tables"][0];
    let r = &t["rect"];
    assert!(f(&r[0]) + f(&r[2]) <= 520.0, "{r}");
    assert_eq!(t["cols"].as_u64(), Some(3));
}

#[test]
fn dragging_across_a_table_copies_its_rows_with_cells_split_by_tabs() {
    let e = chat_env(TABLE_REPLY);
    let setup = chat_setup();
    let ls = lines_of(&go(&e, &setup));
    let (head, last) = (find(&ls, "Start (UTC)"), find(&ls, "That is all."));
    let copied = pasted(&e, &format!("{setup}drag {} {}\nkey ctrl+c\n", pt(head, 0), pt(last, 4)));
    assert!(copied.contains("Start (UTC)\tSource location\tNotes\n2026-12-01 08:00\tS11E25\tok\n"), "{copied:?}");
}

/// With `FERRUM_SHOTS=dir` set: a PNG of an answer with a table (wide and narrow window) in
/// both themes. Without it this test does nothing.
#[test]
fn table_screenshots_when_asked_for() {
    let Some(dir) = std::env::var_os("FERRUM_SHOTS").map(std::path::PathBuf::from) else { return };
    std::fs::create_dir_all(&dir).unwrap();
    for (theme, tag) in [("Default Dark Modern", "dark"), ("Default Light Modern", "light")] {
        let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code", "workbench.colorTheme": theme}));
        let bin = e.root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(FAKE_CLAUDE, bin.join("claude")).unwrap();
        std::fs::write(bin.join("claude.json"), json!({"turns": [[{"text": TABLE_REPLY}]]}).to_string()).unwrap();
        for size in ["900x720", "560x720"] {
            let shot = dir.join(format!("table-{tag}-{size}.png"));
            std::fs::write(e.root.join("shots.txt"), format!("{}settle\nwait 200\nshot {}\n", chat_setup(), shot.display())).unwrap();
            let o = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"))
                .args(["--size", size, "--script"])
                .arg(e.root.join("shots.txt"))
                .arg(&e.ws)
                .env("FERRUM_CONFIG_DIR", &e.cfg)
                .env("FERRUM_STATE_DIR", e.root.join("state"))
                .env("FERRUM_LOG", "warn")
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .output()
                .unwrap();
            assert!(o.status.success(), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            assert!(shot.exists());
        }
    }
}
