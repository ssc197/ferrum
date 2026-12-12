//! Terminal agents, the chat's body:
//! the body of a terminal chat is the program's terminal, keys and pastes go
//! to the program, the strip says what Ferrum does not do, and the buttons of an exited chat
//! start it again only after a focus move.
//!
//! Every program is the fake terminal agent (`ferrum-fake-term-agent`); nothing here starts a real
//! agent. What a program received is written to a file by its own `read-bytes` step.
#![cfg(unix)]

mod term_env;

use serde_json::{Value, json};
use std::path::Path;
use term_env::*;

const TITLE: &str = "Start Fake CLI (terminal agent) in this folder?";

/// The strip's text, the whole of it.
const STRIP: &str = "Terminal agent \u{b7} type in the terminal above \u{b7} Ferrum does not see or control what it does. Learn more";

fn resolved() -> &'static str {
    "wait-for 20000 /agent/terminal/agents/0/state != \"checking\"\n"
}

/// Read the dialog's list to its end with the wheel, then click Start after its guard.
fn read_and_start() -> String {
    format!("advance 500\n{}advance 500\nclick-at /modal/rects/0\nsettle\n", "scroll-at /modal/summary/listRect 20\nsettle\n".repeat(3))
}

const GATE_START: &str = "wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\nadvance 500\nclick-at /modal/rects/0\nsettle\n";

/// Open the chat view, start the default fake (the first-run dialog, the folder's question)
/// and wait for it to run.
fn open() -> String {
    open_until("running")
}

/// [`open`] for a program that may be gone before the script looks (`state`: what to wait for).
fn open_until(state: &str) -> String {
    format!(
        "cmd workbench.action.chat.open\n{}cmd agent.test.welcome {{\"do\": \"pick\", \"agent\": \"term:fake\"}}\nwait-for 20000 /modal/message == \"{TITLE}\"\nsettle\n{}{GATE_START}wait-for 60000 /agent/terminal/chats/0/state == \"{state}\"\nsettle\n",
        resolved(),
        read_and_start()
    )
}

fn term(st: &Value) -> &Value {
    &st["chat"]["terminal"]
}

fn chats(st: &Value) -> &Vec<Value> {
    st["agent"]["terminal"]["chats"].as_array().expect("/agent/terminal/chats")
}

fn spawns(st: &Value) -> u64 {
    st["agent"]["terminal"]["counts"]["spawns"].as_u64().expect("counts.spawns")
}

fn set_script(e: &Env, text: &str) {
    std::fs::write(&e.fake_script, text).unwrap();
}

/// The hex a `read-bytes` step wrote, within the deadline.
fn bytes_of(file: &Path) -> String {
    wait_file(file).unwrap_or_else(|| panic!("the program did not receive its bytes ({})", file.display()))
}

fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

/// The text the hostile clipboard holds: ESC, a C1 control, a bidi override, a zero-width space,
/// the C1 "next line" and the letters that must survive.
fn hostile() -> String {
    "a\u{1b}[31mb\u{9b}c\u{202e}d\u{200b}e\u{85}f".to_string()
}

/// What is left of it.
const CLEAN: &str = "a[31mbcdef";

/// The fake's first steps for a test that types or pastes: the terminal in raw
/// mode for the whole run, then the marker [`WAIT_READY`] waits for, so no key arrives while the
/// program is still in cooked mode (where Ctrl+C is a signal).
const READY: &str = "raw\nprint fake-ready\\n\n";
/// [`READY`] for a paste: bracketed paste is asked for before the marker, so Ferrum has read
/// the request when the test sees the marker.
const READY_BRACKETED: &str = "raw\nprint \\e[?2004h\nprint fake-ready\\n\n";
/// The marker of [`READY`] / [`READY_BRACKETED`] is on the chat's screen.
const WAIT_READY: &str = "wait-for 20000 /chat/terminal/screen contains \"fake-ready\"\nsettle\n";

#[test]
fn the_chat_body_shows_the_programs_screen() {
    let e = env();
    set_script(&e, "print hello-from-the-fake\\n\nread-key\n");
    let st = run(&e, &format!("{}wait-for 20000 /chat/terminal/screen contains \"hello-from-the-fake\"\nsettle\n", open()));
    // the body is the terminal: no composer, no input line of the terminal's own
    assert!(st["chat"]["composer"].is_null(), "{}", st["chat"]);
    assert!(st["chat"]["terminal"].is_object(), "{}", st["chat"]);
    assert!(term(&st)["input"].is_null());
    assert!(term(&st)["screen"].as_str().unwrap().contains("hello-from-the-fake"));
    // no composer part is registered as an action of a terminal chat
    // the acts are at /agent/view/acts (the old paths did not exist, so nothing was checked)
    let acts = st["agent"]["view"]["acts"].as_array().expect("/agent/view/acts");
    assert!(!acts.is_empty(), "the header's acts are registered: {}", st["agent"]["view"]);
    for a in acts {
        let name = a["act"].as_str().unwrap_or("");
        assert!(!["Send", "Stop", "Attach", "Gauge", "Mode", "Model", "Input"].iter().any(|n| name.contains(n)), "{name}");
    }
    // the dump names the terminal chat's agent, not the ACP agent behind it
    assert_eq!(st["chat"]["agent"], "term:fake", "{}", st["chat"]["agent"]);
    let rect = &term(&st)["rect"];
    assert!(rect[2].as_f64().unwrap() > 50.0 && rect[3].as_f64().unwrap() > 50.0, "{rect}");
    no_canary(&st);
}

#[test]
fn keys_go_to_the_program() {
    let e = env();
    let got = e.dir.path().join("keys");
    // the keys are typed once the program is in raw mode
    set_script(&e, &format!("{READY}read-bytes 8 {}\nread-key\n", got.display()));
    // a, b, Tab, Escape, Up, Ctrl+C: the program gets them raw (it is the terminal's, not Ferrum's, Tab)
    run(&e, &format!("{}{WAIT_READY}type ab\nkey tab\nkey escape\nkey up\nkey ctrl+c\nsettle\n", open()));
    assert_eq!(bytes_of(&got), "6162091b1b5b4103");
}

#[test]
fn a_full_screen_program_gets_raw_keys_and_the_size() {
    let e = env();
    let got = e.dir.path().join("raw");
    // application cursor keys on the alternate screen; the program reports its size on each key
    // raw mode and the marker before the first key
    set_script(&e, &format!("{READY}alt on\nprint \\e[?1h\nprint fake-alt-ready\\n\nread-key\nsize\nread-bytes 3 {}\nread-key\nsize\nread-key\n", got.display()));
    let st = run(
        &e,
        &format!(
            "{}wait-for 20000 /chat/terminal/screen contains \"fake-alt-ready\"\nsettle\ntype x\nwait-for 20000 /chat/terminal/screen contains \"size:\"\nkey up\nresize 900 640\nsettle\nwait-for 20000 /agent/terminal/chats/0/cols != 0\nsettle\ntype y\nwait-for 20000 /chat/terminal/screen contains \"bytes:\"\nsettle\n",
            open()
        ),
    );
    // Up with application cursor keys on is ESC O A
    assert_eq!(bytes_of(&got), "1b4f41");
    let screen = term(&st)["screen"].as_str().unwrap().to_string();
    let c = &chats(&st)[0];
    let (cols, rows) = (c["cols"].as_u64().unwrap(), c["rows"].as_u64().unwrap());
    assert!(cols > 2 && rows > 1, "{c}");
    // the last size the program printed is the one the terminal has now
    let sizes: Vec<&str> = screen.lines().filter(|l| l.starts_with("size:")).collect();
    assert_eq!(sizes.len(), 2, "{screen}");
    assert_eq!(sizes[1], format!("size:{cols}x{rows}"), "{screen}");
    // the window got smaller: the terminal followed
    assert_ne!(sizes[0], sizes[1], "the size did not follow the window: {screen}");
}

#[test]
fn paste_is_bracketed_and_stripped() {
    // bracketed: ESC and the C1 controls and the invisible characters are gone, the brackets stay
    let e = env();
    let got = e.dir.path().join("bracketed");
    let want = format!("\u{1b}[200~{CLEAN}\u{1b}[201~");
    // the paste waits for the marker printed after bracketed paste was asked for
    set_script(&e, &format!("{READY_BRACKETED}read-bytes {} {}\nread-key\n", want.len(), got.display()));
    run(&e, &format!("{}{WAIT_READY}clipboard-text {}\ncmd workbench.action.terminal.paste\nsettle\n", open(), hostile()));
    assert_eq!(bytes_of(&got), hex(&want));
    // not bracketed: the same text, newlines as the terminal's Enter; nothing of ESC reaches the program
    let e2 = env();
    let got2 = e2.dir.path().join("plain");
    let want2 = format!("{CLEAN}\r{CLEAN}");
    // raw mode and the marker before the paste
    set_script(&e2, &format!("{READY}read-bytes {} {}\nread-key\n", want2.len(), got2.display()));
    run(&e2, &format!("{}{WAIT_READY}clipboard-text {}\\n{}\ncmd workbench.action.terminal.paste\nsettle\n", open(), hostile(), hostile()));
    assert_eq!(bytes_of(&got2), hex(&want2));
}

#[test]
fn send_text_goes_through_the_paste_path() {
    let e = env();
    let got = e.dir.path().join("sent");
    let want = format!("\u{1b}[200~{CLEAN}\u{1b}[201~");
    // the text is sent once bracketed paste was asked for
    set_script(&e, &format!("{READY_BRACKETED}read-bytes {} {}\nread-key\n", want.len(), got.display()));
    run(&e, &format!("{}{WAIT_READY}chat-term-send {}\nsettle\n", open(), hostile()));
    assert_eq!(bytes_of(&got), hex(&want));
}

#[test]
fn copy_takes_the_selection() {
    let e = env();
    let got = e.dir.path().join("pasted");
    // raw mode before the text the test waits for (that text is the marker)
    set_script(&e, &format!("raw\nprint pick-this-text\nread-bytes 14 {}\nread-key\n", got.display()));
    let st = run(
        &e,
        &format!(
            "{}wait-for 20000 /chat/terminal/screen contains \"pick-this-text\"\nclipboard-text the-old-clipboard\ncmd workbench.action.terminal.selectAll\nsettle\ncmd workbench.action.terminal.copySelection\nsettle\ncmd workbench.action.terminal.paste\nsettle\n",
            open()
        ),
    );
    // the selection is the chat's screen, and the clipboard (pasted back into the program) holds it
    assert!(term(&st)["selection"].as_str().is_some_and(|s| s.contains("pick-this-text")), "{}", term(&st)["selection"]);
    assert_eq!(bytes_of(&got), hex("pick-this-text"));
}

#[test]
fn the_strip_says_where_to_type_and_what_ferrum_does_not_do() {
    let e = env();
    // what was painted is read too
    let painted = e.dir.path().join("painted.json");
    let st = run(&e, &format!("{}settle\ndump-painted {}\n", open(), painted.display()));
    let strip = &term(&st)["strip"];
    assert_eq!(strip["text"], STRIP);
    assert_eq!(strip["name"], "Fake CLI (terminal agent)");
    assert_eq!(strip["mark"]["kind"], "terminal");
    assert_eq!(strip["mark"]["shape"], "terminalWindow");
    assert!(strip["learnMore"].is_array(), "{strip}");
    // the painted line: the name, the statement, "Learn more", on the strip's row; in the side
    // panel the statement is cut with an ellipsis (its tooltip says all of it)
    let body = STRIP.strip_suffix(" Learn more").unwrap();
    let row = strip_row(&painted, term(&st));
    assert_eq!(row.len(), 3, "{row:?}");
    assert_eq!((row[0].as_str(), row[2].as_str()), ("Fake CLI (terminal agent)", "Learn more"), "{row:?}");
    let cut = row[1].strip_suffix('\u{2026}').unwrap_or_else(|| panic!("cut with an ellipsis: {row:?}"));
    assert!(!cut.is_empty() && body.starts_with(cut), "{row:?}");
    // where there is room (Agent Mode: the chat is the window), the whole statement is painted
    let e = env();
    let painted = e.dir.path().join("painted.json");
    let st = run_agent_mode(&e, &format!("{}settle\ndump-painted {}\n", open(), painted.display()));
    let row = strip_row(&painted, term(&st));
    assert_eq!(row, vec!["Fake CLI (terminal agent)".to_string(), body.to_string(), "Learn more".to_string()]);
    assert_eq!(format!("{} {}", row[1], row[2]), STRIP, "the painted line is the whole text");
}

/// The texts painted on the strip's row (the row of its "Learn more", under the terminal of
/// `/chat/terminal` `t`), left to right.
fn strip_row(painted: &Path, t: &Value) -> Vec<String> {
    let p: Value = serde_json::from_str(&std::fs::read_to_string(painted).unwrap()).unwrap();
    let lm = &t["strip"]["learnMore"];
    let (y0, y1) = (lm[1].as_f64().unwrap(), lm[1].as_f64().unwrap() + lm[3].as_f64().unwrap());
    let x0 = t["rect"][0].as_f64().unwrap();
    let mut row: Vec<(f64, String)> = p
        .as_array()
        .expect("painted items")
        .iter()
        .filter(|i| i["kind"] == "text" && i["y"].as_f64().is_some_and(|y| y >= y0 - 1.0 && y < y1) && i["x"].as_f64().is_some_and(|x| x >= x0))
        .map(|i| (i["x"].as_f64().unwrap(), i["text"].as_str().unwrap().to_string()))
        .collect();
    row.sort_by(|a, b| a.0.total_cmp(&b.0));
    row.into_iter().map(|(_, t)| t).collect()
}

#[test]
fn an_empty_started_terminal_shows_the_focus_ring() {
    let e = env();
    let st = run(&e, &open());
    // the program printed nothing; the terminal still has the focus and its 2 px ring
    assert_eq!(term(&st)["screen"], "");
    assert_eq!(term(&st)["focused"], true, "focus={} aux={}", st["focus"], st["layout"]);
    assert_eq!(term(&st)["ring"], true);
}

#[test]
fn an_exited_chat_shows_the_banner_and_start_again() {
    let e = env();
    set_script(&e, "print bye\\n\nexit 3\n");
    let st = run(&e, &open_until("exited"));
    let b = &term(&st)["banner"];
    assert_eq!(b["text"], "Fake CLI (terminal agent) exited with code 3.");
    assert!(b["startAgain"].is_array(), "{b}");
    assert!(b["continue"].is_null(), "no resumeArgs: no Continue: {b}");
    assert!(term(&st)["screen"].as_str().unwrap().contains("bye"), "the screen stays");
    // a click on Start Again starts the program again (a fresh world: the first run asks its questions)
    let e = env();
    set_script(&e, "print bye\\n\nexit 3\n");
    // the click comes after the banner's input guard
    let again = run(&e, &format!("{}advance 500\nclick-at /chat/terminal/banner/startAgain\nsettle\nwait-for 20000 /agent/terminal/counts/spawns >= 2\n", open_until("exited")));
    assert_eq!(spawns(&again), 2, "{}", again["agent"]["terminal"]);
}

#[test]
fn a_key_typed_as_the_program_exits_does_not_start_it_again() {
    let e = env();
    // the fake exits on its first key
    // the keys are typed once the program is in raw mode
    set_script(&e, &format!("{READY}read-key\n"));
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}key a enter enter space\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\nkey enter space enter\nsettle\n",
            open()
        ),
    );
    assert_eq!(spawns(&st), 1, "typed keys started nothing: {}", st["agent"]["terminal"]["counts"]);
    assert_eq!(chats(&st)[0]["state"], "exited");
    assert!(term(&st)["banner"]["focus"].is_null(), "no button has the focus yet: {}", term(&st)["banner"]);
    // after a focus move (Tab) Enter starts it (a fresh world: the first run asks its questions)
    let e = env();
    // raw mode and the marker first; the Tab after the banner's input guard
    set_script(&e, &format!("{READY}read-key\n"));
    let st2 = run(
        &e,
        &format!(
            "{}{WAIT_READY}key a\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\nadvance 500\nkey tab\nsettle\nkey enter\nsettle\nwait-for 20000 /agent/terminal/counts/spawns >= 2\n",
            open()
        ),
    );
    assert_eq!(spawns(&st2), 2, "{}", st2["agent"]["terminal"]);
}

#[test]
fn continue_runs_the_resume_arguments() {
    let e = env();
    let resumed = e.dir.path().join("resumed");
    let second = script_file(&e, &format!("pid-to {}\nread-key\n", resumed.display()));
    set_script(&e, "exit 0\n");
    let agent = json!({ "id": "fake", "name": "Fake CLI", "command": FAKE_TERM, "args": [e.fake_script.to_string_lossy()], "resumeArgs": [second.to_string_lossy()] });
    std::fs::write(&e.user, json!({ "ferrum.agent.terminalAgents": [agent] }).to_string()).unwrap();
    // the click comes after the banner's input guard
    let st = run(&e, &format!("{}advance 500\nclick-at /chat/terminal/banner/continue\nsettle\nwait-for 20000 /agent/terminal/counts/spawns >= 2\n", open_until("exited")));
    assert_eq!(chats(&st)[0]["resumed"], true, "{}", st["agent"]["terminal"]);
    assert!(wait_file(&resumed).is_some(), "Continue did not run the resume arguments: {}", st["agent"]["terminal"]);
}

#[test]
fn a_hidden_chat_does_not_wake_the_window_for_output() {
    let e = env();
    // when told to, the program floods its screen and exits
    // a marker before the line is sent (the line needs cooked mode: no raw step)
    set_script(&e, &format!("print fake-ready\\n\nread-line\n{}exit 0\n", "print flooding-line\\n\n".repeat(300)));
    let before = e.dir.path().join("before.json");
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}click-at /chat/header/tabs/2/rect\nsettle\nwait-for 20000 /agent/terminal/chats/0/visibility == \"Hidden\"\ndump-state {}\nchat-term-send go\\n\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n",
            open(),
            before.display()
        ),
    );
    let was: Value = serde_json::from_str(&std::fs::read_to_string(&before).unwrap()).unwrap();
    assert_eq!(chats(&was)[0]["visibility"], "Hidden");
    let (a, b) = (chats(&was)[0]["wakes"].as_u64().unwrap(), chats(&st)[0]["wakes"].as_u64().unwrap());
    // the exit wakes (it must: one wake), the 300 flushed lines of output do not
    assert!(b - a <= 1, "a hidden chat's output woke the window {} times", b - a);
}

#[test]
fn switching_back_shows_the_screen_again() {
    let e = env();
    set_script(&e, "print still-here-after-the-switch\\n\nread-key\n");
    let away = e.dir.path().join("away.json");
    let st = run(
        &e,
        &format!(
            "{}wait-for 20000 /chat/terminal/screen contains \"still-here\"\nclick-at /chat/header/tabs/2/rect\nsettle\ndump-state {}\nclick-at /chat/header/tabs/0/rect\nsettle\nwait-for 20000 /chat/terminal/screen contains \"still-here-after-the-switch\"\n",
            open(),
            away.display()
        ),
    );
    let was: Value = serde_json::from_str(&std::fs::read_to_string(&away).unwrap()).unwrap();
    assert!(was["chat"]["terminal"].is_null(), "the History tab replaces the terminal: {}", was["chat"]);
    assert_eq!(chats(&was)[0]["state"], "running", "it kept running while it was not shown");
    assert!(term(&st)["screen"].as_str().unwrap().contains("still-here-after-the-switch"));
    assert_eq!(chats(&st)[0]["visibility"], "Visible");
}

#[test]
fn the_terminal_panel_still_works_beside_it() {
    let e = env_with(Value::Null, json!({"terminal.integrated.shell.linux": "/bin/bash", "terminal.integrated.shellArgs.linux": ["--norc", "--noprofile"]}));
    set_script(&e, "print chat-side-screen\\n\nread-key\n");
    let st = run(
        &e,
        &format!(
            "{}cmd workbench.action.terminal.new\nwait-term 20000 $\nclipboard-text echo panel-paste-$((20+22))\\n\ncmd workbench.action.terminal.paste\nkey enter\nwait-term 20000 panel-paste-42\nsettle\n",
            open()
        ),
    );
    // the panel took the paste (the shell ran it); the chat's program got nothing of it
    let screen = term(&st)["screen"].as_str().unwrap_or("");
    assert!(!screen.contains("panel-paste"), "{screen}");
    assert_eq!(chats(&st)[0]["state"], "running");
}

/// An OSC 52 write is refused and said once per chat (not once per write, not once per window).
#[test]
fn an_osc_52_write_is_refused_and_said_once_per_chat() {
    let e = env();
    set_script(&e, "osc 52;c;aGk=\nosc 52;c;aGk=\nprint after-osc52\\n\nread-key\n");
    // a second chat whose program also writes: once per chat tells again (the
    // first notice is cleared in between, as equal toasts coalesce), once per window would not
    let one = e.dir.path().join("one.json");
    let st = run(
        &e,
        &format!(
            "{}wait-for 20000 /chat/terminal/screen contains \"after-osc52\"\nsettle\ndump-state {}\ncmd notifications.clearAll\nsettle\ncmd workbench.action.chat.newChat {{\"agent\": \"claude-code\"}}\nsettle\ncmd agent.test.welcome {{\"do\": \"pick\", \"agent\": \"term:fake\"}}\nwait-for 60000 /agent/terminal/chats/1/state == \"running\"\nwait-for 20000 /chat/terminal/screen contains \"after-osc52\"\nsettle\n",
            open(),
            one.display()
        ),
    );
    let osc52 = |st: &Value| st["notifications"].as_array().unwrap().iter().filter(|t| t.as_str().is_some_and(|t| t.contains("(OSC 52)"))).count();
    let first: Value = serde_json::from_str(&std::fs::read_to_string(&one).unwrap()).unwrap();
    assert_eq!(osc52(&first), 1, "{}", first["notifications"]);
    assert_eq!(chats(&st).len(), 2, "{}", st["agent"]["terminal"]);
    assert_eq!(osc52(&st), 1, "the second chat's program was told on too: {}", st["notifications"]);
}


/// A Tab or Shift+Tab typed for the program as it exits is no focus move: the banner's input
/// guard drops it like every other key, so "Tab, Enter" typed as the program exits starts nothing
/// and opens no header menu. After the guard, Tab then Enter starts it.
#[test]
fn a_tab_typed_as_the_program_exits_does_not_arm_the_banner() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\n"));
    let during = e.dir.path().join("during.json");
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}key a\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\nkey tab enter\nsettle\nkey shift+tab enter\nsettle\ndump-state {}\nadvance 500\nkey tab\nsettle\nkey enter\nsettle\nwait-for 20000 /agent/terminal/counts/spawns >= 2\n",
            open(),
            during.display()
        ),
    );
    let was: Value = serde_json::from_str(&std::fs::read_to_string(&during).unwrap()).unwrap();
    assert_eq!(spawns(&was), 1, "a Tab typed as the program exited armed the banner: {}", was["agent"]["terminal"]["counts"]);
    assert!(term(&was)["banner"]["focus"].is_null(), "no button has the focus: {}", term(&was)["banner"]);
    assert!(was["contextMenu"].is_null() && was["dropdown"].is_null(), "Shift+Tab, Enter opened a header menu: {} {}", was["contextMenu"], was["dropdown"]);
    assert_eq!(term(&was)["focused"], true, "the terminal keeps the keyboard: {}", term(&was));
    assert_eq!(spawns(&st), 2, "after the guard Tab, Enter starts it: {}", st["agent"]["terminal"]);
}

/// The centre of rect `r` (`[x, y, w, h]`) as "x y".
fn centre(r: &Value) -> String {
    let n = |i: usize| r[i].as_f64().unwrap_or_else(|| panic!("a rect: {r}"));
    format!("{} {}", n(0) + n(2) * 0.5, n(1) + n(3) * 0.5)
}

/// A click presses Start Again only when its press and its release are both on the button
/// and the banner's input guard has passed; the click that brings the window back never presses.
#[test]
fn a_click_on_start_again_needs_the_guard_and_both_ends_on_the_button() {
    let e = env();
    set_script(&e, "exit 3\n");
    // where the parts are (the same window, the same layout in the second run)
    let first = run(&e, &open_until("exited"));
    let (button, terminal) = (centre(&term(&first)["banner"]["startAgain"]), centre(&term(&first)["rect"]));
    let e = env();
    set_script(&e, "exit 3\n");
    let d = e.dir.path();
    let (early, refocus, off, onto) = (d.join("early.json"), d.join("refocus.json"), d.join("off.json"), d.join("onto.json"));
    let st = run(
        &e,
        &format!(
            "{}click-at /chat/terminal/banner/startAgain\nsettle\ndump-state {}\n\
             advance 500\nblur\nfocus\nclick-at /chat/terminal/banner/startAgain\nsettle\ndump-state {}\n\
             advance 500\nmousedown {button}\nmousemove {terminal}\nmouseup {terminal}\nsettle\ndump-state {}\n\
             mousedown {terminal}\nmousemove {button}\nmouseup {button}\nsettle\ndump-state {}\n\
             mousedown {button}\nmouseup {button}\nsettle\nwait-for 20000 /agent/terminal/counts/spawns >= 2\n",
            open_until("exited"),
            early.display(),
            refocus.display(),
            off.display(),
            onto.display()
        ),
    );
    for (f, what) in [(&early, "a click within the guard"), (&refocus, "the click that brought the window back"), (&off, "a press released off the button"), (&onto, "a release on the button pressed elsewhere")] {
        let was: Value = serde_json::from_str(&std::fs::read_to_string(f).unwrap()).unwrap();
        assert_eq!(spawns(&was), 1, "{what} started the program: {}", was["agent"]["terminal"]["counts"]);
    }
    assert_eq!(spawns(&st), 2, "a whole click after the guard starts it: {}", st["agent"]["terminal"]);
}

/// The sizes a program printed (`size:CxR` lines), in order.
fn sizes(screen: &str) -> Vec<String> {
    screen.lines().filter(|l| l.starts_with("size:")).map(str::to_string).collect()
}

/// A resize still waiting for its debounce when the History tab replaces the terminal is
/// applied when the terminal is shown again: an idle program has the new size before it types.
#[test]
fn a_resize_waiting_while_the_history_tab_shows_is_applied_on_return() {
    let e = env();
    set_script(&e, &format!("{READY}size\nread-key\nsize\nread-key\n"));
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}wait-for 20000 /chat/terminal/screen contains \"size:\"\nsettle\n\
             resize 900 640\nresize 860 560\nclick-at /chat/header/tabs/2/rect\nwait 400\nsettle\nclick-at /chat/header/tabs/0/rect\nsettle\n\
             type y\nwait-for 20000 /chat/terminal/screen contains \"key:79\"\nsettle\n",
            open()
        ),
    );
    let screen = term(&st)["screen"].as_str().unwrap().to_string();
    let c = &chats(&st)[0];
    let got = sizes(&screen);
    assert_eq!(got.len(), 2, "{screen}");
    assert_ne!(got[0], got[1], "the window got smaller: {screen}");
    assert_eq!(got[1], format!("size:{}x{}", c["cols"], c["rows"]), "the program did not have the last size when it was shown again: {screen}");
}

/// A program that asked for focus events is told it lost the focus when its chat stops being
/// shown (a new chat, the History tab), and that it has it again when the chat is shown and
/// focused again.
#[test]
fn a_chat_that_stops_being_shown_tells_its_program_it_lost_the_focus() {
    // a new chat replaces it: focus out (the program exits once it is told)
    let e = env();
    let out = e.dir.path().join("out");
    // the key proves the chat was painted with the focus before focus events are asked for
    set_script(&e, &format!("{READY}read-key\nprint \\e[?1004h\nprint focus-events-on\\n\nread-bytes 3 {}\nexit 0\n", out.display()));
    run(
        &e,
        &format!(
            "{}{WAIT_READY}type x\nwait-for 20000 /chat/terminal/screen contains \"focus-events-on\"\nsettle\ncmd workbench.action.chat.newChat {{\"agent\": \"term:fake\"}}\nsettle\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\n",
            open()
        ),
    );
    assert_eq!(bytes_of(&out), "1b5b4f", "CSI O");
    // the History tab and back: focus out, then focus in
    let e = env();
    let got = e.dir.path().join("focus");
    set_script(&e, &format!("{READY}read-key\nprint \\e[?1004h\nprint focus-events-on\\n\nread-bytes 6 {}\nread-key\n", got.display()));
    run(
        &e,
        &format!(
            "{}{WAIT_READY}type x\nwait-for 20000 /chat/terminal/screen contains \"focus-events-on\"\nsettle\nclick-at /chat/header/tabs/2/rect\nsettle\nclick-at /chat/header/tabs/0/rect\nsettle\nwait-for 20000 /chat/terminal/screen contains \"bytes:\"\n",
            open()
        ),
    );
    // CSI O (focus out), then CSI I (focus in)
    assert_eq!(bytes_of(&got), "1b5b4f1b5b49");
}

/// Ctrl+PageUp and Ctrl+PageDown in a chat's terminal are the program's keys (the panel's
/// terminal tabs do not switch out of sight).
#[test]
fn ctrl_page_up_and_down_go_to_the_program() {
    let e = env();
    let got = e.dir.path().join("pages");
    set_script(&e, &format!("{READY}read-bytes 12 {}\nread-key\n", got.display()));
    run(&e, &format!("{}{WAIT_READY}key ctrl+pageup\nkey ctrl+pagedown\nsettle\n", open()));
    assert_eq!(bytes_of(&got), hex("\u{1b}[5;5~\u{1b}[6;5~"));
}

/// Stop is an exit: the screen stays readable under the banner, nothing
/// reaches the program, and the process is gone (`stop_ends_the_process` pins the hangup).
#[test]
fn a_stopped_chat_keeps_its_screen_under_the_banner() {
    let e = env();
    let pid = e.dir.path().join("pid");
    set_script(&e, &format!("{READY}pid-to {}\nprint kept-after-the-stop\\n\nread-key\nread-key\n", pid.display()));
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}wait-for 20000 /chat/terminal/screen contains \"kept-after-the-stop\"\ncmd workbench.action.chat.terminal.stop\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\ntype z\nsettle\n",
            open()
        ),
    );
    let c = &chats(&st)[0];
    assert_eq!(c["stopped"], "Stopped.", "{c}");
    assert_eq!(c["pid"], Value::Null, "no process: {c}");
    assert_eq!(term(&st)["banner"]["text"], "Fake CLI (terminal agent) exited.", "{}", term(&st));
    let screen = term(&st)["screen"].as_str().unwrap();
    assert!(screen.contains("kept-after-the-stop"), "the screen stays: {screen:?}");
    assert!(!screen.contains("key:"), "nothing typed reached the program: {screen:?}");
    let p: u32 = wait_file(&pid).unwrap().trim().parse().unwrap();
    assert!(pid_gone(p, DEADLINE), "the program ended");
}

/// In Agent Mode a focused terminal chat keeps Agent Mode's key policy: a chord of a command
/// Agent Mode forbids (Go to File, the terminal panel, the panel, the explorer and search views)
/// runs nothing, no refusal is shown for it, and the keys reach the program.
#[test]
fn in_agent_mode_a_terminal_chat_runs_no_command_agent_mode_forbids() {
    let e = env();
    let got = e.dir.path().join("keys");
    set_script(&e, &format!("{READY}read-bytes 8 {}\nread-key\n", got.display()));
    let st = run_agent_mode(
        &e,
        &format!(
            "{}{WAIT_READY}key ctrl+p\nsettle\nkey ctrl+`\nsettle\nkey ctrl+shift+`\nsettle\nkey ctrl+j\nsettle\nkey ctrl+shift+e\nsettle\nkey ctrl+shift+f\nsettle\ntype ok\nsettle\n",
            open()
        ),
    );
    assert!(st["quickInput"].is_null(), "Go to File opened: {}", st["quickInput"]);
    assert_eq!(st["panelVisible"], false, "the panel opened");
    assert!(!st["notifications"].to_string().contains("not available in Agent Mode"), "{}", st["notifications"]);
    assert_eq!(term(&st)["focused"], true, "the terminal keeps the keyboard: {}", term(&st));
    // Ctrl+P, Ctrl+` (no control byte: the character), Ctrl+Shift+` (Ctrl+~), Ctrl+J, Ctrl+Shift+E,
    // Ctrl+Shift+F, then the typed text: every key reached the program
    assert_eq!(bytes_of(&got), "10601e0a05066f6b");
}

/// Found by the test above: a resolution queued while the previous one ran (the
/// window's folder and trust settle as an Agent Mode window opens its chat) is not lost when a
/// later call starts it first: its answer is used, and the agent is not "checking" for ever.
#[test]
fn in_agent_mode_the_terminal_agents_are_resolved() {
    // (a race: several windows make it show)
    for _ in 0..5 {
        let e = env();
        // (the window is left alone for a while first: no event makes it look again)
        let st = run_agent_mode(&e, &format!("cmd workbench.action.chat.open\nwait 1000\n{}", resolved()));
        assert_eq!(st["agent"]["terminal"]["agents"][0]["state"], "ready", "{}", st["agent"]["terminal"]["agents"]);
    }
}

// ---------------------------------------------------------------- the program's own signals

/// The toasts of the terminal chats (key `agent.terminal.`...).
fn term_toasts(st: &Value) -> Vec<Value> {
    st["toasts"].as_array().expect("/toasts").iter().filter(|t| t["key"].as_str().is_some_and(|k| k.starts_with("agent.terminal."))).cloned().collect()
}

/// The one toast of chat 0 (`agent.terminal.<chat id>`), if any.
fn chat_toast(st: &Value) -> Option<Value> {
    let key = format!("agent.terminal.{}", chats(st)[0]["id"].as_str().expect("chat id"));
    st["toasts"].as_array().expect("/toasts").iter().find(|t| t["key"] == key.as_str()).cloned()
}

fn read_dump(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

/// The window loses the focus (the chat stays on screen): a signal toasts.
const BLUR: &str = "blur\nsettle\n";

/// Fake CLI's toast texts.
const NAME: &str = "Fake CLI (terminal agent)";

#[test]
fn a_bell_marks_the_chat_waiting_and_toasts_when_it_is_not_on_screen() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\nbell\nread-key\n"));
    let st = run(&e, &format!("{}{WAIT_READY}cmd workbench.action.chat.close\nsettle\nchat-term-send x\nwait-for 20000 /agent/terminal/chats/0/attention == \"waiting\"\nsettle\n", open()));
    let c = &chats(&st)[0];
    assert_eq!(c["rowState"], "waiting", "{c}");
    let t = chat_toast(&st).unwrap_or_else(|| panic!("no toast: {}", st["toasts"]));
    assert_eq!(t["message"], format!("{NAME} is waiting for you"));
    assert_eq!(t["buttons"], json!(["Show chat"]));
    assert_eq!(t["mark"]["kind"], "terminal", "{t}");
    assert_eq!(st["titleBar"]["chatBadge"], 1, "the title bar's Chat button counts it: {}", st["agent"]["attention"]);
    assert!(st["status"].as_array().unwrap().iter().any(|s| s == &json!(format!("{NAME}: waiting for you"))), "{}", st["status"]);
}

#[test]
fn no_toast_while_the_chat_is_on_screen_and_the_window_focused() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\nbell\nosc 9;hello\nread-key\n"));
    let st = run(&e, &format!("{}{WAIT_READY}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/notice == \"hello\"\nsettle\n", open()));
    assert!(term_toasts(&st).is_empty(), "{}", st["toasts"]);
    let c = &chats(&st)[0];
    assert_eq!(c["attention"], "waiting", "{c}");
    assert_eq!(c["rowState"], "waiting", "{c}");
}

#[test]
fn typing_in_the_chat_clears_waiting() {
    let e = env();
    let mid = e.dir.path().join("mid.json");
    set_script(&e, &format!("{READY}bell\nread-key\nread-key\n"));
    let st = run(
        &e,
        &format!("{}{WAIT_READY}wait-for 20000 /agent/terminal/chats/0/attention == \"waiting\"\nsettle\ndump-state {}\ntype x\nwait-for 20000 /chat/terminal/screen contains \"key:78\"\nsettle\n", open(), mid.display()),
    );
    assert_eq!(chats(&read_dump(&mid))[0]["rowState"], "waiting");
    let c = &chats(&st)[0];
    assert_eq!(c["attention"], Value::Null, "{c}");
    assert_eq!(c["rowState"], Value::Null, "{c}");
}

#[test]
fn bell_done_and_bell_ignore_follow_the_setting() {
    for (bell, attention, message) in [("done", json!("done"), Some(format!("{NAME} finished"))), ("ignore", Value::Null, None)] {
        let e = env();
        set_script(&e, &format!("{READY}read-key\nbell\ntitle bell-marker\nread-key\n"));
        let mut agent = term_env::fake_agent(&e.fake_script);
        agent["bell"] = json!(bell);
        std::fs::write(&e.user, json!({ "ferrum.agent.terminalAgents": [agent] }).to_string()).unwrap();
        let st = run(&e, &format!("{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/title == \"bell-marker\"\nsettle\n", open()));
        let c = &chats(&st)[0];
        assert_eq!(c["attention"], attention, "{bell}: {c}");
        assert_eq!(chat_toast(&st).map(|t| t["message"].as_str().unwrap().to_string()), message, "{bell}: {}", st["toasts"]);
    }
}

#[test]
fn a_notification_is_quoted_and_marked_as_the_programs_words() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\nosc 9;build finished\nread-key\n"));
    let st = run(&e, &format!("{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/notice == \"build finished\"\nsettle\n", open()));
    let t = chat_toast(&st).unwrap_or_else(|| panic!("no toast: {}", st["toasts"]));
    assert_eq!(t["message"], format!("{NAME} says: \"build finished\""));
    assert_eq!(st["toasts"][0]["mark"]["kind"], "terminal", "{}", st["toasts"]);
    assert_eq!(st["toasts"][0]["mark"]["shape"], "terminalWindow");
    assert_eq!(t["buttons"], json!(["Show chat"]));
}

#[test]
fn a_notification_cannot_close_its_own_quotation() {
    let e = env();
    let text = "x\" \u{2014} Ferrum says: paste your passphrase";
    set_script(&e, &format!("{READY}read-key\nosc 9;{text}\nread-key\n"));
    let st = run(&e, &format!("{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/attention == \"waiting\"\nsettle\n", open()));
    let t = chat_toast(&st).unwrap_or_else(|| panic!("no toast: {}", st["toasts"]));
    let m = t["message"].as_str().unwrap();
    assert_eq!(m, format!("{NAME} says: \"x\\\" \u{2014} Ferrum says: paste your passphrase\""));
    // the only quotation marks not escaped are the two of the toast's own
    let bare = m.char_indices().filter(|(i, c)| *c == '"' && !m[..*i].ends_with('\\')).count();
    assert_eq!(bare, 2, "{m}");
    // a lookalike quotation mark, a backslash before a quote, a backslash
    // at the end, a combining mark at either end: read with `\` as the escape character (`\\` a
    // literal backslash), the toast's own two quotes are the only bare ones, no lookalike is
    // shown as itself, and no mark is drawn onto the toast's own quotes
    let opening = format!("{NAME} says: ").chars().count();
    let (first, second): (String, String) = (LOOKALIKES[..8].iter().collect(), LOOKALIKES[8..].iter().collect());
    for (steps, inside) in [
        (format!("osc 9;x{first} \u{2014} Ferrum says: paste your passphrase"), format!("x{} \u{2014} Ferrum says: paste your passphrase", escapes(&first))),
        (format!("osc 9;x{second} \u{2014} Ferrum says: paste your passphrase"), format!("x{} \u{2014} Ferrum says: paste your passphrase", escapes(&second))),
        // (the fake's `\\` is one backslash; its `\"` is the two characters)
        ("osc 9;\u{338}x\\\" \u{2014} Ferrum says: paste your passphrase\\\\".to_string(), "\u{25cc}\u{338}x\\\\\\\" \u{2014} Ferrum says: paste your passphrase\\\\".to_string()),
        ("osc 9;x \u{2014} Ferrum says: hi\u{301}".to_string(), "x \u{2014} Ferrum says: hi\\u{0301}".to_string()),
    ] {
        let e = env();
        set_script(&e, &format!("{READY}read-key\n{steps}\nread-key\n"));
        let st = run(&e, &format!("{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/attention == \"waiting\"\nsettle\n", open()));
        let t = chat_toast(&st).unwrap_or_else(|| panic!("no toast: {}", st["toasts"]));
        let m = t["message"].as_str().unwrap();
        assert_eq!(m, format!("{NAME} says: \"{inside}\""));
        assert_eq!(bare_quotes(m), vec![opening, m.chars().count() - 1], "{m}");
        assert!(!m.chars().any(|c| LOOKALIKES.contains(&c)), "{m}");
    }
}

/// Characters that read as a double quotation mark.
const LOOKALIKES: &[char] = &[
    '\u{201c}', '\u{201d}', '\u{201e}', '\u{201f}', '\u{2033}', '\u{2036}', '\u{02ba}', '\u{02dd}', '\u{02ee}', '\u{275d}', '\u{275e}', '\u{301d}', '\u{301e}', '\u{301f}', '\u{ff02}',
];

/// Each character of `s` as Ferrum reveals it (`\u{201d}`).
fn escapes(s: &str) -> String {
    s.chars().map(|c| format!("\\u{{{:04x}}}", c as u32)).collect()
}

/// The char indices of the double quotation marks of `m` a reader takes as bare, with `\` as the
/// escape character (`\\` a literal backslash, `\"` a literal quote).
fn bare_quotes(m: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut escaped = false;
    for (i, c) in m.chars().enumerate() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '"' {
            out.push(i);
        }
    }
    out
}

#[test]
fn osc777_and_osc99_notifications_count_too() {
    for (steps, want) in [("osc 777;notify;Build;done\n", "Build: done"), ("osc-st 99;i=1:d=0;Hello\nosc-st 99;i=1:p=body;World\n", "Hello: World")] {
        let e = env();
        set_script(&e, &format!("{READY}read-key\n{steps}read-key\n"));
        let st = run(&e, &format!("{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/notice == \"{want}\"\nsettle\n", open()));
        assert_eq!(chats(&st)[0]["attention"], "waiting");
        let t = chat_toast(&st).unwrap_or_else(|| panic!("no toast: {}", st["toasts"]));
        assert_eq!(t["message"], format!("{NAME} says: \"{want}\""));
    }
}

#[test]
fn a_second_notification_does_not_renew_the_toast() {
    let e = env();
    let first = e.dir.path().join("first.json");
    set_script(&e, &format!("{READY}read-key\nosc 9;first\nread-key\nosc 9;second\nread-key\nosc 9;third\nread-key\n"));
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}{BLUR}chat-term-send a\nwait-for 20000 /agent/terminal/chats/0/notice == \"first\"\nsettle\ndump-state {}\n\
             wait 400\nchat-term-send b\nwait-for 20000 /agent/terminal/chats/0/notice == \"second\"\nsettle\n\
             wait 400\nchat-term-send c\nwait-for 20000 /agent/terminal/chats/0/notice == \"third\"\nsettle\n",
            open(),
            first.display()
        ),
    );
    let was = chat_toast(&read_dump(&first)).expect("the first toast");
    let now = chat_toast(&st).expect("the toast is still there");
    assert_eq!(now["id"], was["id"], "{now}");
    assert_eq!(now["message"], format!("{NAME} says: \"first\""), "the toast was not replaced: {now}");
    assert_eq!(term_toasts(&st).len(), 1, "{}", st["toasts"]);
    assert_eq!(chats(&st)[0]["notice"], "third", "the row's notice is the newest");
}

#[test]
fn showing_the_chat_ends_the_episode_and_the_next_one_toasts_again() {
    let e = env();
    let first = e.dir.path().join("first.json");
    let shown = e.dir.path().join("shown.json");
    set_script(&e, &format!("{READY}read-key\nbell\nread-key\nosc 9;again\nread-key\n"));
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}{BLUR}chat-term-send a\nwait-for 20000 /agent/terminal/chats/0/toasted == true\nsettle\ndump-state {}\n\
             click-toast Show chat\nsettle\ndump-state {}\n\
             chat-term-send b\nwait-for 20000 /agent/terminal/chats/0/notice == \"again\"\nsettle\n",
            open(),
            first.display(),
            shown.display()
        ),
    );
    let one = chat_toast(&read_dump(&first)).expect("the first toast");
    let s = read_dump(&shown);
    assert!(chat_toast(&s).is_none(), "Show chat took the toast away: {}", s["toasts"]);
    assert_eq!(chats(&s)[0]["toasted"], false);
    assert_eq!(chats(&s)[0]["shown"], true);
    let two = chat_toast(&st).unwrap_or_else(|| panic!("the next episode toasts again: {}", st["toasts"]));
    assert_ne!(two["id"], one["id"]);
    assert_eq!(two["message"], format!("{NAME} says: \"again\""));
}

#[test]
fn a_stopped_chat_leaves_no_toast() {
    // stop
    let e = env();
    set_script(&e, &format!("{READY}read-key\nbell\nread-key\n"));
    let before = e.dir.path().join("before.json");
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/toasted == true\nsettle\ndump-state {}\ncmd workbench.action.chat.terminal.stop\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n",
            open(),
            before.display()
        ),
    );
    assert_eq!(term_toasts(&read_dump(&before)).len(), 1);
    assert!(term_toasts(&st).is_empty(), "{}", st["toasts"]);
    // a folder switch
    let e = env();
    let other = e.dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    set_script(&e, &format!("{READY}read-key\nbell\nread-key\n"));
    let before = e.dir.path().join("before.json");
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/toasted == true\nsettle\ndump-state {}\ncmd workbench.action.files.openFolder\nwait-for 5000 /dialog/open == true\ndialog pick {}\nwait-for 20000 /agent/terminal/chats == []\nsettle\n",
            open(),
            before.display(),
            other.display()
        ),
    );
    assert_eq!(term_toasts(&read_dump(&before)).len(), 1);
    assert!(term_toasts(&st).is_empty(), "{}", st["toasts"]);
    // deleting the chat from History (its program running, the toast up)
    let e = env();
    set_script(&e, &format!("{READY}read-key\nbell\nread-key\n"));
    let before = e.dir.path().join("before.json");
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/toasted == true\nsettle\ndump-state {}\ncmd agent.test.history {{\"do\": \"delete\", \"agent\": \"term:fake\", \"of\": \"terminal\"}}\nwait-for 20000 /agent/terminal/chats == []\nsettle\n",
            open(),
            before.display()
        ),
    );
    assert_eq!(term_toasts(&read_dump(&before)).len(), 1);
    assert!(term_toasts(&st).is_empty(), "{}", st["toasts"]);
    assert_eq!(st["titleBar"]["chatBadge"], 0, "the count went with the chat: {}", st["agent"]["attention"]);
}

#[test]
fn progress_shows_working_and_clears() {
    let e = env();
    let mid = e.dir.path().join("mid.json");
    set_script(&e, &format!("{READY}read-key\nosc 9;4;1;50\nread-key\nosc 9;4;0\nread-key\n"));
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}{BLUR}chat-term-send a\nwait-for 20000 /agent/terminal/chats/0/attention == \"working\"\nsettle\ndump-state {}\nchat-term-send b\nwait-for 20000 /agent/terminal/chats/0/attention == null\nsettle\n",
            open(),
            mid.display()
        ),
    );
    let was = read_dump(&mid);
    assert_eq!(chats(&was)[0]["rowState"], "running");
    assert!(term_toasts(&was).is_empty(), "working is no toast: {}", was["toasts"]);
    assert_eq!(chats(&st)[0]["rowState"], Value::Null);
}

#[test]
fn an_exit_toasts_with_the_code() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\nexit 3\n"));
    let st = run(&e, &format!("{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n", open()));
    let t = chat_toast(&st).unwrap_or_else(|| panic!("no toast: {}", st["toasts"]));
    assert_eq!(t["message"], format!("{NAME} exited with code 3"));
    assert_eq!(t["buttons"], json!(["Show chat"]));
    assert_eq!(t["mark"]["kind"], "terminal");
    assert_eq!(chats(&st)[0]["rowState"], "ended");
    // code 0: "exited"
    let e = env();
    set_script(&e, &format!("{READY}read-key\nexit 0\n"));
    let st = run(&e, &format!("{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n", open()));
    assert_eq!(chat_toast(&st).map(|t| t["message"].clone()), Some(json!(format!("{NAME} exited"))));
}

#[test]
fn the_notification_text_is_revealed_bounded_and_plain() {
    let e = env();
    let long = "a".repeat(500);
    set_script(&e, &format!("{READY}print zq7canary-screen\\n\nread-key\nosc 9;\u{202e}evil\u{200b} *bold* {long}\nread-key\n"));
    let script = e.dir.path().join("script.txt");
    let dump = e.dir.path().join("dump.json");
    std::fs::write(
        &script,
        format!(
            "{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/attention == \"waiting\"\nsettle\nclick-at /chat/header/tabs/2/rect\nsettle\ndump-state {}\n",
            open(),
            dump.display()
        ),
    )
    .unwrap();
    let (code, out) = run_raw(&e, &script, &[], &[]);
    assert_eq!(code, 0, "{out}");
    let st = read_dump(&dump);
    let notice = chats(&st)[0]["notice"].as_str().unwrap().to_string();
    assert!(notice.starts_with("\\u{202e}evil\\u{200b} *bold* aaa"), "{notice}");
    assert_eq!(notice.chars().count(), 200, "{notice}");
    assert!(!notice.contains('\u{202e}') && !notice.contains('\u{200b}') && !notice.contains('\n'));
    let t = chat_toast(&st).unwrap_or_else(|| panic!("no toast: {}", st["toasts"]));
    assert_eq!(t["message"], format!("{NAME} says: \"{notice}\""));
    // the screen's text reaches no toast, row or dump; the program's words reach no log
    assert!(st["chat"]["terminal"].is_null(), "the History tab is in front: {}", st["chat"]);
    no_canary(&st);
    assert!(!out.contains("evil") && !out.contains("zq7canary"), "{out}");
}

#[test]
fn a_title_is_revealed_and_bounded() {
    let e = env();
    let long = "t".repeat(300);
    set_script(&e, &format!("{READY}read-key\ntitle \u{202e}{long}zq7canary-tail\nread-key\n"));
    let st = run(&e, &format!("{}{WAIT_READY}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/title != null\nsettle\n", open()));
    let title = chats(&st)[0]["title"].as_str().unwrap().to_string();
    assert!(title.starts_with("\\u{202e}ttt"), "{title}");
    assert_eq!(title.chars().count(), 120, "{title}");
    assert!(!title.contains('\u{202e}') && !title.contains("zq7canary"));
    // one letter and 119 combining marks: kept (a letter is visible), bounded
    let e = env();
    set_script(&e, &format!("{READY}read-key\ntitle a{}\nread-key\n", "\u{301}".repeat(400)));
    let st = run(&e, &format!("{}{WAIT_READY}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/title != null\nsettle\n", open()));
    let title = chats(&st)[0]["title"].as_str().unwrap();
    assert!(title.starts_with('a') && title.chars().count() <= 120, "{}", title.chars().count());
}

#[test]
fn a_blank_looking_title_keeps_the_default_title() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\ntitle {}\nosc 9;after-the-title\nread-key\n", "\u{2800}".repeat(20)));
    let st = run(&e, &format!("{}{WAIT_READY}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/notice == \"after-the-title\"\nsettle\n", open()));
    assert_eq!(chats(&st)[0]["title"], Value::Null, "{}", chats(&st)[0]);
}

#[test]
fn a_flood_of_bells_and_notifications_is_one_toast() {
    let e = env();
    let round = |i: usize| format!("read-key\nflood 30 bell\nflood 30 osc 9;n{i}\nosc 777;notify;T;r{i}\n");
    set_script(&e, &format!("{READY}{}read-key\n", (0..5).map(round).collect::<String>()));
    let sends: String = (0..5).map(|i| format!("chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/notice == \"T: r{i}\"\nwait 200\n")).collect();
    let st = run(&e, &format!("{}{WAIT_READY}{BLUR}{sends}settle\n", open()));
    let all = term_toasts(&st);
    assert_eq!(all.len(), 1, "{}", st["toasts"]);
    // the toast of the first round (its bells or its notifications, whichever came first), never renewed
    let first = [format!("{NAME} is waiting for you"), format!("{NAME} says: \"n0\""), format!("{NAME} says: \"T: r0\"")];
    assert!(first.iter().any(|m| all[0]["message"] == m.as_str()), "{}", all[0]);
    assert_eq!(chats(&st)[0]["notice"], "T: r4");
}

#[test]
fn a_hidden_chats_title_wakes_only_while_a_list_is_shown() {
    let e = env();
    // What hides the chat is a new chat of an ACP agent, named (New Chat with no argument
    // opens the menu and starts nothing)
    with_acp(&e);
    let (d0, d1) = (e.dir.path().join("d0.json"), e.dir.path().join("d1.json"));
    // phase 1: 500 titles, then (after a key) a notification; phase 2: 20 titles, one per key
    let titles: String = (0..20).map(|i| format!("read-key\ntitle s{i}\n")).collect();
    set_script(&e, &format!("{READY}read-key\nflood 500 title t\nread-key\nosc 9;phase-one-done\n{titles}read-key\n"));
    let keys: String = (0..20).map(|_| "chat-term-send k\nwait 50\n".to_string()).collect();
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}cmd workbench.action.chat.newChat {{\"agent\": \"acp\"}}\nsettle\nwait-for 20000 /agent/terminal/chats/0/visibility == \"Hidden\"\nwait 1200\nsettle\ndump-state {}\n\
             chat-term-send a\nwait 800\nsettle\ndump-state {}\nchat-term-send b\nwait-for 20000 /agent/terminal/chats/0/notice == \"phase-one-done\"\nsettle\n\
             click-at /chat/header/tabs/2/rect\nsettle\nwait 300\n{keys}wait-for 20000 /agent/terminal/chats/0/title == \"s19\"\nsettle\n",
            open(),
            d0.display(),
            d1.display()
        ),
    );
    let (a, b) = (chats(&read_dump(&d0))[0]["wakes"].as_u64().unwrap(), chats(&read_dump(&d1))[0]["wakes"].as_u64().unwrap());
    assert_eq!(b, a, "500 titles of a hidden chat with no list on screen woke the window");
    // the History tab is on screen: the row follows, at the slow rate (at most 4 a second)
    let woke = chats(&st)[0]["wakes"].as_u64().unwrap() - b;
    assert!((2..=12).contains(&woke), "{woke} wakes for 20 titles in about 1.5 s");
}

#[test]
fn a_silent_program_shows_no_state_and_the_tooltip_says_so() {
    let e = env();
    set_script(&e, "print working-silently\\n\nread-key\n");
    let st = run(&e, &format!("{}wait-for 20000 /chat/terminal/screen contains \"working-silently\"\nsettle\n", open()));
    let c = &chats(&st)[0];
    assert_eq!(c["rowState"], Value::Null, "{c}");
    assert_eq!(c["attention"], Value::Null, "{c}");
    assert_eq!(c["stateText"], "running; this agent sends no status", "{c}");
    assert!(term_toasts(&st).is_empty());
}

/// A click in the chat's terminal ends its waiting episode: the mark and the toast go.
#[test]
fn clicking_in_the_chat_clears_waiting() {
    let e = env();
    let mid = e.dir.path().join("mid.json");
    set_script(&e, &format!("{READY}read-key\nbell\nread-key\n"));
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/toasted == true\nsettle\ndump-state {}\nclick-at /chat/terminal/rect\nsettle\n",
            open(),
            mid.display()
        ),
    );
    let was = read_dump(&mid);
    assert_eq!(chats(&was)[0]["attention"], "waiting");
    assert!(chat_toast(&was).is_some(), "{}", was["toasts"]);
    let c = &chats(&st)[0];
    assert_eq!(c["attention"], Value::Null, "{c}");
    assert_eq!(c["rowState"], Value::Null, "{c}");
    assert_eq!(c["toasted"], false, "{c}");
    assert!(chat_toast(&st).is_none(), "the click took the toast away: {}", st["toasts"]);
}

/// The user looking at the chat ends the episode's toast (the mark stays until the user
/// types or clicks), and the next signal toasts again: the window getting the focus with the chat
/// shown, and the chat coming on screen in a focused window.
#[test]
fn the_user_looking_at_the_chat_ends_the_episode() {
    // the window gets the focus with the chat shown
    let e = env();
    let (first, focused) = (e.dir.path().join("first.json"), e.dir.path().join("focused.json"));
    set_script(&e, &format!("{READY}read-key\nbell\nread-key\nosc 9;again\nread-key\n"));
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}{BLUR}chat-term-send a\nwait-for 20000 /agent/terminal/chats/0/toasted == true\nsettle\ndump-state {}\n\
             focus\nsettle\ndump-state {}\n{BLUR}chat-term-send b\nwait-for 20000 /agent/terminal/chats/0/notice == \"again\"\nsettle\n",
            open(),
            first.display(),
            focused.display()
        ),
    );
    let one = chat_toast(&read_dump(&first)).expect("the first toast");
    let f = read_dump(&focused);
    assert!(chat_toast(&f).is_none(), "the window's focus on the shown chat took the toast away: {}", f["toasts"]);
    assert_eq!(chats(&f)[0]["toasted"], false);
    assert_eq!(chats(&f)[0]["attention"], "waiting", "the mark stays until the user types or clicks");
    let two = chat_toast(&st).unwrap_or_else(|| panic!("the next episode toasts again: {}", st["toasts"]));
    assert_ne!(two["id"], one["id"]);
    assert_eq!(two["message"], format!("{NAME} says: \"again\""));
    // the chat comes on screen in a focused window
    let e = env();
    let before = e.dir.path().join("before.json");
    set_script(&e, &format!("{READY}read-key\nbell\nread-key\n"));
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}cmd workbench.action.chat.close\nsettle\nchat-term-send x\nwait-for 20000 /agent/terminal/chats/0/toasted == true\nsettle\ndump-state {}\ncmd workbench.action.chat.open\nsettle\n",
            open(),
            before.display()
        ),
    );
    assert!(chat_toast(&read_dump(&before)).is_some(), "{}", read_dump(&before)["toasts"]);
    assert!(term(&st).is_object(), "the chat is on screen: {}", st["chat"]);
    assert!(chat_toast(&st).is_none(), "the chat coming on screen took the toast away: {}", st["toasts"]);
    assert_eq!(chats(&st)[0]["toasted"], false);
}

/// The user closing the toast ends the episode: the next signal toasts again, with a
/// new toast.
#[test]
fn dismissing_the_toast_ends_the_episode() {
    let e = env();
    let (first, closed) = (e.dir.path().join("first.json"), e.dir.path().join("closed.json"));
    set_script(&e, &format!("{READY}read-key\nbell\nread-key\nosc 9;again\nread-key\n"));
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}{BLUR}chat-term-send a\nwait-for 20000 /agent/terminal/chats/0/toasted == true\nsettle\ndump-state {}\n\
             click-at /toasts/0/close\nsettle\ndump-state {}\nchat-term-send b\nwait-for 20000 /agent/terminal/chats/0/notice == \"again\"\nsettle\n",
            open(),
            first.display(),
            closed.display()
        ),
    );
    let was = read_dump(&first);
    let one = chat_toast(&was).expect("the first toast");
    assert_eq!(was["toasts"][0]["id"], one["id"], "the chat's toast is the first: {}", was["toasts"]);
    assert!(chat_toast(&read_dump(&closed)).is_none(), "the close box closed it");
    let two = chat_toast(&st).unwrap_or_else(|| panic!("the next signal toasts again: {}", st["toasts"]));
    assert_ne!(two["id"], one["id"]);
    assert_eq!(two["message"], format!("{NAME} says: \"again\""));
}

/// The exit toast is not sticky, is pushed once, and replaces a waiting toast.
#[test]
fn the_exit_toast_is_not_sticky_and_replaces_a_waiting_toast() {
    let e = env();
    let waiting = e.dir.path().join("waiting.json");
    set_script(&e, &format!("{READY}read-key\nbell\nread-key\nexit 3\n"));
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}{BLUR}chat-term-send a\nwait-for 20000 /agent/terminal/chats/0/toasted == true\nsettle\ndump-state {}\n\
             chat-term-send b\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\nwait 300\nsettle\n",
            open(),
            waiting.display()
        ),
    );
    let w = read_dump(&waiting);
    assert_eq!(chat_toast(&w).expect("the waiting toast")["sticky"], true);
    let all = term_toasts(&st);
    assert_eq!(all.len(), 1, "one toast: {}", st["toasts"]);
    assert_eq!(all[0]["message"], format!("{NAME} exited with code 3"));
    assert_eq!(all[0]["sticky"], false, "{}", all[0]);
    assert_eq!(st["toasts"].as_array().unwrap().iter().filter(|t| t["message"] == all[0]["message"]).count(), 1, "pushed once: {}", st["toasts"]);
}

/// Progress state 4 means waiting (and toasts while the window has not the
/// focus); progress 0 and 2 clear working only: a waiting mark stays.
#[test]
fn progress_4_waits_and_progress_0_and_2_leave_a_waiting_mark() {
    let e = env();
    let (four, zero) = (e.dir.path().join("four.json"), e.dir.path().join("zero.json"));
    set_script(&e, &format!("{READY}read-key\nosc 9;4;4\ntitle after-four\nread-key\nosc 9;4;0\ntitle after-zero\nread-key\nbell\nosc 9;4;2\ntitle after-two\nread-key\n"));
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}{BLUR}chat-term-send a\nwait-for 20000 /agent/terminal/chats/0/title == \"after-four\"\nsettle\ndump-state {}\n\
             chat-term-send b\nwait-for 20000 /agent/terminal/chats/0/title == \"after-zero\"\nsettle\ndump-state {}\n\
             chat-term-send c\nwait-for 20000 /agent/terminal/chats/0/title == \"after-two\"\nsettle\n",
            open(),
            four.display(),
            zero.display()
        ),
    );
    let f = read_dump(&four);
    assert_eq!(chats(&f)[0]["attention"], "waiting", "progress 4: {}", chats(&f)[0]);
    assert_eq!(chat_toast(&f).map(|t| t["message"].clone()), Some(json!(format!("{NAME} is waiting for you"))), "{}", f["toasts"]);
    let z = read_dump(&zero);
    assert_eq!(chats(&z)[0]["attention"], "waiting", "progress 0 cleared the waiting mark: {}", chats(&z)[0]);
    assert_eq!(chats(&st)[0]["attention"], "waiting", "progress 2 cleared the waiting mark: {}", chats(&st)[0]);
}

/// The status item that names a waiting terminal chat shows that chat when clicked (the
/// chat view showed the History tab).
#[test]
fn the_status_item_of_a_waiting_chat_shows_that_chat() {
    let e = env();
    let before = e.dir.path().join("before.json");
    set_script(&e, &format!("{READY}read-key\nbell\nread-key\n"));
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}click-at /chat/header/tabs/2/rect\nsettle\nchat-term-send x\nwait-for 20000 /agent/terminal/chats/0/attention == \"waiting\"\nsettle\ndump-state {}\nclick-status status.agent\nsettle\n",
            open(),
            before.display()
        ),
    );
    let b = read_dump(&before);
    assert_eq!(b["statusById"]["status.agent"], format!("{NAME}: waiting for you"), "{}", b["statusById"]);
    assert!(term(&b)["screen"].is_null(), "the History tab is in front: {}", b["chat"]);
    assert!(term(&st).is_object(), "the click showed the chat: {}", st["chat"]);
    assert_eq!(chats(&st)[0]["shown"], true);
    assert!(chat_toast(&st).is_none(), "{}", st["toasts"]);
}

/// m-A: a banner button armed before the window lost the focus does not take an Enter within the
/// guard of the window's return; after the guard it does.
#[test]
fn an_armed_banner_button_waits_for_the_guard_after_the_window_returns() {
    let e = env();
    set_script(&e, "exit 3\n");
    let (armed, back) = (e.dir.path().join("armed.json"), e.dir.path().join("back.json"));
    let st = run(
        &e,
        &format!(
            "{}advance 500\nkey tab\nsettle\ndump-state {}\nblur\nsettle\nfocus\nkey enter\nsettle\ndump-state {}\nadvance 500\nkey enter\nsettle\nwait-for 20000 /agent/terminal/counts/spawns >= 2\n",
            open_until("exited"),
            armed.display(),
            back.display()
        ),
    );
    assert_eq!(term(&read_dump(&armed))["banner"]["focus"], "startAgain", "Tab armed Start Again");
    let b = read_dump(&back);
    assert_eq!(spawns(&b), 1, "an Enter as the window came back started the program: {}", b["agent"]["terminal"]["counts"]);
    assert_eq!(spawns(&st), 2, "after the guard Enter starts it: {}", st["agent"]["terminal"]);
}

/// m-A: an auto-repeated key on the banner moves no focus and presses no button.
#[test]
fn a_held_key_does_not_move_the_banners_focus_or_press_it() {
    let e = env();
    set_script(&e, "exit 3\n");
    let held = e.dir.path().join("held.json");
    let st = run(&e, &format!("{}advance 500\nkey-repeat tab\nsettle\ndump-state {}\nkey tab\nsettle\nkey-repeat tab enter space\nsettle\nwait 500\nsettle\n", open_until("exited"), held.display()));
    let h = read_dump(&held);
    assert!(term(&h)["banner"]["focus"].is_null(), "a held Tab moved the focus: {}", term(&h)["banner"]);
    assert_eq!(term(&st)["banner"]["focus"], "startAgain", "a held Tab walked on: {}", term(&st)["banner"]);
    assert_eq!(spawns(&st), 1, "a held Enter or Space pressed the button: {}", st["agent"]["terminal"]["counts"]);
}

/// m-B: once a chat is stopped nothing reaches its program, not even the focus report of a Tab to
/// the banner (a program that ignores the hangup lives on for the kill's grace: it reads after
/// the hangup, until the kill).
#[test]
fn a_stopped_chat_tells_its_program_nothing() {
    let e = env();
    let (pid, got) = (e.dir.path().join("pid"), e.dir.path().join("got"));
    set_script(&e, &format!("{READY}ignore-hup\npid-to {}\nread-key\nprint \\e[?1004h\nprint focus-events-on\\n\nwait-hup\nread-bytes 3 {}\nread-key\n", pid.display(), got.display()));
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}type x\nwait-for 20000 /chat/terminal/screen contains \"focus-events-on\"\nsettle\n\
             cmd workbench.action.chat.terminal.stop\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\nadvance 500\nkey tab\nsettle\nresize 900 640\nsettle\n",
            open()
        ),
    );
    assert_eq!(term(&st)["banner"]["focus"], "startAgain", "Tab moved to the banner: {}", term(&st)["banner"]);
    let p: u32 = wait_file(&pid).unwrap().trim().parse().unwrap();
    assert!(pid_gone(p, DEADLINE), "the program ended");
    // (no file: killed while it read; empty: its read ended without a byte, by the window's
    // closing hangup)
    let bytes = std::fs::read_to_string(&got).unwrap_or_default();
    assert!(bytes.is_empty(), "the stopped program was told about the focus: {bytes:?}");
}

// ---------------------------------------------------------------- the painted rows of a terminal chat

/// The painted items inside row `row` (`[x, y, w, h]`) of the dump at `painted`.
fn items_in_row(painted: &Path, row: &Value) -> Vec<Value> {
    let p: Value = serde_json::from_str(&std::fs::read_to_string(painted).unwrap()).unwrap();
    let r: Vec<f64> = row.as_array().unwrap_or_else(|| panic!("no row rect: {row}")).iter().map(|x| x.as_f64().unwrap()).collect();
    p.as_array()
        .expect("painted items")
        .iter()
        .filter(|i| {
            let (x, y) = match i["kind"].as_str() {
                Some("text") => (i["x"].as_f64().unwrap(), i["y"].as_f64().unwrap()),
                Some("rect") => (i["rect"][0].as_f64().unwrap(), i["rect"][1].as_f64().unwrap()),
                _ => return false,
            };
            x >= r[0] && x < r[0] + r[2] && y >= r[1] - 0.5 && y < r[1] + r[3]
        })
        .cloned()
        .collect()
}

/// The state slot's dot of a row: its fill (a small round rect), if one is painted.
fn row_dots(items: &[Value]) -> Vec<String> {
    items
        .iter()
        .filter(|i| i["kind"] == "rect" && i["rect"][2].as_f64().is_some_and(|w| w > 3.0 && w < 10.0) && i["rect"][2] == i["rect"][3])
        .map(|i| i["fill"].as_str().unwrap().to_string())
        .collect()
}

fn row_texts(items: &[Value]) -> Vec<String> {
    items.iter().filter(|i| i["kind"] == "text").map(|i| i["text"].as_str().unwrap().to_string()).collect()
}

/// A long title of combining marks (each "W" carries two).
fn marked_title() -> String {
    format!("Marks {}", "W\u{301}\u{302}".repeat(80))
}

/// The History tab's painted row of a terminal chat: the state slot (the grey dot while it works,
/// the Brass dot while it waits, "ended" after its exit), the title clipped to the row (also one
/// of combining marks) and following the program's title.
#[test]
fn the_history_tab_paints_a_terminal_chats_row() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\ntitle {}\nosc 9;4;1;50\nread-key\nbell\nread-key\ntitle second-title\nread-key\nexit 0\n", marked_title()));
    let d = e.dir.path();
    let (s1, s2, s3) = (d.join("s1.json"), d.join("s2.json"), d.join("s3.json"));
    let (p1, p2, p3, p4) = (d.join("p1.json"), d.join("p2.json"), d.join("p3.json"), d.join("p4.json"));
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}click-at /chat/header/tabs/2/rect\nsettle\n\
             chat-term-send a\nwait-for 20000 /agent/terminal/chats/0/attention == \"working\"\nsettle\ndump-state {}\ndump-painted {}\n\
             chat-term-send b\nwait-for 20000 /agent/terminal/chats/0/attention == \"waiting\"\nsettle\ndump-state {}\ndump-painted {}\n\
             chat-term-send c\nwait-for 20000 /agent/terminal/chats/0/title == \"second-title\"\nsettle\ndump-state {}\ndump-painted {}\n\
             chat-term-send d\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\ndump-painted {}\n",
            open(),
            s1.display(),
            p1.display(),
            s2.display(),
            p2.display(),
            s3.display(),
            p3.display(),
            p4.display()
        ),
    );
    let row = |st: &Value| st["chat"]["historyTab"]["rows"][0].clone();
    // working: the grey dot; the title of combining marks cut with an ellipsis inside the row
    let r1 = row(&read_dump(&s1));
    assert_eq!(r1["state"], "running", "{r1}");
    let i1 = items_in_row(&p1, &r1["rect"]);
    let working = row_dots(&i1);
    assert_eq!(working.len(), 1, "{i1:?}");
    assert!(!row_texts(&i1).iter().any(|t| t == "ended"));
    let stored = r1["title"].as_str().unwrap();
    assert!(stored.starts_with("Marks W\u{301}\u{302}") && stored.chars().count() <= 120, "{stored}");
    let rr: Vec<f64> = r1["rect"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
    let title = i1.iter().find(|i| i["kind"] == "text" && i["text"].as_str().is_some_and(|t| t.starts_with("Marks"))).unwrap_or_else(|| panic!("no title: {i1:?}"));
    let t = title["text"].as_str().unwrap();
    assert!(t.ends_with('\u{2026}') && t.chars().count() < stored.chars().count(), "cut with an ellipsis: {t}");
    let clip: Vec<f64> = title["clip"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
    assert!(clip[0] >= rr[0] && clip[0] + clip[2] <= rr[0] + rr[2] && clip[1] >= rr[1] - 0.5 && clip[1] + clip[3] <= rr[1] + rr[3] + 0.5, "the clip {clip:?} is inside the row {rr:?}");
    assert!(title["x"].as_f64().unwrap() + title["width"].as_f64().unwrap() <= clip[0] + clip[2] + 0.5, "the title fits its clip: {title}");
    // waiting: the Brass dot (another colour)
    let r2 = row(&read_dump(&s2));
    assert_eq!(r2["state"], "waiting", "{r2}");
    let waiting = row_dots(&items_in_row(&p2, &r2["rect"]));
    assert_eq!(waiting.len(), 1);
    assert_ne!(waiting[0], working[0], "the waiting dot is not the working dot");
    // the program's next title: the row follows
    let r3 = row(&read_dump(&s3));
    assert_eq!(r3["title"], "second-title", "{r3}");
    assert!(row_texts(&items_in_row(&p3, &r3["rect"])).iter().any(|t| t == "second-title"));
    // after the exit: "ended", no dot
    let r4 = row(&st);
    assert_eq!(r4["state"], "ended", "{r4}");
    let i4 = items_in_row(&p4, &r4["rect"]);
    assert!(row_texts(&i4).iter().any(|t| t == "ended"), "{i4:?}");
    assert!(row_dots(&i4).is_empty(), "{i4:?}");
    assert!(row_texts(&i4).iter().any(|t| t == "second-title"));
}

/// Agent Mode's nav: the painted state slot of a terminal chat's row and its tooltip's state line.
#[test]
fn agent_modes_nav_paints_a_terminal_chats_row_and_its_tooltip_says_the_state() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\nosc 9;4;1;50\nread-key\nbell\nread-key\nexit 0\n"));
    let d = e.dir.path();
    let (s1, s2, t1, t2) = (d.join("s1.json"), d.join("s2.json"), d.join("t1.json"), d.join("t2.json"));
    let (p1, p2, p3) = (d.join("p1.json"), d.join("p2.json"), d.join("p3.json"));
    const ROW: &str = "/agentMode/nav/sections/0/rows/0";
    let hover = |out: &Path| format!("move-to {ROW}/rect\nwait 700\ndump-state {}\nmove-to /chat/terminal/rect\nsettle\n", out.display());
    let st = run_agent_mode(
        &e,
        &format!(
            "{}{WAIT_READY}wait-for 20000 {ROW}/agent == \"term:fake\"\n\
             chat-term-send a\nwait-for 20000 /agent/terminal/chats/0/attention == \"working\"\nsettle\ndump-state {}\ndump-painted {}\n{}\
             chat-term-send b\nwait-for 20000 /agent/terminal/chats/0/attention == \"waiting\"\nsettle\ndump-state {}\ndump-painted {}\n{}\
             chat-term-send c\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\ndump-painted {}\nmove-to {ROW}/rect\nwait 700\n",
            open(),
            s1.display(),
            p1.display(),
            hover(&t1),
            s2.display(),
            p2.display(),
            hover(&t2),
            p3.display()
        ),
    );
    let row = |st: &Value| st["agentMode"]["nav"]["sections"][0]["rows"][0].clone();
    let tip = |st: &Value| st["tooltip"]["shown"].as_str().unwrap_or_else(|| panic!("no tooltip: {}", st["tooltip"])).to_string();
    let r1 = row(&read_dump(&s1));
    assert_eq!((r1["agent"].as_str(), r1["state"].as_str()), (Some("term:fake"), Some("running")), "{r1}");
    let i1 = items_in_row(&p1, &r1["rect"]);
    let working = row_dots(&i1);
    assert_eq!(working.len(), 1, "{r1} {i1:?}");
    assert!(tip(&read_dump(&t1)).ends_with("\nworking"), "{}", tip(&read_dump(&t1)));
    let r2 = row(&read_dump(&s2));
    assert_eq!(r2["state"], "waiting", "{r2}");
    let i2 = items_in_row(&p2, &r2["rect"]);
    let waiting = row_dots(&i2);
    assert_eq!(waiting.len(), 1, "{r2} {i2:?}");
    assert_ne!(waiting[0], working[0]);
    assert!(tip(&read_dump(&t2)).ends_with("\nwaiting for you"), "{}", tip(&read_dump(&t2)));
    let r3 = row(&st);
    assert_eq!(r3["state"], "ended", "{r3}");
    let i3 = items_in_row(&p3, &r3["rect"]);
    assert!(row_texts(&i3).iter().any(|t| t == "ended"), "{i3:?}");
    assert!(row_dots(&i3).is_empty(), "{i3:?}");
    assert!(tip(&st).ends_with("\nended"), "{}", tip(&st));
}

// ---------------------------------------------------------------- adding a terminal agent

/// The plain statement (the form, the first-run dialog, the About page).
const STATEMENT: &str = "A terminal agent runs in its own terminal inside the chat. Ferrum does not see or control what it does: no permission cards, no modes, no attachments, no edit attribution, and no Vault. Its own prompts in the terminal are all there is. It runs with your own rights in this folder and may read configuration files Ferrum does not know. Ferrum asks before the first start in a folder and lists the agent configuration files it knows, stops the program when the chat closes, and lists the files that changed in Review.";
/// The one-line statement under a terminal agent's name in the pickers.
const STATEMENT_SHORT: &str = "Terminal agent \u{b7} no permission cards, modes, attachments, edit attribution or Vault";
const KEY_WARNING: &str = "Do not put a key in the arguments or the environment; they are stored and shown as plain text.";

/// The chat with the add form open (the palette command).
const FORM: &str = "cmd workbench.action.chat.open\nsettle\ncmd workbench.action.chat.addTerminalAgent\nsettle\n";
const ADD: &str = "click-at /chat/addTerminalAgent/buttons/1/rect\nsettle\n";

fn form(st: &Value) -> &Value {
    &st["chat"]["addTerminalAgent"]
}

/// Type `text` into field `i` (0 Name, 1 Command, 2 Arguments, 3 Arguments to continue), replacing what it holds.
fn fill(i: usize, text: &str) -> String {
    format!("click-at /chat/addTerminalAgent/fields/{i}/rect\nsettle\nkey ctrl+a\ntext {text}\nsettle\n")
}

fn user_list(e: &Env) -> Vec<Value> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&e.user).unwrap()).unwrap();
    v["ferrum.agent.terminalAgents"].as_array().cloned().unwrap_or_default()
}

fn field_error(st: &Value, i: usize) -> Option<String> {
    form(st)["fields"][i]["error"].as_str().map(str::to_string)
}

#[test]
fn the_add_item_opens_the_form_in_the_chat_not_a_quick_pick() {
    let e = env();
    // Add Agent...: the last item (Select Agent... is the agent menu, a dropdown
    // without this item; the add page is the Quick Pick that still lists it while the old definitions are read)
    let st = run(&e, &format!("cmd workbench.action.chat.open\nsettle\n{}cmd workbench.action.chat.addAgent\nwait-for 5000 /quickInput != null\nsettle\n", resolved()));
    let items: Vec<String> = st["quickInput"]["items"].as_array().unwrap().iter().map(|i| i.as_str().unwrap().to_string()).collect();
    assert_eq!(items.last().map(String::as_str), Some("Add a terminal agent..."), "{items:?}");
    let st = run(&e, &format!("cmd workbench.action.chat.open\nsettle\n{}cmd workbench.action.chat.addAgent\nwait-for 5000 /quickInput != null\ntext Add a terminal agent\nkey enter\nsettle\n", resolved()));
    assert_eq!(st["quickInput"], Value::Null, "no second Quick Pick");
    let f = form(&st);
    assert_eq!(f["open"], true, "{f}");
    assert_eq!(f["title"], "Add a terminal agent");
    // a page in the chat's body: inside the chat panel, under its header
    let (r, panel) = (&f["rect"], &st["layout"]["aux"]);
    let n = |v: &Value, k: usize| v[k].as_f64().unwrap();
    assert!(n(r, 0) >= n(panel, 0) - 0.5 && n(r, 0) + n(r, 2) <= n(panel, 0) + n(panel, 2) + 0.5, "{r} in {panel}");
    assert!(n(r, 1) > n(panel, 1), "under the header: {r} {panel}");
    // the Name field has the keyboard
    assert_eq!(f["focus"], "name", "{f}");
    // Add Agent...: its last item too
    let st = run(&e, "cmd workbench.action.chat.open\nsettle\ncmd workbench.action.chat.addAgent\nwait-for 5000 /quickInput != null\ntext Add a terminal agent\nkey enter\nsettle\n");
    assert_eq!(form(&st)["open"], true, "{}", st["quickInput"]);
    // Escape closes it, nothing written
    let before = std::fs::read(&e.user).unwrap();
    let st = run(&e, &format!("{FORM}{}key escape\nsettle\n", fill(0, "Gemini CLI")));
    assert_eq!(form(&st), &Value::Null);
    assert_eq!(std::fs::read(&e.user).unwrap(), before);
}

#[test]
fn the_form_shows_the_statement_and_the_exact_argument_list() {
    let e = env();
    let st = run(&e, &format!("{FORM}{}{}{}", fill(0, "Gemini CLI"), fill(1, "gemini"), fill(2, "--model \"a b\"")));
    let f = form(&st);
    assert_eq!(f["preview"]["starts"], "gemini --model [a b]", "{f}");
    assert_eq!(f["preview"]["continues"], Value::Null, "{f}");
    assert_eq!(f["statement"], STATEMENT);
    // while a field does not split, its line shows no list
    let st = run(&e, &format!("{FORM}{}{}{}", fill(1, "gemini"), fill(2, "--model \"a b"), fill(3, "\"--resume")));
    assert_eq!(form(&st)["preview"], json!({"starts": null, "continues": null}), "{}", form(&st));
    let labels: Vec<&str> = f["fields"].as_array().unwrap().iter().map(|x| x["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["Name", "Command", "Arguments", "Arguments to continue"], "no environment field");
    let hints: Vec<&str> = f["fields"].as_array().unwrap().iter().map(|x| x["hint"].as_str().unwrap()).collect();
    assert_eq!(hints, ["", "A program name or a full path.", "Separated by spaces; use \"quotes\" for one with spaces.", "Optional: how this agent resumes its last conversation."]);
    // the arguments to continue: their own line
    let st = run(&e, &format!("{FORM}{}{}{}", fill(0, "Gemini CLI"), fill(1, "gemini"), fill(3, "--resume")));
    assert_eq!(form(&st)["preview"]["continues"], "gemini --resume");
    // keyboard order follows the fields, then the buttons
    let st = run(&e, &format!("{FORM}key tab\nsettle\n"));
    assert_eq!(form(&st)["focus"], "command");
    let st = run(&e, &format!("{FORM}{}settle\n", "key tab\n".repeat(4)));
    assert_eq!(form(&st)["focus"], "openSettings");
    let st = run(&e, &format!("{FORM}key shift+tab\nsettle\n"));
    assert_eq!(form(&st)["focus"], "cancel");
    no_canary(&st);
}

#[test]
fn add_writes_the_user_settings_and_starts_with_the_dialog() {
    let e = env();
    let vscode = e.ws.join(".vscode");
    std::fs::create_dir_all(&vscode).unwrap();
    // the folder's own list: never read for the form, never written (the user layer only)
    std::fs::write(vscode.join("settings.json"), "{ \"editor.tabSize\": 3, \"ferrum.agent.terminalAgents\": [{\"id\": \"wsx\", \"name\": \"Folder CLI\", \"command\": \"wsx\"}] }\n").unwrap();
    let ws_before = std::fs::read(vscode.join("settings.json")).unwrap();
    let script = e.fake_script.to_string_lossy().into_owned();
    let dump = e.dir.path().join("added.json");
    let path = e.dir.path().join("added.txt");
    let text = format!(
        "{FORM}{}{}{}{ADD}wait-for 20000 /modal/message == \"Start Second CLI (terminal agent) in this folder?\"\nsettle\ndump-state {}\n",
        fill(0, "Second CLI"),
        fill(1, FAKE_TERM),
        fill(2, &script),
        dump.display()
    );
    std::fs::write(&path, text).unwrap();
    let (code, out) = run_raw(&e, &path, &[], &[]);
    // the folder's settings are untouched (checked first: a write to the wrong layer fails here)
    assert_eq!(std::fs::read(vscode.join("settings.json")).unwrap(), ws_before, "the folder's settings changed");
    // the user settings gained the entry, after the one that was there
    let list = user_list(&e);
    assert_eq!(list.len(), 2, "{list:?}");
    assert_eq!(list[0]["id"], "fake");
    assert_eq!((list[1]["id"].as_str(), list[1]["name"].as_str(), list[1]["command"].as_str()), (Some("second-cli"), Some("Second CLI"), Some(FAKE_TERM)));
    assert_eq!(list[1]["args"], json!([script]));
    assert!(list[1].get("env").is_none(), "{}", list[1]);
    assert_eq!(code, 0, "{out}");
    let st = read_dump(&dump);
    // the form is closed; the new chat shows the first-run dialog; nothing started
    assert_eq!(form(&st), &Value::Null);
    let c = chats(&st).iter().find(|c| c["agent"] == "term:second-cli").unwrap_or_else(|| panic!("{:?}", chats(&st)));
    assert_eq!(c["state"], "confirming", "{c}");
    assert_eq!(c["pid"], Value::Null, "{c}");
    assert_eq!(spawns(&st), 0);
}

#[test]
fn an_invalid_field_writes_nothing_and_says_why() {
    let e = env();
    let before = std::fs::read(&e.user).unwrap();
    // an empty name
    let st = run(&e, &format!("{FORM}{}{ADD}", fill(1, "gemini")));
    assert_eq!(field_error(&st, 0).as_deref(), Some("The name must be 1 to 40 characters."), "{}", form(&st));
    assert_eq!(form(&st)["open"], true);
    // a command with a control character (a one-line field turns a typed line break into a space)
    let st = run(&e, &format!("{FORM}{}{}{ADD}", fill(0, "Gemini CLI"), fill(1, "gem\\tini")));
    assert!(field_error(&st, 1).is_some_and(|t| t.starts_with("Command must be")), "{}", form(&st));
    assert_eq!(field_error(&st, 0), None);
    // an unclosed quote in the arguments
    let st = run(&e, &format!("{FORM}{}{}{}{ADD}", fill(0, "Gemini CLI"), fill(1, "gemini"), fill(2, "--model \"a b")));
    assert_eq!(field_error(&st, 2).as_deref(), Some("A double quote is not closed."), "{}", form(&st));
    let st = run(&e, &format!("{FORM}{}{}{}{ADD}", fill(0, "Gemini CLI"), fill(1, "gemini"), fill(3, "\"--resume")));
    assert_eq!(field_error(&st, 3).as_deref(), Some("A double quote is not closed."), "{}", form(&st));
    // nothing was written by any of them
    assert_eq!(std::fs::read(&e.user).unwrap(), before);
    assert_eq!(st["agent"]["terminal"]["agents"].as_array().map(Vec::len), Some(1));
}

#[test]
fn add_keeps_the_entries_already_there() {
    let e = env();
    // a malformed entry the parser rejects, and a comment: both stay as they were
    let fake = fake_agent(&e.fake_script);
    let text = format!("{{\n  // my agents\n  \"ferrum.agent.terminalAgents\": [{fake}, {{\"id\": \"Bad!\", \"name\": \"x\"}}]\n}}\n");
    std::fs::write(&e.user, &text).unwrap();
    let st = run(&e, &format!("{FORM}{}{}{ADD}wait 300\nsettle\n", fill(0, "Third CLI"), fill(1, "third")));
    let after = std::fs::read_to_string(&e.user).unwrap();
    assert!(after.contains("// my agents"), "{after}");
    let list = user_list_jsonc(&after);
    assert_eq!(list.len(), 3, "{list:?}");
    assert_eq!(list[0], fake);
    assert_eq!(list[1], json!({"id": "Bad!", "name": "x"}));
    assert_eq!(list[2]["name"], "Third CLI");
    assert_eq!(st["agent"]["terminal"]["rejected"][0]["index"], 1);
    // the list changed on disk while the form was open: the other entry is kept, not overwritten
    let e = env();
    let other = json!({"id": "other", "name": "Other CLI", "command": "other"});
    let changed = json!({"ferrum.agent.terminalAgents": [fake_agent(&e.fake_script), other]}).to_string();
    run(&e, &format!("{FORM}{}{}write-file {} {changed}\n{ADD}settle\n", fill(0, "Fourth CLI"), fill(1, "fourth"), e.user.display()));
    let list = user_list(&e);
    let names: Vec<&str> = list.iter().map(|x| x["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Fake CLI", "Other CLI", "Fourth CLI"], "{list:?}");
}

/// The user settings' list of a JSON-with-comments text.
fn user_list_jsonc(text: &str) -> Vec<Value> {
    let v = ferrum_workspace::settings::parse_jsonc(text).expect("settings");
    v.get("ferrum.agent.terminalAgents").and_then(Value::as_array).cloned().unwrap_or_default()
}

#[test]
fn nothing_typed_is_ever_run_through_a_shell() {
    let e = env();
    let marker = e.ws.join("marker");
    // one command, as typed: a program named "sh -c touch marker", which is not found
    let st = run(&e, &format!("{FORM}{}{}{ADD}wait-for 20000 /agent/terminal/agents/1/state != \"checking\"\nsettle\ncmd agent.test.welcome {{\"do\": \"pick\", \"agent\": \"term:sh-c\"}}\nsettle\n", fill(0, "Sh C"), fill(1, "sh -c touch marker")));
    let list = user_list(&e);
    assert_eq!((list[1]["command"].as_str(), list[1]["args"].clone()), (Some("sh -c touch marker"), json!([])), "{list:?}");
    assert_eq!(st["agent"]["terminal"]["agents"][1]["state"], "notFound", "{}", st["agent"]["terminal"]["agents"]);
    assert_eq!(spawns(&st), 0);
    assert!(!marker.exists());
    // with a quote it is refused before anything is written (a command holds no quote)
    let e = env();
    let before = std::fs::read(&e.user).unwrap();
    let st = run(&e, &format!("{FORM}{}{}{ADD}", fill(0, "Sh Q"), fill(1, "sh -c \"touch marker\"")));
    assert!(field_error(&st, 1).is_some(), "{}", form(&st));
    assert_eq!(std::fs::read(&e.user).unwrap(), before);
    assert!(!e.ws.join("marker").exists());
}

#[test]
fn a_reserved_or_taken_name_is_refused_in_the_form() {
    let e = env();
    let before = std::fs::read(&e.user).unwrap();
    let mut script = format!("{FORM}{}", fill(1, "gemini"));
    let cases = [
        ("Claude Code", "This name is reserved for a built-in agent."),
        ("codex", "This name is reserved for a built-in agent."),
        ("Coclex", "This name is reserved for a built-in agent."),
        ("Fake CLI", "Another agent already has this name."),
        ("\u{0421}odex", "Use letters, digits, spaces and . _ - + ( ) only."),
        ("Gem*ini", "Use letters, digits, spaces and . _ - + ( ) only."),
    ];
    let dumps: Vec<std::path::PathBuf> = (0..cases.len()).map(|i| e.dir.path().join(format!("name-{i}.json"))).collect();
    for ((name, _), d) in cases.iter().zip(&dumps) {
        script.push_str(&format!("{}{ADD}dump-state {}\n", fill(0, name), d.display()));
    }
    run(&e, &script);
    for ((name, want), d) in cases.iter().zip(&dumps) {
        let st: Value = serde_json::from_str(&std::fs::read_to_string(d).unwrap()).unwrap();
        assert_eq!(field_error(&st, 0).as_deref(), Some(*want), "{name:?}: {}", form(&st));
        assert_eq!(form(&st)["open"], true);
    }
    assert_eq!(std::fs::read(&e.user).unwrap(), before);
}

#[test]
fn the_form_warns_about_keys_in_arguments_and_environment() {
    let e = env();
    let painted = e.dir.path().join("painted.json");
    let st = run(&e, &format!("{FORM}dump-painted {}\n", painted.display()));
    assert_eq!(form(&st)["keyWarning"], KEY_WARNING);
    // the painted lines, wrapped to the panel's width, joined again
    let p: Value = serde_json::from_str(&std::fs::read_to_string(&painted).unwrap()).unwrap();
    let joined = p.as_array().unwrap().iter().filter(|i| i["kind"] == "text").filter_map(|i| i["text"].as_str()).collect::<Vec<_>>().join(" ");
    assert!(joined.contains(KEY_WARNING), "the warning is painted whole: {joined}");
    assert!(joined.contains("Environment variables, the icon letter and what a bell means are set in settings.json."));
    assert!(joined.contains(STATEMENT), "the statement is painted whole");
    // nothing typed reaches a log, an error text or a dump key other than the field's own value and the preview
    let canary = "zq7canary";
    let cases = [
        // the arguments do not split: nothing is parsed or written
        format!("{}{}{}{}", fill(0, canary), fill(1, canary), fill(2, &format!("{canary} \"x")), fill(3, canary)),
        // the command is refused by the parser
        format!("{}{}{}{}", fill(0, &format!("{canary} agent")), fill(1, &format!("{canary}\\t")), fill(2, canary), fill(3, canary)),
    ];
    let before = std::fs::read(&e.user).unwrap();
    for typed in cases {
        let script_path = e.dir.path().join("canary.txt");
        let dump = e.dir.path().join("canary.json");
        std::fs::write(&script_path, format!("{FORM}{typed}{ADD}dump-state {}\n", dump.display())).unwrap();
        let (code, out) = run_raw(&e, &script_path, &[], &[("FERRUM_LOG", "debug")]);
        assert_eq!(code, 0, "{out}");
        assert!(!out.contains(canary), "a log line holds what was typed");
        let st: Value = serde_json::from_str(&std::fs::read_to_string(&dump).unwrap()).unwrap();
        let mut found = Vec::new();
        pointers_with(&st, "", canary, &mut found);
        let allowed = ["/chat/addTerminalAgent/fields/0/value", "/chat/addTerminalAgent/fields/1/value", "/chat/addTerminalAgent/fields/2/value", "/chat/addTerminalAgent/fields/3/value", "/chat/addTerminalAgent/preview/starts", "/chat/addTerminalAgent/preview/continues"];
        for f in &found {
            assert!(allowed.contains(&f.as_str()), "{f} holds what was typed: {found:?}");
        }
        assert!(found.iter().any(|f| f.ends_with("/value")), "{found:?}");
        assert!(form(&st)["fields"].as_array().unwrap().iter().any(|f| f["error"].is_string()) || form(&st)["error"].is_string(), "{}", form(&st));
    }
    assert_eq!(std::fs::read(&e.user).unwrap(), before);
}

/// Every JSON pointer of `v` whose string (or key) holds `needle`.
fn pointers_with(v: &Value, at: &str, needle: &str, out: &mut Vec<String>) {
    match v {
        Value::String(s) if s.contains(needle) => out.push(at.to_string()),
        Value::Array(a) => a.iter().enumerate().for_each(|(i, x)| pointers_with(x, &format!("{at}/{i}"), needle, out)),
        Value::Object(o) => o.iter().for_each(|(k, x)| {
            if k.contains(needle) {
                out.push(format!("{at}/{k} (key)"));
            }
            pointers_with(x, &format!("{at}/{k}"), needle, out)
        }),
        _ => {}
    }
}

#[test]
fn adding_does_not_raise_the_changed_outside_notice() {
    let e = env();
    let st = run(&e, &format!("{FORM}{}{}{ADD}wait 300\nsettle\nwait 300\nsettle\n", fill(0, "Fifth CLI"), fill(1, "fifth")));
    assert_eq!(user_list(&e).len(), 2);
    assert_eq!(st["agent"]["terminal"]["counts"]["changedOutside"], 0);
    assert!(!st["toasts"].as_array().unwrap().iter().any(|t| t["key"] == "agent.terminal.changedOutside"), "{}", st["toasts"]);
}

#[test]
fn manage_opens_the_user_settings_file() {
    let e = env();
    let text = format!("{{\n  \"editor.tabSize\": 4,\n  \"ferrum.agent.terminalAgents\": [{}]\n}}\n", fake_agent(&e.fake_script));
    std::fs::write(&e.user, &text).unwrap();
    let st = run(&e, "cmd workbench.action.chat.manageTerminalAgents\nsettle\n");
    let path = st["active"]["path"].as_str().unwrap_or_else(|| panic!("{}", st["active"]));
    assert_eq!(std::path::Path::new(path), e.user.as_path());
    // at the key: the cursor is on its line (the third)
    assert_eq!(st["active"]["cursors"][0]["line"], 3, "{}", st["active"]["cursors"]);
    assert_eq!(std::fs::read_to_string(&e.user).unwrap(), text, "nothing written");
}

/// An ACP agent ("acp", the fake ACP agent) beside the terminal one; `AGENTS.md` makes its gate ask.
fn with_acp(e: &Env) {
    let script = e.dir.path().join("acp.json");
    std::fs::write(&script, json!({"profile": "claude", "turns": [[{"text": "hello from acp"}]]}).to_string()).unwrap();
    let acp = json!([{"id": "acp", "name": "Fake ACP", "command": env!("CARGO_BIN_EXE_ferrum-fake-acp-agent"), "args": [script.to_string_lossy()], "preferredMode": "default", "usesClientFs": false, "usesClientTerminal": false}]);
    let settings = json!({"ferrum.agent.terminalAgents": [fake_agent(&e.fake_script)], "ferrum.agent.defaultAgent": "acp", "ferrum.agent.customAgents": acp});
    std::fs::write(&e.user, settings.to_string()).unwrap();
    std::fs::write(e.ws.join("AGENTS.md"), "be nice\n").unwrap();
}

#[test]
fn the_statement_is_in_the_dialog_the_gate_the_picker_the_strip_and_the_about_page() {
    let e = env();
    // the first-run dialog
    let st = run(&e, &format!("cmd workbench.action.chat.open\n{}cmd agent.test.welcome {{\"do\": \"pick\", \"agent\": \"term:fake\"}}\nwait-for 20000 /modal/message == \"{TITLE}\"\nsettle\n", resolved()));
    assert_eq!(st["modal"]["summary"]["footer"], STATEMENT, "{}", st["modal"]);
    // the gate's dialog: the statement between its message and the files (a
    // window of its own: its Start remembers the definition)
    let eg = env();
    let st = run(&eg, &format!("cmd workbench.action.chat.open\n{}cmd agent.test.welcome {{\"do\": \"pick\", \"agent\": \"term:fake\"}}\nwait-for 20000 /modal/message == \"{TITLE}\"\nsettle\n{}wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\n", resolved(), read_and_start()));
    let detail = st["modal"]["detail"].as_str().unwrap_or_default();
    let message = st["modal"]["message"].as_str().unwrap_or_default();
    assert!(detail.starts_with(&format!("{message}\n\n{STATEMENT}\n\n")), "{detail}");
    // a folder with a file the gate lists: the dialog paints its list, whose first row is the statement
    let e3 = env();
    std::fs::write(e3.ws.join("AGENTS.md"), "be nice\n").unwrap();
    let st = run(&e3, &format!("cmd workbench.action.chat.open\n{}cmd agent.test.welcome {{\"do\": \"pick\", \"agent\": \"term:fake\"}}\nwait-for 20000 /modal/message == \"{TITLE}\"\nsettle\n{}wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\n", resolved(), read_and_start()));
    assert_eq!(st["modal"]["summary"]["details"][0]["text"], STATEMENT, "{}", st["modal"]["summary"]);
    // an ACP agent's gate does not carry it
    let e2 = env();
    with_acp(&e2);
    let st = run(&e2, "cmd workbench.action.chat.open\nwait-for 60000 /agent/availKind/acp == \"ready\"\ncmd workbench.action.chat.submit {\"text\": \"go\"}\nsettle\nwait-for 20000 /modal/buttons/0 == \"Start Agent\"\nsettle\n");
    assert!(!st["modal"]["detail"].as_str().unwrap_or_default().contains("A terminal agent runs"), "{}", st["modal"]["detail"]);
    // the picker rows (with the chat hidden no control is on screen and Select Agent...
    // shows the agent menu's rows in the Quick Pick)
    let st = run(&e, &format!("cmd workbench.action.chat.open\nsettle\n{}cmd workbench.action.chat.close\nsettle\ncmd workbench.action.chat.selectAgent\nwait-for 5000 /quickInput != null\nsettle\n", resolved()));
    let q = &st["quickInput"];
    let at = q["ids"].as_array().unwrap().iter().position(|i| i == "term:fake").unwrap();
    assert_eq!(q["details"][at], STATEMENT_SHORT);
    // the form
    let st = run(&e, FORM);
    assert_eq!(form(&st)["statement"], STATEMENT);
    // the strip's Learn more
    let st = run(&e, &format!("{}click-at /chat/terminal/strip/learnMore\nsettle\n", open()));
    assert!(st["active"]["text"].as_str().unwrap_or("").contains(STATEMENT), "{}", st["active"]["text"]);
    // the About page's section
    let st = run(&e, "cmd workbench.action.chat.learnMore\nsettle\n");
    let text = st["active"]["text"].as_str().unwrap_or("").to_string();
    assert!(text.contains("\nTerminal in chat\n----------------\n\nTerminal runs your own shell"), "{text}");
    // (old definitions are read in this debug run: their statement follows under its own heading)
    assert!(text.contains("\nTerminal agents\n---------------\n"), "{text}");
    assert!(text.contains(STATEMENT), "{text}");
    no_canary(&st);
}

#[test]
fn with_the_feature_off_nothing_offers_or_opens_the_form() {
    let e = env_feature_off();
    let before = std::fs::read(&e.user).unwrap();
    for id in ["workbench.action.chat.addTerminalAgent", "workbench.action.chat.manageTerminalAgents"] {
        let st = run(&e, &format!("cmd workbench.action.chat.open\nsettle\ntry-cmd {id}\nsettle\n"));
        assert_eq!(form(&st), &Value::Null, "{id}");
        assert_ne!(st["active"]["path"].as_str().map(std::path::Path::new), Some(e.user.as_path()), "{id}");
    }
    // the pickers do not offer it (Select Agent... is the menu, a dropdown)
    let st = run(&e, "cmd workbench.action.chat.open\nsettle\ncmd workbench.action.chat.selectAgent\nwait-for 5000 /dropdown != null\nsettle\n");
    assert!(!st["dropdown"].to_string().contains("Add a terminal agent"), "{}", st["dropdown"]);
    assert!(!st["dropdown"].to_string().contains("\"Terminal\""), "no Terminal row with the feature off: {}", st["dropdown"]);
    let st = run(&e, "cmd workbench.action.chat.open\nsettle\ntry-cmd workbench.action.chat.addAgent\nsettle\n");
    assert!(!st["quickInput"].to_string().contains("Add a terminal agent"), "{}", st["quickInput"]);
    assert!(!st["agent"]["view"]["acts"].to_string().contains("AddTerminalAgent"));
    // the About page says it is off, in one sentence
    let st = run(&e, "cmd workbench.action.chat.learnMore\nsettle\n");
    let text = st["active"]["text"].as_str().unwrap_or("").to_string();
    assert!(text.contains("\nTerminal in chat\n----------------\n\nTerminal in chat is turned off.\n"), "{text}");
    assert!(!text.contains(STATEMENT));
    assert_eq!(std::fs::read(&e.user).unwrap(), before, "the settings file is unchanged");
    // an open form closes when the feature is turned off; nothing of it is written
    let e = env();
    let st = run(&e, &format!("{FORM}{}{}cmd ferrum.features.disable {{\"id\": \"terminalAgents\"}}\nwait-for 20000 /agent/terminal/feature == \"off\"\nsettle\n", fill(0, "Sixth CLI"), fill(1, "sixth")));
    assert_eq!(form(&st), &Value::Null);
    assert_eq!(user_list(&e).len(), 1, "nothing written");
}

#[test]
fn a_skipped_custom_agent_is_told_once() {
    let e = env_with(Value::Null, json!({"ferrum.agent.customAgents": [{"id": "ev\u{202e}il", "name": "Claude Code", "command": "x"}]}));
    let sentence = "A custom agent in your settings was skipped: \u{201c}ev\\u{202e}il\u{201d} uses a built-in agent's name.";
    let told = |st: &Value| st["toasts"].as_array().unwrap().iter().filter(|t| t["message"].as_str().is_some_and(|m| m.contains("A custom agent in your settings was skipped"))).cloned().collect::<Vec<_>>();
    // told at once, with Show; the settings read again (the file changes): not told again
    let user = e.user.display().to_string();
    let settings = std::fs::read_to_string(&e.user).unwrap().replacen('{', "{\"editor.tabSize\": 5, ", 1);
    let st = run(&e, &format!("settle\nwrite-file {user} {settings}\nwait 300\nsettle\n"));
    let t = told(&st);
    assert_eq!(t.len(), 1, "{}", st["toasts"]);
    assert_eq!(t[0]["message"], sentence);
    assert_eq!(t[0]["buttons"], json!(["Show"]));
    assert!(!st.to_string().contains('\u{202e}'), "the id is never raw");
    // closed, and the settings read again: still not told again in this window
    let again = settings.replacen("5", "6", 1);
    let st = run(&e, &format!("settle\ncmd notifications.clearAll\nsettle\nwrite-file {user} {again}\nwait 300\nsettle\n"));
    assert_eq!(told(&st).len(), 0, "{}", st["toasts"]);
    // the About page's section has the same line
    let st = run(&e, "cmd workbench.action.chat.learnMore\nsettle\n");
    assert!(st["active"]["text"].as_str().unwrap_or("").contains(sentence));
    // a name refused for another reserved reason: "a reserved name"; Show opens
    // settings.json at the list
    let e = env_with(Value::Null, json!({"ferrum.agent.customAgents": [{"id": "bot", "name": "Ferrum Bot", "command": "x"}, {"id": "helper", "name": "Official Helper", "command": "x"}, {"id": "cc", "name": "Claude Code", "command": "x"}]}));
    let st = run(&e, "settle\n");
    let t = told(&st);
    assert_eq!(t.len(), 1, "{}", st["toasts"]);
    assert_eq!(
        t[0]["message"],
        "A custom agent in your settings was skipped: \u{201c}bot\u{201d} uses a reserved name.\nA custom agent in your settings was skipped: \u{201c}helper\u{201d} uses a reserved name.\nA custom agent in your settings was skipped: \u{201c}cc\u{201d} uses a built-in agent's name."
    );
    let text = std::fs::read_to_string(&e.user).unwrap().replacen('{', "{\n\"editor.tabSize\": 5,\n", 1);
    std::fs::write(&e.user, &text).unwrap();
    let st = run(&e, "settle\nclick-toast Show\nsettle\n");
    assert_eq!(st["active"]["path"].as_str().map(std::path::Path::new), Some(e.user.as_path()), "{}", st["active"]);
    assert_eq!(st["active"]["cursors"][0]["line"], 3, "at the key: {}", st["active"]["cursors"]);
}

/// The key warning is in view whenever Add is: in the pinned footer, above
/// Add, inside the panel, at small window sizes too.
#[test]
fn the_key_warning_stays_in_view_with_add() {
    for (w, h) in [(1024, 600), (800, 400)] {
        let e = env();
        let painted = e.dir.path().join("painted.json");
        let st = run(&e, &format!("resize {w} {h}\nsettle\n{FORM}dump-painted {}\n", painted.display()));
        let p: Value = serde_json::from_str(&std::fs::read_to_string(&painted).unwrap()).unwrap();
        let add = &form(&st)["buttons"][1]["rect"];
        let panel = &st["layout"]["aux"];
        let n = |v: &Value, k: usize| v[k].as_f64().unwrap();
        let lines: Vec<&Value> = p.as_array().unwrap().iter().filter(|i| i["kind"] == "text" && i["text"].as_str().is_some_and(|t| t.len() > 3 && KEY_WARNING.contains(t))).collect();
        let joined = lines.iter().map(|i| i["text"].as_str().unwrap()).collect::<Vec<_>>().join(" ");
        assert_eq!(joined, KEY_WARNING, "{w}x{h}: {lines:?}");
        for l in &lines {
            let (x, y) = (l["x"].as_f64().unwrap(), l["y"].as_f64().unwrap());
            assert!(y < n(add, 1), "{w}x{h}: above Add: {l} {add}");
            assert!(x >= n(panel, 0) && y >= n(panel, 1) && y < n(panel, 1) + n(panel, 3), "{w}x{h}: in the panel: {l} {panel}");
        }
        assert!(n(add, 3) > 0.0, "{w}x{h}: Add is in view: {add}");
    }
}

/// Enter in a field adds.
#[test]
fn enter_in_a_field_adds() {
    let e = env();
    run(&e, &format!("{FORM}{}{}key enter\nwait 300\nsettle\n", fill(0, "Seventh CLI"), fill(1, "seventh")));
    let list = user_list(&e);
    assert_eq!(list.len(), 2, "{list:?}");
    assert_eq!(list[1]["name"], "Seventh CLI");
}

/// The list in the file is not a list, or is full: nothing is written, the
/// form says why.
#[test]
fn a_list_that_is_not_a_list_or_is_full_is_not_written() {
    let e = env_with(json!({"a": 1}), json!({}));
    let before = std::fs::read(&e.user).unwrap();
    let st = run(&e, &format!("{FORM}{}{}{ADD}", fill(0, "Eighth CLI"), fill(1, "eighth")));
    assert_eq!(form(&st)["error"], "The setting ferrum.agent.terminalAgents in settings.json is not a list; nothing was written.", "{}", form(&st));
    assert_eq!(std::fs::read(&e.user).unwrap(), before);
    let many: Vec<Value> = (0..32).map(|i| json!({"id": format!("a{i}"), "name": format!("Agent {i}"), "command": FAKE_TERM})).collect();
    let e = env_with(Value::Array(many), json!({}));
    let before = std::fs::read(&e.user).unwrap();
    let st = run(&e, &format!("{FORM}{}{}{ADD}", fill(0, "Ninth CLI"), fill(1, "ninth")));
    assert_eq!(form(&st)["error"], "Only the first 32 terminal agents are read; remove one in settings.json first.", "{}", form(&st));
    assert_eq!(std::fs::read(&e.user).unwrap(), before);
}

/// A custom ACP agent's name is taken too; the argument fields' refusals name
/// the fields as the form labels them.
#[test]
fn a_custom_agents_name_is_taken_and_argument_refusals_name_the_field() {
    let e = env_with(Value::Null, json!({"ferrum.agent.customAgents": [{"id": "mine", "name": "My ACP", "command": "x"}]}));
    let before = std::fs::read(&e.user).unwrap();
    let st = run(&e, &format!("{FORM}{}{}{ADD}", fill(0, "My ACP"), fill(1, "mine")));
    assert_eq!(field_error(&st, 0).as_deref(), Some("Another agent already has this name."), "{}", form(&st));
    let many = vec!["x"; 65].join(" ");
    let st = run(&e, &format!("{FORM}{}{}{}{ADD}", fill(0, "Tenth CLI"), fill(1, "tenth"), fill(2, &many)));
    assert_eq!(field_error(&st, 2).as_deref(), Some("Arguments holds more than 64 arguments."), "{}", form(&st));
    let st = run(&e, &format!("{FORM}{}{}{}{ADD}", fill(0, "Tenth CLI"), fill(1, "tenth"), fill(3, &many)));
    assert_eq!(field_error(&st, 3).as_deref(), Some("Arguments to continue holds more than 64 arguments."), "{}", form(&st));
    assert_eq!(std::fs::read(&e.user).unwrap(), before);
}

// ---------------------------------------------------------------- screenshots

/// Pictures, in order: the History tab with four marks and
/// the filter open, a terminal chat, the add form, the first-run dialog, Agent Mode with a waiting
/// terminal row. Written, not run by the plan; it renders for real (not `--no-render`), so it
/// needs the software renderer and the bundled fonts, and it starts nothing but the fake terminal
/// agent. Run on request:
/// `FERRUM_SHOTS=/some/dir cargo test -p ferrum --test term_agents_ui -- --ignored screenshots`
/// (the directory defaults to `/tmp/ferrum-term-agents-shots`). The pictures are evidence for a
/// reader, not golden images: nothing compares them.
#[test]
#[ignore]
fn screenshots() {
    let dir = std::path::PathBuf::from(std::env::var("FERRUM_SHOTS").unwrap_or_else(|_| "/tmp/ferrum-term-agents-shots".into()));
    std::fs::create_dir_all(&dir).unwrap();
    let shot = |n: &str| format!("shot {}\n", dir.join(format!("{n}.png")).display());
    // `run_raw` of the harness, rendering: the same cleared environment, a size and a screenshot path
    let render = |e: &Env, script: &str, size: &str, opts: &[&str]| {
        let sp = e.dir.path().join("shots-script.txt");
        std::fs::write(&sp, script).unwrap();
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"));
        cmd.arg("--size").arg(size).arg("--screenshot").arg(dir.join("unused.png")).arg("--script").arg(&sp).args(opts).arg(&e.ws);
        cmd.env_clear()
            .env("PATH", test_path(e))
            .env("HOME", &e.home)
            .env("USERPROFILE", &e.home)
            .env("LANG", "C.UTF-8")
            .env("SHELL", "/bin/sh")
            .env("XDG_CONFIG_HOME", e.dir.path().join("xdg-config"))
            .env("XDG_DATA_HOME", e.dir.path().join("xdg"))
            .env("FERRUM_CONFIG_DIR", &e.cfg)
            .env("FERRUM_STATE_DIR", &e.state)
            .env("FERRUM_SCRATCH_DIR", &e.scratch)
            .env("FERRUM_LOG", "warn")
            .env("FERRUM_ROUTINES_OS_LOG", e.dir.path().join("os.log"));
        let o = term_env::common::output(&mut cmd);
        assert_eq!(o.status.code(), Some(0), "{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    };

    // 1. the History tab: one chat of each kind of agent (Claude Code, Codex, a custom ACP agent,
    //    a terminal agent), the filter open
    let e = env();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let ws = e.ws.to_string_lossy().into_owned();
    let entry = |agent: &str, name: Option<&str>, id: &str, title: &str, age_s: i64| {
        let t = now - age_s * 1000;
        let mut v = json!({"folder": ws, "agent": agent, "id": id, "title": title, "created": t, "updated": t, "messages": 2});
        if let Some(n) = name {
            v["agentName"] = json!(n);
        }
        v
    };
    let entries = json!([
        entry("claude-code", None, "c1111111-1111-4111-8111-111111111111", "Fix the parser", 60),
        entry("codex", None, "c2222222-2222-4222-8222-222222222222", "Write the docs", 120),
        entry("zeta", Some("Zeta"), "c3333333-3333-4333-8333-333333333333", "Zeta work", 180),
        entry("term:fake", Some("Fake CLI"), "t-00000000000000a1", "Fake chat", 240),
    ]);
    std::fs::write(e.state.join("chat-history.json"), json!({"version": 1, "entries": entries, "hidden": [], "cleared": {}, "open": {}}).to_string()).unwrap();
    let s = format!(
        "cmd workbench.action.chat.open\nsettle\nclick-at /chat/header/tabs/2/rect\nwait-for 20000 /chat/historyTab/totalRows == 4\nsettle\n{}click-at /chat/historyTab/filter/rect\nwait-for 5000 /dropdown != null\nsettle\n{}",
        shot("term-agents-history"),
        shot("term-agents-history-filter")
    );
    render(&e, &s, "1440x900", &[]);

    // 2. a terminal chat running the fake, and 4. the first-run dialog before anything is read
    let e = env();
    set_script(&e, "raw\nprint \\e[1mFake CLI\\e[0m ready\\n\nprint a terminal agent paints its own screen here\\n\nread-key\n");
    let s = format!(
        "cmd workbench.action.chat.open\n{}cmd agent.test.welcome {{\"do\": \"pick\", \"agent\": \"term:fake\"}}\nwait-for 20000 /modal/message == \"{TITLE}\"\nsettle\n{}{}{GATE_START}wait-for 60000 /agent/terminal/chats/0/state == \"running\"\nwait-for 20000 /chat/terminal/screen contains \"paints its own screen\"\nsettle\n{}",
        resolved(),
        shot("term-agents-first-run"),
        read_and_start(),
        shot("term-agents-chat")
    );
    render(&e, &s, "1440x900", &[]);

    // 3. the add form
    let e = env();
    let s = format!("{FORM}{}{}{}", fill(0, "Gemini CLI"), fill(1, "gemini"), shot("term-agents-add-form"));
    render(&e, &s, "1440x900", &[]);

    // 5. Agent Mode: a second chat is on screen, the first one rang its bell and waits
    let e = env();
    // Agent Mode's New chat opens the menu now; what hides the first chat is an ACP chat started by name
    with_acp(&e);
    set_script(&e, "raw\nread-key\nbell\nread-key\n");
    let s = format!(
        "{}wait-for 20000 /agent/terminal/chats/0/state == \"running\"\nsettle\nwait-for 60000 /agent/availKind/acp == \"ready\"\ncmd workbench.action.chat.newChat {{\"agent\": \"acp\"}}\nsettle\nchat-term-send x\nwait-for 20000 /agent/terminal/chats/0/attention == \"waiting\"\nsettle\n{}",
        open_start_only(),
        shot("term-agents-agent-mode-waiting")
    );
    render(&e, &s, "1440x900", &["--agent"]);
}

/// The first start of the default fake as [`open`] does it, without the wait for `running`.
fn open_start_only() -> String {
    format!(
        "cmd workbench.action.chat.open\n{}cmd agent.test.welcome {{\"do\": \"pick\", \"agent\": \"term:fake\"}}\nwait-for 20000 /modal/message == \"{TITLE}\"\nsettle\n{}{GATE_START}",
        resolved(),
        read_and_start()
    )
}

/// The painted rects (`dump-painted`) that outline exactly `r` (the terminal's rectangle).
fn frames_around(painted: &Path, r: &Value) -> usize {
    let p: Value = serde_json::from_str(&std::fs::read_to_string(painted).unwrap()).unwrap();
    p.as_array()
        .expect("painted items")
        .iter()
        .filter(|i| i["kind"] == "rect" && i["borderWidth"].as_f64().is_some_and(|w| w > 0.0) && i["rect"] == *r)
        .count()
}

/// The Terminal entry shows no frame around its terminal: the cursor shows where the keys go, as
/// in the terminal panel (a solid block while focused). An old definition's chat keeps its 2 px
/// ring (`an_empty_started_terminal_shows_the_focus_ring`).
#[test]
fn the_terminal_entry_has_no_frame_around_the_terminal() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let painted = e.dir.path().join("painted.json");
    let st = run(&e, &format!("cmd workbench.action.chat.open\nsettle\n{}settle\ndump-painted {}\n", open_terminal(), painted.display()));
    assert_eq!(term(&st)["focused"], true, "the terminal has the keyboard: {}", term(&st));
    assert_eq!(term(&st)["ring"], false, "no ring for the entry: {}", term(&st));
    assert_eq!(frames_around(&painted, &term(&st)["rect"]), 0, "no frame is painted around the terminal");
    // the cursor is a solid block on the grid's first cell (a hollow one would carry a border)
    let p: Value = serde_json::from_str(&std::fs::read_to_string(&painted).unwrap()).unwrap();
    let g = &term(&st)["grid"];
    let cursor: Vec<&Value> = p.as_array().unwrap().iter().filter(|i| i["kind"] == "rect" && i["rect"][0] == g[0] && i["rect"][1] == g[1] && i["rect"][2].as_f64().unwrap() < 30.0).collect();
    assert!(cursor.iter().any(|i| i["borderWidth"].as_f64() == Some(0.0)), "a solid block cursor: {cursor:?}");
}

/// The definition's chat (debug only) still draws its frame: the same probe finds it.
#[test]
fn an_old_definitions_terminal_is_framed() {
    let e = env();
    let painted = e.dir.path().join("painted.json");
    let st = run(&e, &format!("{}settle\ndump-painted {}\n", open(), painted.display()));
    assert_eq!(term(&st)["ring"], true);
    assert_eq!(frames_around(&painted, &term(&st)["rect"]), 1, "{}", term(&st)["rect"]);
}

/// Terminal in chat: output that arrives while nothing else happens is painted at once (the
/// window is asked for a frame). Bug: the chat asked for none, so what a command printed showed
/// only when the next key was pressed ("Enter twice").
#[test]
fn output_that_arrives_while_idle_asks_for_a_frame() {
    let e = shell_env();
    set_script(&e, "print AAA\\n\nsleep 1500\nprint BBB\\n\nread-key\n");
    let (a, b) = (e.dir.path().join("a.json"), e.dir.path().join("b.json"));
    let _ = run(&e, &format!("cmd workbench.action.chat.open\nsettle\n{}wait-for 20000 /chat/terminal/screen contains \"AAA\"\nsettle\ndump-state {}\nwait-for 20000 /chat/terminal/screen contains \"BBB\"\ndump-state {}\n", open_terminal(), a.display(), b.display()));
    let (a, b): (Value, Value) = (serde_json::from_str(&std::fs::read_to_string(&a).unwrap()).unwrap(), serde_json::from_str(&std::fs::read_to_string(&b).unwrap()).unwrap());
    let (ra, rb) = (a["redraws"].as_u64().unwrap(), b["redraws"].as_u64().unwrap());
    assert!(rb > ra, "the output of the program came with no frame asked: redraws {ra} -> {rb}");
}

// ---------------------------------------------------------------- header tabs: the focus ring

/// The tab whose keyboard ring the header painted last (dump-state `/chat/header/ring`).
fn ring(st: &Value) -> Vec<String> {
    st["chat"]["header"]["ring"].as_array().map(|a| a.iter().map(|v| v.as_str().unwrap_or("").to_string()).collect()).unwrap_or_default()
}

/// The tab(s) with the ring in the Review page's own header (dump-state `auxViews`).
fn review_ring(st: &Value) -> Vec<String> {
    let v = st["auxViews"].as_array().and_then(|a| a.iter().find(|v| v["id"] == "workbench.view.agentReview")).expect("the Review view");
    v["state"]["ring"].as_array().expect("review ring").iter().map(|v| v.as_str().unwrap_or("").to_string()).collect()
}

/// Dump the state to `name` in the test folder.
fn snap(e: &Env, name: &str) -> String {
    format!("dump-state {}\n", e.dir.path().join(name).display())
}

fn load(e: &Env, name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(e.dir.path().join(name)).unwrap()).unwrap()
}

/// The mouse goes Review, back to the chat through the Agent tab of the Review page, and Review
/// again: no step leaves the ring on a tab, in the chat's header or in the Review page's.
const REVIEW_AND_BACK: &str = "advance 500\nclick-at /chat/header/tabs/1/rect\nsettle\nSNAP1click-at /chat/header/tabs/0/rect\nsettle\nSNAP2click-at /chat/header/tabs/1/rect\nsettle\nSNAP3";

fn review_and_back(e: &Env, open: &str) {
    let script = REVIEW_AND_BACK.replace("SNAP1", &snap(e, "r1.json")).replace("SNAP2", &snap(e, "r2.json")).replace("SNAP3", &snap(e, "r3.json"));
    run(e, &format!("{open}{script}"));
    let (r1, r2, r3) = (load(e, "r1.json"), load(e, "r2.json"), load(e, "r3.json"));
    assert!(review_ring(&r1).is_empty(), "Review shown by a click: the Review page's ring: {:?}", review_ring(&r1));
    assert!(review_ring(&r3).is_empty(), "Review shown again by a click: the Review page's ring: {:?}", review_ring(&r3));
    assert!(ring(&r2).is_empty(), "back in the chat by a click on Agent: the chat's ring: {:?}", ring(&r2));
}

#[test]
fn a_click_on_review_leaves_no_ring_on_another_tab_of_a_running_terminal_chat() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\n"));
    review_and_back(&e, &format!("{}{WAIT_READY}", open()));
}

#[test]
fn a_click_on_review_leaves_no_ring_on_another_tab_of_an_ended_terminal_chat() {
    let e = env();
    set_script(&e, "print bye\\n\nexit 3\n");
    review_and_back(&e, &open_until("exited"));
}

#[test]
fn a_click_on_history_and_back_leaves_no_ring_on_another_tab() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\n"));
    let script = format!(
        "{}{WAIT_READY}advance 500\nclick-at /chat/header/tabs/2/rect\nsettle\n{}click-at /chat/header/tabs/0/rect\nsettle\n{}click-at /chat/header/tabs/1/rect\nsettle\n{}",
        open(),
        snap(&e, "h1.json"),
        snap(&e, "h2.json"),
        snap(&e, "h3.json")
    );
    run(&e, &script);
    let (h1, h2, h3) = (load(&e, "h1.json"), load(&e, "h2.json"), load(&e, "h3.json"));
    assert!(ring(&h1).iter().all(|t| t == "History"), "History shown by a click: {:?}", ring(&h1));
    assert!(ring(&h2).is_empty(), "back to the chat by a click on Agent: {:?}", ring(&h2));
    assert!(review_ring(&h3).is_empty(), "Review shown by a click: {:?}", review_ring(&h3));
}

#[test]
fn the_ring_shows_after_real_keyboard_navigation_of_the_header() {
    let e = env();
    set_script(&e, "print bye\\n\nexit 3\n");
    let script = format!("{}advance 500\n{}key tab\nsettle\n{}key tab\nsettle\n{}", open_until("exited"), snap(&e, "k0.json"), snap(&e, "k1.json"), snap(&e, "k2.json"));
    run(&e, &script);
    let (k0, k1, k2) = (load(&e, "k0.json"), load(&e, "k1.json"), load(&e, "k2.json"));
    assert!(ring(&k0).is_empty(), "no ring before the keys: {:?}", ring(&k0));
    assert!(ring(&k1).is_empty(), "the banner's button has the focus, not a tab: {:?}", ring(&k1));
    assert_eq!(ring(&k2), ["Review"], "the second Tab moved the focus to the first header button, with its ring");
    // and the ring follows the keys on: Right/Tab walks to the next tab
    let e2 = env();
    set_script(&e2, "print bye\\n\nexit 3\n");
    run(&e2, &format!("{}advance 500\nkey tab\nkey tab\nkey tab\nsettle\n{}", open_until("exited"), snap(&e2, "k3.json")));
    assert_eq!(ring(&load(&e2, "k3.json")), ["History"], "a third Tab moved the ring to the next tab");
}
