//! Terminal agents, the chat's body:
//! sections 5 and 7): the body of a terminal chat is the program's terminal, keys and pastes go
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
    let acts = st["chat"]["acts"].as_array().or_else(|| st["chatView"]["acts"].as_array());
    if let Some(acts) = acts {
        for a in acts {
            let name = a["act"].as_str().unwrap_or("");
            assert!(!["Send", "Stop", "Attach", "Gauge", "Mode", "Model", "Input"].iter().any(|n| name.contains(n)), "{name}");
        }
    }
    let rect = &term(&st)["rect"];
    assert!(rect[2].as_f64().unwrap() > 50.0 && rect[3].as_f64().unwrap() > 50.0, "{rect}");
    no_canary(&st);
}

#[test]
fn keys_go_to_the_program() {
    let e = env();
    let got = e.dir.path().join("keys");
    set_script(&e, &format!("read-bytes 8 {}\nread-key\n", got.display()));
    // a, b, Tab, Escape, Up, Ctrl+C: the program gets them raw (it is the terminal's, not Ferrum's, Tab)
    run(&e, &format!("{}type ab\nkey tab\nkey escape\nkey up\nkey ctrl+c\nsettle\n", open()));
    assert_eq!(bytes_of(&got), "6162091b1b5b4103");
}

#[test]
fn a_full_screen_program_gets_raw_keys_and_the_size() {
    let e = env();
    let got = e.dir.path().join("raw");
    // application cursor keys on the alternate screen; the program reports its size on each key
    set_script(&e, &format!("alt on\nprint \\e[?1h\nread-key\nsize\nread-bytes 3 {}\nread-key\nsize\nread-key\n", got.display()));
    let st = run(
        &e,
        &format!(
            "{}type x\nwait-for 20000 /chat/terminal/screen contains \"size:\"\nkey up\nresize 900 640\nsettle\nwait-for 20000 /agent/terminal/chats/0/cols != 0\nsettle\ntype y\nwait-for 20000 /chat/terminal/screen contains \"bytes:\"\nsettle\n",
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
    set_script(&e, &format!("print \\e[?2004h\nread-bytes {} {}\nread-key\n", want.len(), got.display()));
    run(&e, &format!("{}clipboard-text {}\ncmd workbench.action.terminal.paste\nsettle\n", open(), hostile()));
    assert_eq!(bytes_of(&got), hex(&want));
    // not bracketed: the same text, newlines as the terminal's Enter; nothing of ESC reaches the program
    let e2 = env();
    let got2 = e2.dir.path().join("plain");
    let want2 = format!("{CLEAN}\r{CLEAN}");
    set_script(&e2, &format!("read-bytes {} {}\nread-key\n", want2.len(), got2.display()));
    run(&e2, &format!("{}clipboard-text {}\\n{}\ncmd workbench.action.terminal.paste\nsettle\n", open(), hostile(), hostile()));
    assert_eq!(bytes_of(&got2), hex(&want2));
}

#[test]
fn send_text_goes_through_the_paste_path() {
    let e = env();
    let got = e.dir.path().join("sent");
    let want = format!("\u{1b}[200~{CLEAN}\u{1b}[201~");
    set_script(&e, &format!("print \\e[?2004h\nread-bytes {} {}\nread-key\n", want.len(), got.display()));
    run(&e, &format!("{}chat-term-send {}\nsettle\n", open(), hostile()));
    assert_eq!(bytes_of(&got), hex(&want));
}

#[test]
fn copy_takes_the_selection() {
    let e = env();
    let got = e.dir.path().join("pasted");
    set_script(&e, &format!("print pick-this-text\nread-bytes 14 {}\nread-key\n", got.display()));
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
    let st = run(&e, &open());
    let strip = &term(&st)["strip"];
    assert_eq!(strip["text"], STRIP);
    assert_eq!(strip["name"], "Fake CLI (terminal agent)");
    assert_eq!(strip["mark"]["kind"], "terminal");
    assert_eq!(strip["mark"]["shape"], "terminalWindow");
    assert!(strip["learnMore"].is_array(), "{strip}");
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
    let again = run(&e, &format!("{}click-at /chat/terminal/banner/startAgain\nsettle\nwait-for 20000 /agent/terminal/counts/spawns >= 2\n", open_until("exited")));
    assert_eq!(spawns(&again), 2, "{}", again["agent"]["terminal"]);
}

#[test]
fn a_key_typed_as_the_program_exits_does_not_start_it_again() {
    let e = env();
    // the default fake exits on its first key
    let st = run(
        &e,
        &format!(
            "{}key a enter enter space\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\nkey enter space enter\nsettle\n",
            open()
        ),
    );
    assert_eq!(spawns(&st), 1, "typed keys started nothing: {}", st["agent"]["terminal"]["counts"]);
    assert_eq!(chats(&st)[0]["state"], "exited");
    assert!(term(&st)["banner"]["focus"].is_null(), "no button has the focus yet: {}", term(&st)["banner"]);
    // after a focus move (Tab) Enter starts it (a fresh world: the first run asks its questions)
    let e = env();
    let st2 = run(
        &e,
        &format!(
            "{}key a\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\nkey tab\nsettle\nkey enter\nsettle\nwait-for 20000 /agent/terminal/counts/spawns >= 2\n",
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
    let st = run(&e, &format!("{}click-at /chat/terminal/banner/continue\nsettle\nwait-for 20000 /agent/terminal/counts/spawns >= 2\n", open_until("exited")));
    assert_eq!(chats(&st)[0]["resumed"], true, "{}", st["agent"]["terminal"]);
    assert!(wait_file(&resumed).is_some(), "Continue did not run the resume arguments: {}", st["agent"]["terminal"]);
}

#[test]
fn a_hidden_chat_does_not_wake_the_window_for_output() {
    let e = env();
    // when told to, the program floods its screen and exits
    set_script(&e, &format!("read-line\n{}exit 0\n", "print flooding-line\\n\n".repeat(300)));
    let before = e.dir.path().join("before.json");
    let st = run(
        &e,
        &format!(
            "{}click-at /chat/header/tabs/2/rect\nsettle\nwait-for 20000 /agent/terminal/chats/0/visibility == \"Hidden\"\ndump-state {}\nchat-term-send go\\n\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n",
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
    let st = run(&e, &format!("{}wait-for 20000 /chat/terminal/screen contains \"after-osc52\"\nsettle\n", open()));
    let n = st["notifications"].as_array().unwrap().iter().filter(|t| t.as_str().is_some_and(|t| t.contains("(OSC 52)"))).count();
    assert_eq!(n, 1, "{}", st["notifications"]);
}
