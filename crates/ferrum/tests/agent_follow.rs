//! Activity, follow, presence, catch-up and audit flags end to end (fake agent).

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"go\"}\n";

fn many_lines(n: usize) -> String {
    (1..=n).map(|i| format!("line {i}\n")).collect()
}

fn long_turn() -> Value {
    json!([[
        {"tool": {"id": "r1", "kind": "read", "title": "Read b.txt", "status": "completed", "locations": [{"path": "$ROOT/b.txt", "line": 10}]}},
        {"sleep_ms": 1000},
        {"tool": {"id": "r2", "kind": "read", "title": "Read a.txt", "status": "completed", "locations": [{"path": "$ROOT/a.txt", "line": 400}]}},
        {"sleep_ms": 1000},
        {"write_disk": {"path": "$ROOT/c.txt", "content": "changed\n"}},
        {"sleep_ms": 1000},
        {"tool": {"id": "r3", "kind": "read", "title": "Read b.txt", "status": "completed", "locations": [{"path": "$ROOT/b.txt", "line": 300}]}},
        {"sleep_ms": 1000},
        {"text": "done"}
    ]])
}

fn files(e: &Env) {
    std::fs::write(e.ws.join("a.txt"), many_lines(600)).unwrap();
    std::fs::write(e.ws.join("b.txt"), many_lines(600)).unwrap();
    std::fs::write(e.ws.join("c.txt"), "old\n").unwrap();
}

#[test]
fn side_follow_never_moves_the_users_editor() {
    let e = env(true, "claude", long_turn());
    files(&e);
    let s = format!(
        "settle\n{}{OPEN}cmd workbench.action.focusActiveEditorGroup\ncmd agent.followInSideGroup\n{}{SUBMIT}\
         wait 300\ntype abc\nwait 1200\ntype def\nwait 1200\nkey right\ntype g\n{}wait 400\n{}",
        dump(&e, "before.json"),
        dump(&e, "start.json"),
        turn_done(0),
        dump(&e, "after.json")
    );
    let (code, out) = run(&e, &s, &[&p(&e.ws), &p(&e.ws.join("a.txt"))]);
    assert_eq!(code, 0, "{out}");
    let (b, a) = (state(&e, "before.json"), state(&e, "after.json"));
    // The user's group: same document, the cursor exactly where the user's own typing put
    // it, the same scroll, still the active group with focus in the editor.
    assert_eq!(a["activeGroup"], 0, "{}", a["agent"]["follow"]);
    assert_eq!(a["focus"], "editor");
    assert_eq!(a["active"]["path"], b["active"]["path"]);
    assert_eq!(a["active"]["cursors"], json!([{"line": 1, "col": 9}]), "only the user's typing moved the cursor");
    assert_eq!(a["active"]["scrollTop"], b["active"]["scrollTop"], "following never scrolls the user's editor");
    assert_eq!(a["active"]["selections"], json!([]));
    assert!(a["active"]["text"].as_str().unwrap().starts_with("abcdeflg"), "{}", &a["active"]["text"].as_str().unwrap()[..20]);
    // ... while the agent group followed: several hops, now showing the last target.
    let f = &a["agent"]["follow"];
    assert_eq!(f["agentGroup"], 1, "{f}");
    assert!(f["hops"].as_u64().unwrap() >= 2, "{f}");
    assert_eq!(f["paused"], false, "typing in the user's group does not pause following");
    let tabs: Vec<&Value> = a["tabs"].as_array().unwrap().iter().filter(|t| t["group"] == 1).collect();
    assert!(!tabs.is_empty());
    // Presence: b.txt read (twice, claimed), c.txt edited.
    let d = &f["decorFiles"];
    assert!(d.to_string().contains("b.txt") && d.to_string().contains("c.txt"), "{d}");
}

#[test]
fn interacting_with_the_agent_group_pauses_following_until_resumed() {
    let e = env(true, "claude", long_turn());
    files(&e);
    let s = format!(
        "settle\n{OPEN}cmd agent.followInSideGroup\n{SUBMIT}wait-for 10000 /agent/follow/agentGroup == 1\n\
         scroll 800 300 120\n{}cmd agent.resumeFollowing\n{}{}{}",
        dump(&e, "paused.json"),
        dump(&e, "resumed.json"),
        turn_done(0),
        dump(&e, "end.json")
    );
    let (code, out) = run(&e, &s, &[&p(&e.ws), &p(&e.ws.join("a.txt"))]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "paused.json")["agent"]["follow"]["paused"], true, "{}", state(&e, "paused.json")["agent"]["follow"]);
    assert_eq!(state(&e, "resumed.json")["agent"]["follow"]["paused"], false);
}

#[test]
fn peek_shows_an_excerpt_without_opening_a_group() {
    let e = env(true, "claude", long_turn());
    files(&e);
    let s = format!("settle\n{OPEN}cmd agent.followPeek\n{SUBMIT}wait-for 10000 /agent/follow/peek != null\n{}", dump(&e, "a.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws), &p(&e.ws.join("a.txt"))]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["groups"], 1, "peek opens no editor group");
    assert_eq!(a["agent"]["follow"]["mode"], "Peek");
}

#[test]
fn catch_up_banner_after_being_away_and_audit_flags_with_evidence() {
    let turns = json!([[
        {"tool": {"id": "r1", "kind": "read", "title": "Read b.txt", "status": "completed", "locations": [{"path": "$ROOT/b.txt"}]}},
        {"write_disk": {"path": "$ROOT/c.txt", "content": "changed\n"}},
        {"tool": {"id": "x1", "kind": "execute", "title": "cargo test", "status": "failed", "rawInput": {"command": "cargo test"}}},
        {"sleep_ms": 900},
        {"text": "done"}
    ]]);
    let e = env(true, "claude", turns);
    files(&e);
    let s = format!("settle\n{OPEN}{SUBMIT}blur\n{}wait 300\nfocus\nwait 100\n{}", turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let c = &a["agent"]["catchup"];
    assert!(c["text"].as_str().unwrap_or("").starts_with("While you were away:"), "{}", a["agent"]);
    assert_eq!(c["filesEdited"], 1, "{c}");
    assert!(c["commandsRun"].as_u64().unwrap() >= 1, "{c}");
    let flags = a["agent"]["conns"][0]["turns"][0]["flags"].to_string();
    assert!(flags.contains("EditedWithoutRead"), "c.txt was written without a read: {flags}");
}
