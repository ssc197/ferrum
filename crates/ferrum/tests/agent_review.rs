//! The Review surface end to end: risk order, provable collapse, unread / reviewed state,
//! Keep, Revert This Turn (and its refusal), replay.

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"go\"}\n";
const LIB0: &str = "pub fn a() {}\n";
const LIB1: &str = "pub fn a() {\n    let _ = std::net::TcpStream::connect(\"x:1\");\n}\n";

fn turn() -> Value {
    json!([[
        {"write_disk": {"path": "$ROOT/src/fmt.rs", "content": "fn b() {\n    1\n}\n"}},
        {"write_disk": {"path": "$ROOT/src/lib.rs", "content": LIB1}},
        {"sleep_ms": 900},
        {"text": "I added a connection and reformatted fmt.rs."}
    ]])
}

fn setup() -> Env {
    let e = env(true, "claude", turn());
    std::fs::create_dir_all(e.ws.join("src")).unwrap();
    std::fs::write(e.ws.join("src/fmt.rs"), "fn b() {\n  1\n}\n").unwrap();
    std::fs::write(e.ws.join("src/lib.rs"), LIB0).unwrap();
    e
}

fn doc<'a>(st: &'a Value, name: &str) -> &'a Value {
    st["docs"].as_array().and_then(|d| d.iter().find(|d| d["path"].as_str().is_some_and(|x| x.ends_with(name)))).unwrap_or(&Value::Null)
}

#[test]
fn review_orders_by_risk_collapses_provable_changes_and_tracks_unread() {
    let e = setup();
    let s = format!(
        "settle\n{OPEN}{SUBMIT}{}cmd agent.reviewLastTurn\nwait 100\n{}cmd agent.keepTurn\nwait 100\n{}\
         cmd workbench.action.focusActiveEditorGroup\nkey ctrl+home\nkey end\ntype //\ncmd agent.reviewLastTurn\nwait 100\n{}\
         cmd agent.replayTurn {{\"step\": 0}}\ncmd agent.replayTurn {{\"delta\": 1}}\nwait 100\n{}",
        turn_done(0),
        dump(&e, "review.json"),
        dump(&e, "kept.json"),
        dump(&e, "edited.json"),
        dump(&e, "replay.json")
    );
    let (code, out) = run(&e, &s, &[&p(&e.ws), &p(&e.ws.join("src/fmt.rs")), &p(&e.ws.join("src/lib.rs"))]);
    assert_eq!(code, 0, "{out}");
    let r = state(&e, "review.json");
    let rv = &r["agent"]["review"];
    let files = rv["files"].as_array().unwrap();
    assert_eq!(files.len(), 2, "{rv}");
    assert_eq!(files[0]["rel"], "src/lib.rs", "riskiest first: {rv}");
    assert!(files[0]["reasons"].to_string().contains("etwork"), "{}", files[0]["reasons"]);
    if cfg!(feature = "bundled-grammars") {
        assert_eq!(files[1]["class"], "FormattingOnly", "{}", files[1]);
        assert_eq!(files[1]["unread"], 0, "provably formatting-only hunks are collapsed, not unread");
    } else {
        // The proof parses the file: with no Rust grammar loaded (none is installed as a component
        // here) nothing is proved and the hunk stays to be read.
        assert_eq!(files[1]["class"], "Unclassified", "{}", files[1]);
        assert_eq!(files[1]["unread"], 1, "{}", files[1]);
    }
    assert!(rv["unread"].as_u64().unwrap() >= 1);
    assert!(rv["claim"].as_str().unwrap().contains("added a connection"), "the agent's summary is shown (as a claim)");
    assert_eq!(rv["revertable"][0][1], "Yes", "{}", rv["revertable"]);
    let k = state(&e, "kept.json");
    assert_eq!(k["agent"]["review"]["unread"], 0, "Keep marks everything reviewed");
    let ed = state(&e, "edited.json");
    assert_eq!(ed["agent"]["review"]["unread"], 1, "a later edit of a hunk makes it unread again: {}", ed["agent"]["review"]);
    let rp = state(&e, "replay.json");
    assert!(rp["agent"]["review"]["lastAction"].as_str().unwrap().starts_with("Step 2/"), "{}", rp["agent"]["review"]);
    assert!(rp["tabs"].to_string().contains("step 2/"), "the state at the step opens read-only: {}", rp["tabs"]);
}

#[test]
fn revert_this_turn_restores_both_files_and_keeps_the_users_later_edit() {
    let e = setup();
    let s = format!(
        "settle\n{OPEN}{SUBMIT}{}{}cmd workbench.action.focusActiveEditorGroup\nkey ctrl+end\ntype // mine\ncmd agent.revertTurn\nwait 100\n{}",
        turn_done(0),
        // the revert covers the files attributed to the turn: wait until both writes were
        // seen and the turn's folder comparison ran (a remote host reports them later)
        "wait-for 120000 /agent/conns/0/turns/0/scanned == true\nwait-for 120000 /agent/attribution/records >= 2\n",
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s, &[&p(&e.ws), &p(&e.ws.join("src/fmt.rs")), &p(&e.ws.join("src/lib.rs"))]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(doc(&a, "lib.rs")["text"], format!("{LIB0}// mine"), "{}", a["agent"]["review"]);
    assert_eq!(doc(&a, "fmt.rs")["text"], "fn b() {\n  1\n}\n");
    assert!(a["agent"]["review"]["lastAction"].as_str().unwrap().contains("Reverted turn 1 in 2 files"), "{}", a["agent"]["review"]);
    assert!(a["toasts"].to_string().contains("Save All"));
    // the disk keeps the agent's version until the user saves
    assert_eq!(std::fs::read_to_string(e.ws.join("src/lib.rs")).unwrap(), LIB1);
}

#[test]
fn revert_is_refused_when_a_later_edit_depends_on_the_turn() {
    let e = setup();
    let s = format!(
        "settle\n{OPEN}{SUBMIT}{}cmd workbench.action.focusActiveEditorGroup\nkey ctrl+home\nkey down\nkey end\nkey left\nkey left\ntype XX\ncmd agent.revertTurn\nwait 100\n{}",
        turn_done(0),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s, &[&p(&e.ws), &p(&e.ws.join("src/fmt.rs")), &p(&e.ws.join("src/lib.rs"))]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let last = a["agent"]["review"]["lastAction"].as_str().unwrap();
    assert!(last.contains("cannot be reverted alone") && last.contains("Nothing was changed"), "{last}");
    assert!(doc(&a, "lib.rs")["text"].as_str().unwrap().contains("XX"), "nothing changed");
}
