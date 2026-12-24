//! Clicking web addresses and file paths in the agent's answers: what is clickable, the hover
//! (pointing hand, underline, tooltip), a click on a path (a tab at its line; Agent Mode's side
//! pane; a toast when the file is missing or refused), a click on an address (the scripted run
//! records it and starts no browser) and a drag over a link that still selects. The real
//! `ferrum` in scripted headless mode with the fake `claude`.
#![cfg(unix)]

#[path = "agent_env/mod.rs"]
mod agent_env;
#[path = "agent_vault_env/mod.rs"]
mod agent_vault_env;

use agent_env::{dump, state, turn_done};
use agent_vault_env::*;
use serde_json::{Value, json};

const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"where is it\"}\n";

fn chat(reply: &str) -> agent_env::Env {
    let e = agent_env::env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code", "ferrum.features.vault": false}));
    claude_with(&e, json!({"turns": [[{"text": reply}]]}));
    std::fs::create_dir_all(e.ws.join("data")).unwrap();
    std::fs::write(e.ws.join("data/out.json"), "{\n  \"a\": 1,\n  \"b\": 2,\n  \"c\": 3\n}\n").unwrap();
    e
}

/// Open the chat, send one message and wait until the answer is on screen.
fn shown() -> String {
    format!("{OPEN_CLAUDE}{SUBMIT}{}settle\nwait 400\nsettle\n", turn_done(0))
}

fn go(e: &agent_env::Env, script: &str) -> Value {
    let (code, out) = run_vault(e, &format!("{script}{}", dump(e, "a.json")));
    assert_eq!(code, 0, "{out}");
    state(e, "a.json")
}

fn links(st: &Value) -> Vec<Value> {
    st["chat"]["transcript"]["links"].as_array().cloned().unwrap_or_default()
}

fn kinds(st: &Value) -> Vec<(String, String)> {
    links(st).iter().map(|l| (l["kind"].as_str().unwrap_or("").to_string(), l["text"].as_str().unwrap_or("").to_string())).collect()
}

fn centre(st: &Value, i: usize) -> (f64, f64) {
    let r = &links(st)[i]["rects"][0];
    (r[0].as_f64().unwrap() + r[2].as_f64().unwrap() / 2.0, r[1].as_f64().unwrap() + r[3].as_f64().unwrap() / 2.0)
}

fn path_of(st: &Value) -> String {
    st["active"]["path"].as_str().unwrap_or("").to_string()
}

#[test]
fn paths_and_addresses_in_the_answer_are_the_targets() {
    let e = chat("Saved to `data/out.json:3` and see https://example.com/docs?a=1&b=2. Also [the site](https://example.com/x), [bad](javascript:alert(1)) and e.g. 1/2 or v1.2 here.");
    let st = go(&e, &shown());
    assert_eq!(
        kinds(&st),
        vec![
            ("file".to_string(), "data/out.json:3".to_string()),
            ("url".to_string(), "https://example.com/docs?a=1&b=2".to_string()),
            ("url".to_string(), "the site".to_string()),
        ],
        "{}",
        st["chat"]["transcript"]["links"]
    );
    assert_eq!(links(&st)[0]["dest"], "data/out.json");
    assert_eq!(links(&st)[0]["line"], 3);
}

#[test]
fn a_cell_of_a_table_can_hold_a_target() {
    let e = chat("| file | note |\n|---|---|\n| `data/out.json` | https://example.com/t |");
    let st = go(&e, &shown());
    assert_eq!(kinds(&st), vec![("file".to_string(), "data/out.json".to_string()), ("url".to_string(), "https://example.com/t".to_string())]);
    let t = &st["chat"]["tables"][0]["rect"];
    let (x, y) = centre(&st, 0);
    assert!(x > t[0].as_f64().unwrap() && x < t[0].as_f64().unwrap() + t[2].as_f64().unwrap() && y > t[1].as_f64().unwrap() && y < t[1].as_f64().unwrap() + t[3].as_f64().unwrap(), "inside the table: {t} {x} {y}");
    // a click on it opens the file
    let st = go(&e, &format!("{}click {x} {y}\nwait-for 15000 /active/loaded == true\nsettle\n", shown()));
    assert!(path_of(&st).ends_with("data/out.json"), "{}", st["active"]);
}

#[test]
fn hovering_a_target_shows_the_hand_an_underline_and_a_tooltip() {
    let e = chat("Saved to `data/out.json` and https://example.com/docs");
    let st = go(&e, &shown());
    assert_eq!(st["cursor"], "Default", "no target under the pointer");
    assert!(st["chat"]["transcript"]["linkHover"].is_null());
    let st = go(&e, &format!("{}move-to /chat/transcript/links/0/rects/0\nwait 700\n", shown()));
    assert_eq!(st["cursor"], "Pointer", "{}", st["cursor"]);
    assert_eq!(st["chat"]["transcript"]["linkHover"]["text"], "data/out.json");
    assert_eq!(st["tooltip"]["shown"], "Open in Ferrum", "{}", st["tooltip"]);
    let st = go(&e, &format!("{}move-to /chat/transcript/links/1/rects/0\nwait 700\n", shown()));
    assert_eq!(st["chat"]["transcript"]["linkHover"]["text"], "https://example.com/docs");
    assert_eq!(st["tooltip"]["shown"], "Open in browser", "{}", st["tooltip"]);
    // an address written as plain text has a link's colour, a path keeps its own
    let links = st["chat"]["transcript"]["links"].as_array().unwrap();
    assert_eq!(links.len(), 2);
    assert_ne!(links[0]["color"], links[1]["color"], "{links:?}");
    // off the target: the arrow again, no tooltip
    let st = go(&e, &format!("{}move-to /chat/transcript/links/0/rects/0\nwait 700\nmove 5 5\nwait 50\n", shown()));
    assert_eq!(st["cursor"], "Default", "{}", st["cursor"]);
    assert!(st["chat"]["transcript"]["linkHover"].is_null());
    assert!(st["tooltip"]["shown"].is_null(), "{}", st["tooltip"]);
}

#[test]
fn hovering_causes_one_repaint_and_nothing_while_the_pointer_rests() {
    let e = chat("Saved to `data/out.json` for you");
    let st = go(&e, &shown());
    let (x, y) = centre(&st, 0);
    let a = go(&e, &format!("{}move {x} {y}\nsettle\n", shown()));
    let b = go(&e, &format!("{}move {x} {y}\nsettle\nmove {} {y}\nsettle\nmove {x} {y}\nsettle\n", shown(), x + 1.0));
    let (ra, rb) = (a["redraws"].as_u64().unwrap(), b["redraws"].as_u64().unwrap());
    // moving inside the same target does not repaint on its own account
    assert!(rb <= ra + 2, "redraws {ra} -> {rb}");
}

#[test]
fn a_click_opens_the_file_in_a_tab_at_its_line_and_takes_the_focus() {
    let e = chat("Look at `data/out.json:3:2` now");
    let st = go(&e, &shown());
    let (x, y) = centre(&st, 0);
    let st = go(&e, &format!("{}click {x} {y}\nwait-for 15000 /active/loaded == true\nsettle\n", shown()));
    assert!(path_of(&st).ends_with("data/out.json"), "{}", st["active"]);
    assert_eq!(st["active"]["cursors"][0]["line"], 3, "{}", st["active"]["cursors"]);
    assert_eq!(st["focus"], "editor", "a click is the user's own action");
    assert!(st["active"]["readOnly"].is_null(), "inside the folder: editable");
    assert_eq!(std::fs::read_to_string(e.ws.join("data/out.json")).unwrap(), "{\n  \"a\": 1,\n  \"b\": 2,\n  \"c\": 3\n}\n");
}

#[test]
fn more_than_five_clicks_in_a_turn_all_open() {
    let e = chat("`data/a.txt` `data/b.txt` `data/c.txt` `data/d.txt` `data/e.txt` `data/f.txt` `data/g.txt`");
    for n in ["a", "b", "c", "d", "e", "f", "g"] {
        std::fs::write(e.ws.join(format!("data/{n}.txt")), n).unwrap();
    }
    let st = go(&e, &shown());
    assert_eq!(links(&st).len(), 7);
    let mut s = shown();
    for i in 0..7 {
        let (x, y) = centre(&st, i);
        s.push_str(&format!("click {x} {y}\nsettle\nwait 100\n"));
    }
    let st = go(&e, &s);
    let tabs = st["tabs"].as_array().map(|t| t.len()).unwrap_or(0);
    assert!(tabs >= 7, "every click opened its file: {}", st["tabs"]);
    assert!(st["notifications"].as_array().unwrap().is_empty(), "{}", st["notifications"]);
}

#[test]
fn a_missing_file_gives_a_toast_with_its_name() {
    let e = chat("It is in `data/missing.json` I think");
    let st = go(&e, &shown());
    let (x, y) = centre(&st, 0);
    let st = go(&e, &format!("{}click {x} {y}\nsettle\nwait 300\nsettle\n", shown()));
    assert_eq!(st["notifications"], json!(["File not found: missing.json"]), "{}", st["notifications"]);
    assert!(path_of(&st).is_empty(), "nothing opened: {}", st["active"]);
}

#[test]
fn ferrums_own_files_are_refused_the_same_way_the_agent_tool_does() {
    let e = chat("Your keys are in `$VAULT` really");
    let vault = e.cfg.join("vault/vault.bin");
    std::fs::create_dir_all(vault.parent().unwrap()).unwrap();
    std::fs::write(&vault, b"not a real vault").unwrap();
    let script = std::fs::read_to_string(e.root.join("bin/claude.json")).unwrap().replace("$VAULT", &vault.to_string_lossy());
    std::fs::write(e.root.join("bin/claude.json"), script).unwrap();
    let st = go(&e, &shown());
    assert_eq!(kinds(&st).len(), 1, "{}", st["chat"]["transcript"]["links"]);
    let (x, y) = centre(&st, 0);
    let st = go(&e, &format!("{}click {x} {y}\nsettle\nwait 300\nsettle\n", shown()));
    assert_eq!(st["notifications"], json!(["Ferrum does not open this file"]), "{}", st["notifications"]);
    assert!(path_of(&st).is_empty(), "the vault file did not open: {}", st["active"]);
    assert!(!st.to_string().contains("not a real vault"));
}

#[test]
fn a_click_on_an_address_hands_it_to_the_opener() {
    let e = chat("Docs: https://example.com/docs?a=1 and [mail](mailto:me@example.com)");
    let st = go(&e, &shown());
    let (x, y) = centre(&st, 0);
    let st = go(&e, &format!("{}click {x} {y}\nsettle\n", shown()));
    assert_eq!(st["agent"]["openFile"]["clickedUrls"], json!(["https://example.com/docs?a=1"]), "{}", st["agent"]["openFile"]);
    assert!(st["notifications"].as_array().unwrap().is_empty());
    let (x, y) = centre(&go(&e, &shown()), 1);
    let st = go(&e, &format!("{}click {x} {y}\nsettle\n", shown()));
    assert_eq!(st["agent"]["openFile"]["clickedUrls"], json!(["mailto:me@example.com"]));
}

#[test]
fn a_drag_that_starts_on_a_link_selects_and_opens_nothing() {
    let e = chat("Docs: https://example.com/docs and more words after it");
    let st = go(&e, &shown());
    let r = &links(&st)[0]["rects"][0];
    let (x, y, w) = (r[0].as_f64().unwrap(), r[1].as_f64().unwrap() + r[3].as_f64().unwrap() / 2.0, r[2].as_f64().unwrap());
    let st = go(&e, &format!("{}drag {} {y} {} {y}\nsettle\n", shown(), x + 2.0, x + w + 60.0));
    let sel = st["chat"]["transcript"]["selection"]["text"].as_str().unwrap_or("");
    assert!(sel.contains("example.com") && sel.len() > 10, "selected: {:?}", sel);
    assert_eq!(st["agent"]["openFile"]["clickedUrls"], json!([]), "a drag is not a click");
    // a click without movement afterwards still opens it
    let st = go(&e, &format!("{}click {} {y}\nsettle\n", shown(), x + 4.0));
    assert_eq!(st["agent"]["openFile"]["clickedUrls"], json!(["https://example.com/docs"]));
}

#[test]
#[cfg(target_os = "linux")]
fn in_agent_mode_a_click_opens_the_file_in_the_side_pane() {
    let e = chat("Look at `data/out.json:2` now");
    let s = format!("{OPEN_CLAUDE}{SUBMIT}{}settle\nwait 400\nsettle\n{}", turn_done(0), dump(&e, "pre.json"));
    let (code, out) = run_vault_agent_mode(&e, &s);
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "pre.json");
    assert_eq!(st["mode"], "agent");
    assert_eq!(kinds(&st).len(), 1, "{}", st["chat"]["transcript"]);
    let (x, y) = centre(&st, 0);
    let s = format!("{OPEN_CLAUDE}{SUBMIT}{}settle\nwait 400\nsettle\nclick {x} {y}\nsettle\nwait 300\nsettle\n{}", turn_done(0), dump(&e, "a.json"));
    let (code, out) = run_vault_agent_mode(&e, &s);
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "a.json");
    let p = &st["agentMode"]["pane"];
    assert_eq!(p["kind"], "doc", "{p}");
    assert_eq!(p["title"], "out.json", "{p}");
    assert_eq!(p["line"], 2, "{p}");
    assert_eq!(p["readOnly"], true, "{p}");
    assert!(st["active"].is_null() || st["active"]["path"].is_null(), "no editor tab in Agent Mode");
}
