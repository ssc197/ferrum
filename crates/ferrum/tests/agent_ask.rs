//! Claude Code's `AskUserQuestion` end to end: the fake `claude` sends the tool's
//! `can_use_tool` request, the chat shows a question card, and the answer the fake logs is
//! the documented shape (the input with `answers` keyed by question text) or a deny. The
//! scenarios also run on a remote host (`agent_remote` compiles this file as a module).
#![cfg(unix)]

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");
const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"go\"}\n";
const OPEN_CLAUDE: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n";
const CARD: &str = "wait-for 20000 /agent/cards >= 1\n";

fn input() -> Value {
    json!({"questions":[
        {"question":"Which library?","header":"Library","multiSelect":false,"options":[{"label":"A","description":"first"},{"label":"B","description":"second"}]},
        {"question":"Which checks?","header":"Checks","multiSelect":true,"options":[{"label":"lint","description":"l"},{"label":"test","description":"t"}]}
    ]})
}

fn ask(rid: &str, tool: &str, input: Value) -> Value {
    json!({"ask": {"subtype":"can_use_tool","tool_name":tool,"input":input,"tool_use_id":"toolu_q","requires_user_interaction":true},
        "id": rid, "allow":[{"text":"ANSWERED"}], "deny":[{"text":"DECLINED"}]})
}

fn env_claude(script: Value) -> Env {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(FAKE_CLAUDE, bin.join("claude")).unwrap();
    std::fs::write(bin.join("claude.json"), script.to_string().replace("$ROOT", &e.ws.to_string_lossy())).unwrap();
    e
}

/// The control responses the fake received, keyed by request id.
fn answers(e: &Env) -> Vec<(String, Value)> {
    let log = std::fs::read_to_string(e.root.join("bin/claude.log")).unwrap_or_default();
    log.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| {
            let r = v.get("in")?;
            (r["type"] == "control_response").then(|| (r["response"]["request_id"].as_str().unwrap_or("").to_string(), r["response"]["response"].clone()))
        })
        .filter(|(id, _)| id.starts_with('q'))
        .collect()
}

fn session(script: Value, keys: &str, wait: &str) -> (Env, Value) {
    let e = env_claude(script);
    let s = format!("{OPEN_CLAUDE}{SUBMIT}{CARD}cmd agent.showPermission {{\"id\": 1}}\n{keys}{wait}{}", dump(&e, "end.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let end = state(&e, "end.json");
    (e, end)
}

const DONE: &str = "wait-for 20000 /agent/conns/0/turns/0/running == false\n";

/// Both questions answered by the keyboard: A; lint + test.
const ANSWER_KEYS: &str = "advance 500\nkey space\nkey tab\nkey space\nkey down\nkey space\nkey tab\nkey enter\n";

#[test]
fn answering_sends_the_documented_shape_and_collapses_the_card() {
    let (e, end) = session(json!({"turns": [[ask("q1", "AskUserQuestion", input())]]}), ANSWER_KEYS, DONE);
    let a = answers(&e);
    assert_eq!(a.len(), 1, "{a:?}");
    let r = &a[0].1;
    assert_eq!(r["behavior"], "allow", "{r}");
    assert_eq!(r["updatedInput"]["questions"], input()["questions"]);
    assert_eq!(r["updatedInput"]["answers"], json!({"Which library?": "A", "Which checks?": "lint, test"}), "{r}");
    let c = &end["agent"]["cards"][0];
    assert_eq!(c["answer"], "Answered", "{c}");
    assert_eq!(c["summary"], json!([["Library", "A"], ["Checks", "lint, test"]]), "{c}");
    assert!(end["agent"]["conns"][0]["transcript"].to_string().contains("ANSWERED"));
}

#[test]
fn other_free_text_is_the_answer() {
    // q1: Other (Down x2 from A lands on Other: A, B, Other), type, then q2 lint, Submit
    let keys = "advance 500\nkey down\nkey down\nkey space\ntype my own\nkey tab\nkey space\nkey tab\nkey enter\n";
    let (e, _) = session(json!({"turns": [[ask("q1", "AskUserQuestion", input())]]}), keys, DONE);
    let a = answers(&e);
    assert_eq!(a[0].1["behavior"], "allow", "{a:?}");
    assert_eq!(a[0].1["updatedInput"]["answers"], json!({"Which library?": "my own", "Which checks?": "lint"}), "{a:?}");
}

#[test]
fn submit_does_nothing_until_every_question_is_answered() {
    // only q1 answered, then Tab Tab (Submit) and Enter: no answer; then Skip
    let keys = "advance 500\nkey space\nkey tab\nkey tab\nkey enter\n";
    let (e, end) = session(json!({"turns": [[ask("q1", "AskUserQuestion", input()), {"text": "x"}]]}), keys, "wait 300\n");
    assert!(answers(&e).is_empty(), "Submit with an unanswered question sent nothing");
    assert_eq!(end["agent"]["cards"][0]["answer"], Value::Null);
    assert_eq!(end["agent"]["cards"][0]["picked"], json!([[true, false], [false, false]]));
}

#[test]
fn skip_is_a_deny() {
    // from the first option: Tab (q2), Tab (Submit), Tab (Skip), Enter
    let keys = "advance 500\nkey tab\nkey tab\nkey tab\nkey enter\n";
    let (e, end) = session(json!({"turns": [[ask("q1", "AskUserQuestion", input())]]}), keys, DONE);
    let a = answers(&e);
    assert_eq!(a[0].1["behavior"], "deny", "{a:?}");
    assert!(a[0].1.get("updatedInput").is_none());
    assert_eq!(end["agent"]["cards"][0]["answer"], "Skipped (you declined to answer)");
    assert!(end["agent"]["conns"][0]["transcript"].to_string().contains("DECLINED"));
}

#[test]
fn stop_denies_and_the_card_is_inert() {
    let e = env_claude(json!({"turns": [[ask("q1", "AskUserQuestion", input()), {"wait_interrupt": []}]]}));
    let s = format!("{OPEN_CLAUDE}{SUBMIT}{CARD}key escape\nwait-for 20000 /agent/conns/0/turns/0/running == false\n{}", dump(&e, "end.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let a = answers(&e);
    assert_eq!(a[0].1["behavior"], "deny", "{a:?}");
    assert_eq!(a[0].1["interrupt"], true);
    let c = &state(&e, "end.json")["agent"]["cards"][0];
    assert!(c["answer"].as_str().unwrap_or("").starts_with("Cancelled"), "{c}");
}

#[test]
fn input_inside_the_guard_does_nothing() {
    // Space / Enter at once, no clock advance: nothing selected, nothing answered
    let (e, end) = session(json!({"turns": [[ask("q1", "AskUserQuestion", input()), {"text": "x"}]]}), "key space\nkey enter\nkey tab\nkey space\n", "wait 200\n");
    let c = &end["agent"]["cards"][0];
    assert_eq!(c["picked"], json!([[false, false], [false, false]]), "{c}");
    assert_eq!(c["answer"], Value::Null);
    assert!(answers(&e).is_empty());
}

#[test]
fn a_superseded_card_is_inert() {
    // the same tool call asks again (other question text): the old card is withdrawn, the
    // old request is denied, the new card answers
    let again = json!({"questions":[{"question":"Which one now?","header":"Again","multiSelect":false,"options":[{"label":"X","description":""},{"label":"Y","description":""}]}]});
    let req = |rid: &str, inp: Value| json!({"emit": {"type":"control_request","request_id":rid,"request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":inp,"tool_use_id":"toolu_q","requires_user_interaction":true}}});
    let script = json!({"turns": [[req("q1", input()), req("q2", again), {"wait_interrupt": [{"text":"END"}]}]]});
    let e = env_claude(script);
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}wait-for 20000 /agent/cards >= 2\ncmd agent.showPermission {{\"id\": 2}}\nadvance 500\nkey space\nkey tab\nkey enter\nwait 300\n{}",
        dump(&e, "end.json")
    );
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let end = state(&e, "end.json");
    let cards = end["agent"]["cards"].as_array().unwrap();
    assert!(cards[0]["answer"].as_str().unwrap_or("").starts_with("Superseded"), "{cards:?}");
    assert_eq!(cards[1]["answer"], "Answered", "{cards:?}");
    let a = answers(&e);
    let old = a.iter().find(|(id, _)| id == "q1").expect("the old request was answered");
    assert_eq!(old.1["behavior"], "deny");
    let new = a.iter().find(|(id, _)| id == "q2").unwrap();
    assert_eq!(new.1["behavior"], "allow");
    assert_eq!(new.1["updatedInput"]["answers"], json!({"Which one now?": "X"}));
}

#[test]
fn a_hidden_chat_gets_a_toast_that_cannot_answer() {
    let e = env_claude(json!({"turns": [[ask("q1", "AskUserQuestion", input())]]}));
    let s = format!("{OPEN_CLAUDE}cmd workbench.action.toggleAuxiliaryBar\n{SUBMIT}wait-for 15000 /toasts >= 1\n{}", dump(&e, "t.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let t = state(&e, "t.json");
    let toast = &t["toasts"][0];
    assert_eq!(toast["buttons"], json!(["Show"]), "{toast}");
    assert!(toast["message"].as_str().unwrap().contains("is asking you a question"), "{toast}");
    assert_eq!(t["agent"]["cards"][0]["answer"], Value::Null);
    assert!(answers(&e).is_empty());
}

#[test]
fn unsupported_interactions_are_declined_with_the_new_wording() {
    for (tool, inp) in [("SomethingNew", json!({"x": 1})), ("AskUserQuestion", json!({"questions": "nope"}))] {
        let e = env_claude(json!({"turns": [[ask("q1", tool, inp), {"text": "after"}]]}));
        let s = format!("{OPEN_CLAUDE}{SUBMIT}{DONE}{}", dump(&e, "end.json"));
        let (code, out) = run(&e, &s, &[&p(&e.ws)]);
        assert_eq!(code, 0, "{out}");
        let a = answers(&e);
        assert_eq!(a[0].1["behavior"], "deny", "{a:?}");
        let end = state(&e, "end.json");
        let want = format!("Claude Code asked for input Ferrum cannot show yet ('{tool}'). It was told you declined; reply in the chat instead.");
        assert!(end["agent"]["extras"].to_string().contains(&want), "{}", end["agent"]["extras"]);
        assert_eq!(end["agent"]["cards"].as_array().map(Vec::len), Some(0));
    }
}

#[test]
fn a_pending_question_costs_zero_wakes() {
    let e = env_claude(json!({"turns": [[ask("q1", "AskUserQuestion", input())]]}));
    let s = format!("{OPEN_CLAUDE}{SUBMIT}{CARD}cmd agent.showPermission {{\"id\": 1}}\nsettle\nwait 800\nblur\nwait 300\n{}wait 3000\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(b["agent"]["cards"][0]["answer"], Value::Null, "still pending");
    assert_eq!(a["wakes"], b["wakes"], "a pending question woke the UI");
    assert_eq!(a["redraws"], b["redraws"]);
    assert_eq!(b["timers"], a["timers"], "no timer armed while the question waits: {}", b["timers"]);
}

/// Screenshots of the question card (run by hand, then look at the PNGs):
/// `FERRUM_SHOTS=/some/dir cargo test -p ferrum --test agent_ask -- --ignored`.
#[test]
#[ignore]
fn question_card_screenshots() {
    let dir = std::path::PathBuf::from(std::env::var("FERRUM_SHOTS").unwrap_or_else(|_| "/tmp/ferrum-ask-shots".into()));
    std::fs::create_dir_all(&dir).unwrap();
    let e = env_claude(json!({"turns": [[ask("q1", "AskUserQuestion", input())]]}));
    let script = format!(
        "{OPEN_CLAUDE}{SUBMIT}{CARD}cmd agent.showPermission {{\"id\": 1}}\nadvance 600\nwait 300\nshot {}\nkey space\nkey tab\nkey space\nkey down\nkey space\nkey tab\nwait 200\nshot {}\nkey enter\nwait 300\nshot {}\n",
        dir.join("question-card.png").display(),
        dir.join("question-card-filled.png").display(),
        dir.join("question-card-answered.png").display()
    );
    let script_path = e.root.join("shots.txt");
    std::fs::write(&script_path, script).unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--size").arg("1000x760").arg("--script").arg(&script_path).arg(&e.ws).env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", e.root.join("state")).env("FERRUM_LOG", "warn").env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()));
    let o = cmd.output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
}
