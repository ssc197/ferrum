//! What the chat shows once something was decided: the one line of an answered permission
//! request, the card of a finished turn (the files, "Not tested", what Undo cannot undo,
//! Review / Keep / Undo) and the Activity section, closed until asked for.
#![cfg(unix)]

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"go\"}\n";
const SCANNED: &str = "wait-for 30000 /agent/conns/0/turns/0/scanned == true\nwait-for 30000 /agent/attribution/records >= 1\nsettle\n";

/// A permission request, then the write it asked about.
fn asking() -> Value {
    json!({"permission": {"tool_id": "t1", "tool_call": {"kind": "edit", "title": "Edit a.txt"}, "then_write_disk": {"path": "$ROOT/a.txt", "content": "changed\n"}}})
}

/// The agent reads the file first (so the card's only warning is about checks).
fn read() -> Value {
    json!({"tool": {"id": "r1", "kind": "read", "title": "Read a.txt", "status": "completed", "locations": [{"path": "$ROOT/a.txt"}]}})
}

/// An edit the agent announces first (Ferrum then holds the text before it), then makes.
fn announce() -> Value {
    json!({"tool": {"id": "w1", "kind": "edit", "title": "Edit a.txt", "status": "pending", "locations": [{"path": "$ROOT/a.txt"}]}})
}

fn write() -> Value {
    json!({"write_disk": {"path": "$ROOT/a.txt", "content": "changed\n", "delay_ms": 300}})
}

fn command(id: &str, cmd: &str) -> Value {
    json!({"tool": {"id": id, "kind": "execute", "title": cmd, "status": "completed", "rawInput": {"command": cmd}}})
}

fn setup(steps: Value) -> Env {
    let e = env(true, "claude", json!([steps]));
    std::fs::write(e.ws.join("a.txt"), "hello\n").unwrap();
    e
}

fn go(e: &Env, script: &str) {
    let (code, out) = run(e, script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
}

fn answered(option: u64) -> Value {
    let e = setup(json!([asking(), {"text": "ok"}]));
    go(&e, &format!("{OPEN}{SUBMIT}wait-for 30000 /agent/cards >= 1\nsettle\ncmd agent.test.answer {{\"id\": 1, \"option\": {option}}}\n{}settle\n{}", turn_done(0), dump(&e, "a.json")));
    state(&e, "a.json")["agent"]["view"]["cards"][0].clone()
}

#[test]
fn an_answered_request_is_one_line_that_says_how_far_the_answer_reaches() {
    for (option, line) in [(0, "You denied it"), (1, "You allowed it")] {
        let c = answered(option);
        assert_eq!(c["line"], line, "{c}");
        assert!(c["rect"][3].as_f64().unwrap() < 40.0, "one line, not a box: {c}");
        assert!(c["options"].is_null(), "{c}");
    }
    let c = answered(2);
    let line = c["line"].as_str().unwrap();
    assert!(line.starts_with("You allowed it always (kept by "), "never as if once: {c}");
}

#[test]
fn an_ending_nobody_chose_never_says_you() {
    let e = setup(json!([asking()]));
    go(&e, &format!("{OPEN}{SUBMIT}wait-for 30000 /agent/cards >= 1\nsettle\nkey escape\n{}settle\n{}", turn_done(0), dump(&e, "a.json")));
    let c = state(&e, "a.json")["agent"]["view"]["cards"][0].clone();
    let line = c["line"].as_str().unwrap();
    assert!(!line.contains("You") && (line.starts_with("Cancelled") || line.starts_with("Withdrawn")), "{c}");
}

#[test]
fn a_turn_with_changes_ends_in_one_card_that_says_not_tested_and_what_undo_leaves() {
    let e = setup(json!([read(), announce(), write(), command("x1", "touch elsewhere"), {"sleep_ms": 600}, {"text": "done"}]));
    go(
        &e,
        &format!(
            "{OPEN}{SUBMIT}{}{SCANNED}{}move-to /chat/changes/0/warnings/0/rect\nwait 700\n{}click-at /chat/changes/0/buttons/keep\nsettle\n{}click-at /chat/changes/0/buttons/undo\nwait-for 10000 /agent/review/lastAction contains \"Reverted\"\nsettle\n{}click-at /chat/changes/0/buttons/review\nsettle\n{}",
            turn_done(0),
            dump(&e, "card.json"),
            dump(&e, "tip.json"),
            dump(&e, "kept.json"),
            dump(&e, "undone.json"),
            dump(&e, "review.json")
        ),
    );
    let a = state(&e, "card.json");
    let card = &a["chat"]["changes"][0];
    assert_eq!(card["title"], "1 file changed", "{}", a["chat"]);
    assert_eq!((&card["rows"][0]["rel"], &card["rows"][0]["added"], &card["rows"][0]["removed"]), (&json!("a.txt"), &json!(1), &json!(1)), "{card}");
    assert_eq!(card["warnings"][0]["text"], "\u{2691} Not tested", "{card}");
    let full = card["warnings"][0]["tip"].as_str().unwrap();
    assert!(full.starts_with("This turn changed 1 file(s) and ran no test, build or check afterwards"), "{card}");
    assert_eq!(card["notUndone"][0], "Undo will not undo:", "{card}");
    assert!(card["notUndone"].to_string().contains("touch elsewhere"), "{card}");
    assert!(card["undoTooltip"].as_str().unwrap().contains("until you save"), "{card}");
    assert!(state(&e, "tip.json")["tooltip"].to_string().contains("ran no test, build or check afterwards"), "{}", state(&e, "tip.json")["tooltip"]);
    let k = state(&e, "kept.json")["chat"]["changes"][0].clone();
    assert_eq!((&k["rows"][0]["status"], &k["decided"]), (&json!("kept"), &json!("Kept")));
    assert!(k["buttons"]["keep"].is_null() && k["buttons"]["undo"].is_array(), "{k}");
    let u = state(&e, "undone.json");
    assert_eq!(u["chat"]["changes"][0]["rows"][0]["status"], "reverted", "{}", u["chat"]["changes"]);
    let c = &u["chat"]["changes"][0];
    assert_eq!(c["decided"], "Undone");
    assert!(c["buttons"]["keep"].is_null() && c["buttons"]["undo"].is_null() && c["buttons"]["review"].is_array(), "{c}");
    let doc = u["docs"].as_array().unwrap().iter().find(|d| d["path"].as_str().is_some_and(|x| x.ends_with("a.txt"))).unwrap();
    assert_eq!(doc["text"], "hello\n", "{doc}");
    assert_eq!(std::fs::read_to_string(e.ws.join("a.txt")).unwrap(), "changed\n", "the disk keeps it until a save, as from the Review tab");
    assert_eq!(state(&e, "review.json")["agent"]["review"]["turn"], a["chat"]["changes"][0]["turn"]);
}

/// Keep answers also for a file whose document was closed since (its earlier text is gone).
#[test]
fn keep_covers_a_file_that_was_closed() {
    let e = setup(json!([read(), announce(), write(), {"sleep_ms": 600}, {"text": "done"}]));
    let (code, out) = run(
        &e,
        &format!(
            "{OPEN}{SUBMIT}{}{SCANNED}cmd workbench.action.focusActiveEditorGroup\ncmd workbench.action.closeActiveEditor\nsettle\nwait 1000\nsettle\n{}click-at /chat/changes/0/buttons/keep\nsettle\n{}",
            turn_done(0),
            dump(&e, "closed.json"),
            dump(&e, "kept.json")
        ),
        &[&p(&e.ws), &p(&e.ws.join("a.txt"))],
    );
    assert_eq!(code, 0, "{out}");
    let c = state(&e, "closed.json")["chat"]["changes"][0].clone();
    assert!(c["notUndone"].to_string().contains("the document was closed"), "{c}");
    let k = state(&e, "kept.json")["chat"]["changes"][0].clone();
    assert_eq!((&k["rows"][0]["status"], &k["decided"]), (&json!("kept"), &json!("Kept")), "{k}");
}

#[test]
fn a_check_that_ran_before_the_last_change_reads_not_tested_since() {
    let e = setup(json!([command("x1", "cargo test"), {"sleep_ms": 300}, read(), announce(), write(), {"sleep_ms": 600}, {"text": "done"}]));
    go(&e, &format!("{OPEN}{SUBMIT}{}{SCANNED}{}", turn_done(0), dump(&e, "a.json")));
    let a = state(&e, "a.json");
    assert_eq!(a["chat"]["changes"][0]["warnings"][0]["text"], "\u{2691} Not tested since the last change", "{}", a["chat"]);
}

#[test]
fn the_cards_undo_refuses_after_a_later_edit_of_the_same_line() {
    let e = setup(json!([read(), announce(), write(), {"sleep_ms": 600}, {"text": "done"}]));
    // (the file open in a tab: the user edits it there)
    let (code, out) = run(
        &e,
        &format!(
            "{OPEN}{SUBMIT}{}{SCANNED}cmd workbench.action.focusActiveEditorGroup\nkey ctrl+home\nkey right\nkey right\nkey right\nkey right\ntype x\nsettle\nclick-at /chat/changes/0/buttons/undo\nsettle\n{}",
            turn_done(0),
            dump(&e, "a.json")
        ),
        &[&p(&e.ws), &p(&e.ws.join("a.txt"))],
    );
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let last = a["agent"]["review"]["lastAction"].as_str().unwrap_or("");
    assert!(last.contains("cannot be reverted alone") && last.contains("Nothing was changed"), "{a:#}");
}

#[test]
fn activity_is_closed_until_opened_and_its_header_still_counts_the_flags() {
    let e = setup(json!([read(), announce(), write(), {"sleep_ms": 600}, {"text": "done"}]));
    go(&e, &format!("{OPEN}{SUBMIT}{}{SCANNED}{}click-at /chat/activityHeader/rect\nsettle\n{}", turn_done(0), dump(&e, "closed.json"), dump(&e, "open.json")));
    let c = state(&e, "closed.json");
    assert_eq!(c["agent"]["view"]["activityOpen"], false);
    assert!(c["agent"]["view"]["forge"]["activity"].as_array().is_none_or(|a| a.is_empty()), "{}", c["agent"]["view"]["forge"]);
    assert!(c["chat"]["activityHeader"]["text"].as_str().unwrap().contains("flag"), "{}", c["chat"]);
    let o = state(&e, "open.json");
    assert_eq!(o["agent"]["view"]["activityOpen"], true);
    assert!(!o["agent"]["view"]["forge"]["activity"].as_array().unwrap().is_empty(), "{}", o["agent"]["view"]["forge"]);
}

/// With `FERRUM_SHOTS=dir` set: pictures of the request's card and of the finished turn's card
/// before and after Keep and Undo, in each theme. Without it: nothing.
#[test]
fn screenshots_when_asked_for() {
    let Some(dir) = std::env::var_os("FERRUM_SHOTS").map(std::path::PathBuf::from) else { return };
    std::fs::create_dir_all(&dir).unwrap();
    for theme in ["Ferrum Dark", "Ferrum Light", "Ferrum Forge", "Ferrum Oxide"] {
        let shot = |n: &str| format!("shot {}\n", dir.join(format!("card-{}-{n}.png", theme.replace(' ', "-"))).display());
        let ask = format!("{OPEN}{SUBMIT}wait-for 30000 /agent/cards >= 1\nsettle\n{}", shot("ask"));
        let done = format!(
            "{OPEN}{SUBMIT}{}{SCANNED}{}click-at /chat/changes/0/buttons/keep\nsettle\n{}click-at /chat/changes/0/buttons/undo\nwait-for 10000 /agent/review/lastAction contains \"Reverted\"\nsettle\n{}",
            turn_done(0),
            shot("done"),
            shot("kept"),
            shot("undone")
        );
        for (steps, script) in [
            (json!([announce(), {"permission": {"tool_id": "w1", "tool_call": {"kind": "edit", "title": "Edit a.txt"}}}]), ask),
            (json!([read(), announce(), write(), command("x1", "python3 - <<'PY'\nprint(1)\nPY"), {"sleep_ms": 600}, {"text": "done"}]), done),
        ] {
            let e = setup(steps);
            let f = e.cfg.join("settings.json");
            let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
            v["workbench.colorTheme"] = json!(theme);
            std::fs::write(&f, v.to_string()).unwrap();
            let path = e.root.join("shots.txt");
            std::fs::write(&path, script).unwrap();
            let o = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"))
                .args(["--size", "1200x760", "--script"])
                .arg(&path)
                .arg(&e.ws)
                .env("FERRUM_CONFIG_DIR", &e.cfg)
                .env("FERRUM_STATE_DIR", e.root.join("state"))
                .env("HOME", &e.root)
                .env("PATH", "/usr/bin:/bin")
                .output()
                .unwrap();
            assert!(o.status.success(), "{theme}: {}", String::from_utf8_lossy(&o.stderr));
        }
    }
}
