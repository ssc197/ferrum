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
