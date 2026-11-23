//! Inline chat (Ctrl+I) end to end with the fake agent: accept (one undo step, agent
//! author, never on disk), discard, stale proposal.

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

const SRC: &str = "fn b() { 1 }\nfn c() {}\n";

fn reply() -> Value {
    json!([[{"text": "Here:\n```rust\nfn b() { 2 }\n```\n"}]])
}

fn setup() -> Env {
    let e = env(true, "claude", reply());
    std::fs::write(e.ws.join("b.rs"), SRC).unwrap();
    e
}

fn active_text(v: &Value) -> String {
    v["active"]["text"].as_str().unwrap_or("").to_string()
}

// Ctrl+I starts nothing; the first Enter starts the agent.
const ASK: &str = "settle\nkey ctrl+i\ntype return 2\nkey enter\nwait-for 15000 /agent/inline/hasProposal == true\n";

#[test]
fn inline_edit_accept_is_one_agent_undo_step_in_the_buffer_only() {
    let e = setup();
    let s = format!("{ASK}{}key ctrl+enter\n{}key ctrl+z\n{}", dump(&e, "proposal.json"), dump(&e, "accepted.json"), dump(&e, "undone.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws), &p(&e.ws.join("b.rs"))]);
    assert_eq!(code, 0, "{out}");
    let pr = state(&e, "proposal.json");
    let inl = &pr["agent"]["inline"];
    assert_eq!(inl["phase"], "Proposal", "{inl}");
    assert_eq!(inl["diff"], json!(["- fn b() { 1 }", "+ fn b() { 2 }"]), "{inl}");
    assert!(inl["status"].as_str().unwrap().contains("Proposal in"), "latency is reported: {inl}");
    assert_eq!(active_text(&pr), SRC, "nothing applied before Accept");
    let a = state(&e, "accepted.json");
    assert_eq!(active_text(&a), "fn b() { 2 }\nfn c() {}\n");
    assert_eq!(a["active"]["dirty"], true);
    assert!(a["active"]["authorBytes"].to_string().contains("gent"), "{}", a["active"]["authorBytes"]);
    assert_eq!(a["agent"]["inline"]["visible"], false);
    assert_eq!(std::fs::read_to_string(e.ws.join("b.rs")).unwrap(), SRC, "never written to disk");
    assert_eq!(active_text(&state(&e, "undone.json")), SRC, "one undo step");
}

#[test]
fn inline_edit_discard_and_stale_proposal() {
    let e = setup();
    let f = p(&e.ws.join("b.rs"));
    let s = format!("{ASK}write-file {f} fn b() {{ 9 }}\\n\nwait-for 10000 /agent/inline/phase == \"Stale\"\nkey ctrl+enter\n{}key escape\n{}", dump(&e, "stale.json"), dump(&e, "closed.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws), &f]);
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "stale.json");
    assert_eq!(active_text(&st), "fn b() { 9 }\n", "a stale proposal is never applied");
    assert!(st["agent"]["inline"]["status"].as_str().unwrap().contains("changed"), "{}", st["agent"]["inline"]);
    let c = state(&e, "closed.json");
    assert_eq!(c["agent"]["inline"]["visible"], false);
    assert_eq!(active_text(&c), "fn b() { 9 }\n");
}
