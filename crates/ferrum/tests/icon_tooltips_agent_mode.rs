//! Agent Mode's icon-only buttons name themselves on hover: the side pane's Open in Editor
//! and Close, the sign-in sheet's Close, the Projects page's "+" and "...", and
//! nothing shows where a stale rect of a view that is not painted lies: the chat behind a
//! page. The real `ferrum --agent` with the fake agents; rects come from dump-state.
#![cfg(target_os = "linux")]

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"go\"}\n";
const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");

fn edit(path: &str, content: &str) -> Value {
    json!({"write_disk": {"path": format!("$ROOT/{path}"), "content": content, "delay_ms": 200}})
}

fn setup() -> Env {
    let turn = json!([edit("src/a.rs", "pub fn a() {\n    let x = 1;\n    x\n}\n"), {"sleep_ms": 600}, {"text": "I edited a file."}]);
    let e = env(true, "claude", json!([turn]));
    std::fs::create_dir_all(e.ws.join("src")).unwrap();
    std::fs::write(e.ws.join("src/a.rs"), "pub fn a() {\n    1\n}\n").unwrap();
    e
}

fn reviewed() -> String {
    format!("{}wait-for 20000 /agent/conns/0/turns/0/scanned == true\nwait-for 20000 /agent/attribution/records >= 1\nsettle\n", turn_done(0))
}

fn go(e: &Env, script: &str) -> Value {
    let (code, out) = run_local(e, &format!("{script}{}", dump(e, "end.json")), &["--agent", &p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    state(e, "end.json")
}

/// `setup` and then the pointer arrives from elsewhere on the rect at `ptr` and rests 700 ms.
fn hover(e: &Env, setup: &str, ptr: &str) -> Value {
    go(e, &format!("{setup}move 700 500\nwait 50\nmove-to {ptr}\nwait 700\n"))
}

#[test]
fn the_side_panes_open_in_editor_and_close_buttons_show_their_tooltips() {
    let e = setup();
    let open = format!("settle\n{OPEN}{SUBMIT}{}click-at /chat/changes/0/rows/0/rect\nsettle\n", reviewed());
    for (ptr, want) in [("/agentMode/pane/openInEditor", "Open in Editor"), ("/agentMode/pane/close", "Close")] {
        let st = hover(&e, &open, ptr);
        assert_eq!(st["tooltip"]["shown"], want, "{ptr}: {}", st["tooltip"]);
        assert_eq!(st["tooltip"]["armed"], false);
    }
}

#[test]
fn the_sign_in_sheets_close_button_says_close() {
    let e = env_with(true, "generic", json!([]), json!({}));
    let mut settings: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    settings.as_object_mut().unwrap().remove("ferrum.agent.defaultAgent");
    settings.as_object_mut().unwrap().remove("ferrum.agent.customAgents");
    std::fs::write(e.cfg.join("settings.json"), settings.to_string()).unwrap();
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(e.root.join("home")).unwrap();
    std::os::unix::fs::symlink(FAKE_CLAUDE, bin.join("claude")).unwrap();
    std::fs::write(bin.join("claude.json"), json!({"logged_in": false, "login": "wait"}).to_string()).unwrap();
    let s = format!(
        "cmd workbench.action.chat.open\nwait-for 15000 /agent/detecting == false\nwait-for 15000 /agent/welcome/rows/0/state != \"Checking\u{2026}\"\nwait 100\n\
         cmd agent.test.welcome {{\"do\": \"signIn\", \"agent\": \"claude-code\"}}\nwait-for 15000 /agentMode/sheet != null\nwait-for 15000 /panelViews contains \"agent.signin.claude-code\"\nsettle\n\
         move 700 300\nwait 50\nmove-to /agentMode/sheet/close\nwait 700\n{}",
        dump(&e, "end.json")
    );
    let script_path = e.root.join("script.txt");
    std::fs::write(&script_path, s).unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--script").arg(&script_path).arg("--agent").arg(&e.ws);
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", e.root.join("state")).env("FERRUM_LOG", "warn").env("HOME", e.root.join("home")).env("SHELL", "/bin/sh").env("PATH", format!("{}:/usr/bin:/bin", bin.display()));
    let out = common::output(&mut cmd);
    assert_eq!(out.status.code(), Some(0), "{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let st = state(&e, "end.json");
    assert_eq!(st["tooltip"]["shown"], "Close", "{}", st["tooltip"]);
}

/// The Projects page's row buttons (shown while the pointer is on the row).
#[test]
fn the_projects_pages_plus_and_more_buttons_show_their_tooltips() {
    let e = setup();
    let page = "settle\ncmd ferrum.agentMode.showProjects\nsettle\n";
    let on_row = format!("{page}move 700 500\nwait 50\nmove-to /agentMode/projects/rows/0/rect\nwait 100\nsettle\n");
    let st = go(&e, &on_row);
    let row = &st["agentMode"]["projects"]["rows"][0];
    assert!(row["newChat"].is_array() && row["more"].is_array(), "{row}");
    let name = row["name"].as_str().unwrap().to_string();
    let st = go(&e, &format!("{on_row}move-to /agentMode/projects/rows/0/newChat\nwait 700\n"));
    assert_eq!(st["tooltip"]["shown"], format!("New chat in {name}"), "{}", st["tooltip"]);
    let st = go(&e, &format!("{on_row}move-to /agentMode/projects/rows/0/more\nwait 700\n"));
    assert_eq!(st["tooltip"]["shown"], "More Actions...", "{}", st["tooltip"]);
}

/// A page in the centre leaves the chat unpainted, and its old
/// Copy button gives no tooltip where the page is.
#[test]
fn the_chat_behind_a_page_gives_no_tooltip() {
    let e = setup();
    let chat = format!("settle\n{OPEN}{SUBMIT}{}", reviewed());
    let st = go(&e, &chat);
    let i = st["agent"]["view"]["acts"].as_array().unwrap().iter().position(|a| a["act"].as_str().unwrap().starts_with("Copy(")).expect("a Copy act");
    let ptr = format!("/agent/view/acts/{i}/rect");
    let st = go(&e, &format!("{chat}move 700 700\nwait 50\nmove-to {ptr}\nwait 700\n"));
    assert_eq!(st["tooltip"]["shown"], "Copy", "{}", st["tooltip"]);
    let st = go(&e, &format!("{chat}cmd ferrum.agentMode.showProjects\nsettle\nmove 700 700\nwait 50\nmove-to {ptr}\nwait 700\n"));
    assert!(st["tooltip"]["shown"].is_null(), "a tooltip of the chat over the Projects page: {}", st["tooltip"]);
}
