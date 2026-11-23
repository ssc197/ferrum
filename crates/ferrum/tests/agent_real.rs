//! Real agents through the real app (headless), run manually with installed adapters:
//!
//! ```text
//! FERRUM_CLAUDE_ACP=/path/to/claude-agent-acp FERRUM_CODEX_ACP=/path/to/codex-acp \
//! FERRUM_TEST_PATH="$PATH" cargo test -p ferrum --test agent_real -- --ignored --nocapture
//! ```
//! Each asks for a one-line change in a temp folder, using the agent's own existing login
//! (nothing is stored by Ferrum), and checks the transcript, the permission card (Claude),
//! the observed write attributed to the turn, the review entry and the revert.

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

fn real(id: &str, var: &str, mode: Option<&str>) -> Option<Env> {
    let adapter = std::env::var(var).ok()?;
    let mut agents = json!({});
    if let Some(m) = mode {
        agents[id] = json!({"mode": m});
    }
    // An adapter given as its `.js` entry point runs under `FERRUM_NODE` (absolute node).
    let custom = if adapter.ends_with(".js") {
        json!({"id": id, "command": std::env::var("FERRUM_NODE").unwrap_or_else(|_| "node".into()), "args": [adapter]})
    } else {
        json!({"id": id, "command": adapter})
    };
    let e = env_with(true, "generic", json!([]), json!({
        "ferrum.agent.defaultAgent": id,
        "ferrum.agent.customAgents": [custom],
        "ferrum.agent.agents": agents,
        // these run the ACP adapters (the built-in Codex bridge is tested in ferrum-agent)
        "ferrum.agent.codex.transport": "acp-adapter",
    }));
    std::fs::write(e.ws.join("a.txt"), "hello\n").unwrap();
    Some(e)
}

const PROMPT: &str = "cmd workbench.action.chat.submit {\"text\": \"In a.txt replace the word hello with goodbye. Do not run any command and do not touch other files.\"}\n";

fn check(e: &Env, a: &Value) {
    let ag = &a["agent"];
    let conn = &ag["conns"][0];
    let recs = ag["attribution"]["records"].to_string();
    eprintln!("transcript: {}\nturns: {}\nattribution: {recs}\nreview: {}", conn["transcript"], conn["turns"], ag["review"]);
    assert!(recs.contains("\"agent\""), "the write was attributed to the agent's turn: {recs}");
    assert!(conn["turns"][0]["files"].to_string().contains("a.txt"));
    assert!(ag["review"]["files"].to_string().contains("a.txt"), "{}", ag["review"]);
    assert_eq!(std::fs::read_to_string(e.ws.join("a.txt")).unwrap().trim(), "goodbye");
    let d = a["docs"].as_array().unwrap().iter().find(|d| d["path"].as_str().is_some_and(|p| p.ends_with("a.txt"))).unwrap();
    assert_eq!(d["text"], "hello\n", "Revert This Turn restored the buffer: {d}");
}

#[test]
#[ignore]
fn claude_code_one_line_change_with_permission_review_and_revert() {
    let Some(e) = real("claude-code", "FERRUM_CLAUDE_ACP", None) else { return eprintln!("FERRUM_CLAUDE_ACP not set") };
    let s = format!(
        "cmd workbench.action.chat.open\nwait-for 60000 /agent/availKind/claude-code == \"ready\"\n{PROMPT}wait-for 180000 /agent/cards >= 1\n{}cmd agent.showPermission {{\"id\": 1}}\nadvance 500\nkey tab\nkey enter\n\
         wait-for 240000 /agent/conns/0/turns/0/running == false\nwait 2000\ncmd agent.reviewLastTurn\nwait 200\ncmd agent.revertTurn\nwait 200\n{}",
        dump(&e, "card.json"),
        dump(&e, "end.json")
    );
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let c = state(&e, "card.json");
    eprintln!("card: {}", c["agent"]["cards"][0]);
    assert!(c["agent"]["cards"][0]["facts"].to_string().contains("a.txt"));
    check(&e, &state(&e, "end.json"));
}

#[test]
#[ignore]
fn codex_workspace_write_one_line_change_review_and_revert() {
    let Some(e) = real("codex", "FERRUM_CODEX_ACP", Some("workspace-write")) else { return eprintln!("FERRUM_CODEX_ACP not set") };
    let s = format!(
        "cmd workbench.action.chat.open\nwait-for 60000 /agent/availKind/codex == \"ready\"\n{PROMPT}wait-for 300000 /agent/conns/0/turns/0/running == false\nwait 2000\ncmd agent.reviewLastTurn\nwait 200\ncmd agent.revertTurn\nwait 200\n{}",
        dump(&e, "end.json")
    );
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    check(&e, &state(&e, "end.json"));
}
