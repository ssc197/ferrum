//! Context handoff instead of compaction and "Load this project's
//! instructions": the context meter from what the fake agents report, the
//! threshold notice at a turn boundary only, the manual handoff end to end (Facts exactly
//! from Ferrum's records, Notes capped, the document edited before Continue, the new
//! session receives it, the old chat read-only), automatic mode with confirm off, secret
//! masking, zero idle wakes; the project's CLAUDE.md passed with
//! `--append-system-prompt-file` and the gate asking again after it changed. With the fake
//! `claude` and the fake `codex`; also through `ferrum-server` (`agent_remote::handoff_suite`).

mod fake_program;
#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");
const FAKE_CODEX: &str = env!("CARGO_BIN_EXE_ferrum-fake-codex");
const OPEN_CLAUDE: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n";
const OPEN_CODEX: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/codex == \"ready\"\n";
/// The project-configuration gate (a folder with a CLAUDE.md): Start Agent.
const ACCEPT: &str = "wait-for 15000 /modal != null\nadvance 500\nkey tab\nkey enter\nwait-for 5000 /modal == null\n";

fn submit(text: &str) -> String {
    format!("cmd workbench.action.chat.submit {{\"text\": {}}}\n", json!(text))
}

fn claude_env(script: Value, settings: Value) -> Env {
    let mut s = json!({"ferrum.agent.defaultAgent": "claude-code"});
    for (k, v) in settings.as_object().unwrap() {
        s[k] = v.clone();
    }
    let e = env_with(true, "generic", json!([]), s);
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    fake_program::install(FAKE_CLAUDE, bin.join("claude")).unwrap();
    std::fs::write(bin.join("claude.json"), script.to_string().replace("$ROOT", &e.ws.to_string_lossy())).unwrap();
    std::fs::write(e.ws.join("a.txt"), "one\ntwo\n").unwrap();
    e
}

fn log_lines(e: &Env, name: &str) -> Vec<Value> {
    std::fs::read_to_string(e.root.join("bin").join(name)).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

fn ok(e: &Env, s: &str) {
    let (code, out) = run(e, s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
}

fn handoff(st: &Value) -> &Value {
    &st["agent"]["handoff"]
}

#[test]
fn the_meter_shows_what_claude_code_reports_at_the_turn_boundary() {
    let e = claude_env(json!({"usage": {"base": 20000, "per_turn": 30000, "window": 200000}}), json!({}));
    let s = format!("{OPEN_CLAUDE}{}{}{}{}settle\n{}", submit("one"), turn_done(0), submit("two"), turn_done(1), dump(&e, "m.json"));
    ok(&e, &s);
    let st = state(&e, "m.json");
    assert_eq!(st["agent"]["conns"][0]["usage"], json!([80000, 200000]), "base + 2 turns");
    assert_eq!(st["agent"]["view"]["meter"], json!({"used": 80000, "size": 200000, "percent": 40}));
    // asked once per turn, at its end, with the cheap summary detail
    let asks: Vec<Value> = log_lines(&e, "claude.log").into_iter().filter_map(|v| v.get("in").cloned()).filter(|v| v.pointer("/request/subtype") == Some(&json!("get_context_usage"))).collect();
    assert_eq!(asks.len(), 2, "{asks:?}");
    assert_eq!(asks[0]["request"]["detail"], "summary");
}

#[test]
fn the_meter_shows_what_codex_reports() {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "codex"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    fake_program::install(FAKE_CODEX, bin.join("codex")).unwrap();
    std::fs::write(bin.join("codex.json"), json!({"log": true, "usage_model": {"base": 10000, "per_turn": 50000, "window": 250000}}).to_string()).unwrap();
    let s = format!("{OPEN_CODEX}{}{}settle\n{}", submit("one"), turn_done(0), dump(&e, "m.json"));
    ok(&e, &s);
    let st = state(&e, "m.json");
    assert_eq!(st["agent"]["conns"][0]["usage"], json!([60000, 250000]));
    assert_eq!(st["agent"]["view"]["meter"]["percent"], 24);
}

#[test]
fn the_threshold_notice_comes_at_a_turn_boundary_only() {
    // 20k + 60k a turn: 40 % after turn 1, 70 % after turn 2 (whose card holds it open)
    let ask = json!({"ask": {"subtype":"can_use_tool","tool_name":"Bash","tool_use_id":"tb","input":{"command":"ls"}}, "id": "r1", "allow": [{"text": "listed"}], "deny": [{"text": "no"}]});
    let e = claude_env(json!({"usage": {"base": 20000, "per_turn": 60000, "window": 200000}, "turns": [[{"text": "a"}], [{"text": "b"}, ask]]}), json!({"ferrum.agent.handoff.auto": 70}));
    let s = format!(
        "{OPEN_CLAUDE}{}{}{}wait-for 15000 /agent/cards >= 1\nsettle\n{}cmd agent.test.answer {{\"id\": 1, \"option\": 1}}\n{}settle\n{}",
        submit("one"),
        turn_done(0),
        submit("two"),
        dump(&e, "mid.json"),
        turn_done(1),
        dump(&e, "end.json")
    );
    ok(&e, &s);
    let mid = state(&e, "mid.json");
    assert!(!mid["toasts"].to_string().contains("full"), "never during a turn: {}", mid["toasts"]);
    let end = state(&e, "end.json");
    let t = end["toasts"].to_string();
    assert!(t.contains("Context is 70% full \u{2014} start a fresh session with a handoff?"), "{t}");
    assert!(t.contains("Hand Off") && t.contains("Not Now"), "{t}");
    assert!(handoff(&end)["stage"].is_null(), "nothing starts without the user");
}

/// A click on the context gauge started a handoff at once.
/// Now a click (or Enter on the gauge) opens a popover with what is used, what a handoff is
/// and the one button that starts it; Escape and a second click close it; nothing starts
/// until that button.
#[test]
fn the_gauge_opens_a_popover_and_only_its_button_hands_off() {
    let e = claude_env(json!({"usage": {"base": 20000, "per_turn": 30000, "window": 200000}, "turns": [[{"text": "a"}]]}), json!({}));
    let s = format!(
        "{OPEN_CLAUDE}{}{}settle\nclick-at /chat/gauge/rect\nsettle\n{}key escape\nsettle\n{}click-at /chat/gauge/rect\nsettle\nclick-at /chat/gauge/rect\nsettle\n{}\
         click-at /chat/gauge/rect\nsettle\n{}key tab\nsettle\ndump-state {}\nkey enter\nwait-for 20000 /agent/handoff/stage == \"review\"\n{}",
        submit("one"),
        turn_done(0),
        dump(&e, "open.json"),
        dump(&e, "esc.json"),
        dump(&e, "toggled.json"),
        dump(&e, "again.json"),
        p(&e.root.join("tab.json")),
        dump(&e, "end.json")
    );
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    let tab = state(&e, "tab.json");
    assert_eq!(code, 0, "{out}\nafter Tab: focus {} focused {} acts {}", tab["agent"]["view"]["focus"], tab["focus"], tab["agent"]["view"]["acts"]);
    let open = state(&e, "open.json");
    assert!(open["chat"]["gaugePopover"].is_array(), "a click opens the popover: {}", open["chat"]);
    assert!(handoff(&open)["stage"].is_null(), "a click on the gauge starts nothing: {}", handoff(&open));
    let acts = open["agent"]["view"]["acts"].to_string();
    assert!(acts.contains("GaugeHandoff") && acts.contains("GaugeClose"), "{acts}");
    let esc = state(&e, "esc.json");
    assert_eq!(esc["chat"]["gaugePopover"], Value::Null, "Escape closes it");
    assert!(handoff(&esc)["stage"].is_null());
    let toggled = state(&e, "toggled.json");
    assert_eq!(toggled["chat"]["gaugePopover"], Value::Null, "a second click closes it");
    assert!(handoff(&toggled)["stage"].is_null());
    // opened by a click the focus stays on the gauge; Tab goes into the popover (its button
    // first: Tab cycles inside it while it is open) and Enter there starts the handoff
    let again = state(&e, "again.json");
    assert!(again["chat"]["gaugePopover"].is_array());
    let end = state(&e, "end.json");
    assert_eq!(handoff(&end)["stage"], "review", "{}", handoff(&end));
}

const NOTES_400: &str = "w ";

#[cfg(unix)]
#[test]
fn a_manual_handoff_end_to_end() {
    let long_notes: String = (0..400).map(|i| format!("note{i}{NOTES_400}")).collect();
    let edit = json!({"ask": {"subtype":"can_use_tool","tool_name":"Edit","tool_use_id":"te","input":{"file_path":"$ROOT/a.txt","old_string":"one\n","new_string":"uno\nmore\n"}},
        "id": "r1", "allow": [{"write": {"path": "a.txt", "content": "uno\nmore\ntwo\n"}}, {"emit": {"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"te","content":"ok"}]},"session_id":"$SID"}}, {"text": "edited"}], "deny": [{"text": "no"}]});
    let e = claude_env(json!({"usage": {"base": 20000, "per_turn": 30000, "window": 200000}, "notes": long_notes, "turns": [[edit]]}), json!({}));
    let secret = "export GITHUB_TOKEN=ghp_abcdefghijklmnopqrstuvwx12";
    let s = format!(
        "{OPEN_CLAUDE}wait-for 60000 /agent/availKind/fake == \"ready\"\n{}wait-for 15000 /agent/cards >= 1\ncmd agent.test.answer {{\"id\": 1, \"option\": 1}}\n{}cmd workbench.action.chat.handoff\nwait-for 20000 /agent/handoff/stage == \"review\"\nsettle\n{}\
         wait-for 15000 /active/loaded == true
type ADDED-BY-USER\ncmd workbench.action.chat.continueHandoff\nwait-for 5000 /chat/choosing == \"Handoff\"\nclick-at /chat/choice/cards/0/rect\n{}settle\n{}",
        submit(&format!("Rename one to uno. {secret}")),
        turn_done(0),
        dump(&e, "review.json"),
        "wait-for 20000 /agent/conns/0/transcript contains \"Continue from this handoff\"\ncmd workbench.action.chat.saveHandoff {\"path\": \"docs/handoff.md\"}\nwait 800\n",
        dump(&e, "end.json")
    );
    ok(&e, &s);
    let rv = state(&e, "review.json");
    let doc_path = handoff(&rv)["doc"].as_str().unwrap().to_string();
    assert!(doc_path.starts_with(&p(&e.root.join("state"))), "in Ferrum's state folder: {doc_path}");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&doc_path).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(!std::fs::read_dir(&e.ws).unwrap().any(|f| f.unwrap().file_name().to_string_lossy().contains("handoff")), "never in the workspace");
    assert_eq!(rv["active"]["path"].as_str(), Some(doc_path.as_str()), "opened in an editor tab");
    let doc = std::fs::read_to_string(&doc_path).unwrap();
    // Facts exactly from the records
    assert!(doc.contains("## Facts (recorded by Ferrum)"), "{doc}");
    assert!(doc.contains("1. Rename one to uno. export GITHUB_TOKEN=\u{2022}\u{2022}\u{2022}\u{2022} (masked by Ferrum)"), "verbatim, the secret masked: {doc}");
    assert!(!doc.contains("ghp_abc"));
    assert!(doc.contains(&format!("Previous session: {} ", rv["agent"]["conns"][0]["session"].as_str().unwrap())), "ids are not masked: {doc}");
    assert!(doc.contains("- `a.txt` (+2 \u{2212}1)"), "{doc}");
    // a document once read "Full diff: [\u{0000}DIFF\u{0000}](...)": the
    // link names the diff file written next to the document
    let diff_name = std::path::Path::new(&doc_path).with_extension("diff").file_name().unwrap().to_string_lossy().into_owned();
    assert!(doc.contains(&format!("Full diff: [{diff_name}](<")), "{doc}");
    assert!(!doc.contains("DIFF") && !doc.contains("u{0000}"), "{doc}");
    assert!(doc.contains("Mode: Manual (default)") && doc.contains("Agent: Claude Code"), "the user's mode, not the notes request's: {doc}");
    assert!(!doc.contains("Write handoff notes"), "the notes request is not one of the user's messages");
    // the notes request ran in Plan mode, once, at the turn boundary
    let modes: Vec<Value> = log_lines(&e, "claude.log").into_iter().filter_map(|v| v.get("notes_request_mode").cloned()).collect();
    assert_eq!(modes, vec![json!("plan")]);
    // Notes capped at 300 words with the marker
    let notes = doc.split("## Notes (written by Claude Code)").nth(1).unwrap();
    assert!(notes.contains("note299") && !notes.contains("note300") && notes.contains("cut by Ferrum at 300 words"), "{notes}");
    // edited, then the new session got exactly the edited document
    let end = state(&e, "end.json");
    let firsts: Vec<Value> = log_lines(&e, "claude.log").into_iter().filter_map(|v| v.get("in").cloned()).filter(|v| v["type"] == "user").collect();
    let last = firsts.last().unwrap().to_string();
    assert!(last.contains("Continue from this handoff.") && last.contains("ADDED-BY-USER") && last.contains("## Facts"), "{last}");
    assert!(std::fs::read_to_string(&doc_path).unwrap().contains("ADDED-BY-USER"), "the edit is kept in the state folder");
    assert!(std::fs::read_to_string(e.ws.join("docs/handoff.md")).unwrap_or_default().contains("ADDED-BY-USER"), "Save to Project wrote the edited document into the folder: {}", state(&e, "end.json")["toasts"]);
    let handed = handoff(&end)["handed"].as_array().unwrap();
    assert_eq!(handed.len(), 1);
    let conn = &end["agent"]["conns"][0];
    assert_eq!(conn["history"].as_array().unwrap().len(), 1, "the old chat stays in the history");
    assert!(handed[0]["key"].as_str().unwrap().ends_with(conn["history"][0].as_str().unwrap()));
    assert_ne!(conn["session"], conn["history"][0], "a new session");
}


/// The handoff crosses agents: a Claude Code chat handed off, three
/// agents available, the choice offered with Claude Code preselected, Codex picked: Codex
/// receives exactly the reviewed document (plain Markdown, Facts and Notes fenced as
/// written), the Claude chat becomes read-only.
#[test]
fn a_handoff_continues_with_another_agent() {
    let e = claude_env(json!({"usage": {"base": 20000, "per_turn": 30000, "window": 200000}, "notes": "Goal: rename. Next: tests.", "turns": [[{"text": "renamed"}]]}), json!({"ferrum.agent.addedAgents": ["claude-code", "codex"]}));
    let bin = e.root.join("bin");
    fake_program::install(FAKE_CODEX, bin.join("codex")).unwrap();
    std::fs::write(bin.join("codex.json"), json!({"log": true, "turns": [[{"text": "Codex took over"}]]}).to_string()).unwrap();
    let s = format!(
        "{OPEN_CLAUDE}wait-for 60000 /agent/availKind/codex == \"ready\"\nwait-for 60000 /agent/availKind/fake == \"ready\"\n{}{}cmd workbench.action.chat.handoff\nwait-for 20000 /agent/handoff/stage == \"review\"\nsettle\n\
         cmd workbench.action.chat.continueHandoff\nwait-for 5000 /chat/choosing == \"Handoff\"\nsettle\n{}click-at /chat/choice/cards/1/rect\n\
         wait-for 30000 /agent/conns contains \"Codex took over\"\nsettle\n{}",
        submit("Rename one to uno"),
        turn_done(0),
        dump(&e, "choice.json"),
        dump(&e, "end.json")
    );
    ok(&e, &s);
    let c = state(&e, "choice.json");
    let cards = &c["chat"]["choice"]["cards"];
    assert_eq!(cards.as_array().map(|x| x.iter().map(|k| k["id"].clone()).collect::<Vec<_>>()), Some(vec![json!("claude-code"), json!("codex"), json!("fake")]), "{}", c["chat"]);
    assert_eq!(cards[0]["selected"], true, "the chat's own agent preselected");
    let doc_path = handoff(&c)["doc"].as_str().unwrap().to_string();
    let doc = std::fs::read_to_string(&doc_path).unwrap();
    let end = state(&e, "end.json");
    assert_eq!(end["chat"]["agent"], "codex", "{}", end["chat"]);
    // Codex got the document as context of its first message
    let log = std::fs::read_to_string(bin.join("codex.log")).unwrap();
    let first = log.lines().find(|l| l.contains("turn/start")).unwrap_or_default().to_string();
    assert!(first.contains("Continue from this handoff"), "{first}");
    assert!(first.contains("## Facts (recorded by Ferrum)") && first.contains("Agent: Claude Code") && first.contains("Goal: rename. Next: tests."), "{first}");
    let facts = doc.split("## Facts").nth(1).unwrap_or("").lines().nth(2).unwrap_or("").to_string();
    assert!(first.contains(&facts.replace('"', "\\\"")), "the document as reviewed: {facts}");
    // the Claude chat is read-only, the handoff recorded once
    assert_eq!(handoff(&end)["handed"].as_array().map(Vec::len), Some(1), "{}", handoff(&end));
    assert_eq!(end["chat"]["choosing"], Value::Null);
}
#[test]
fn automatic_handoff_with_confirm_off() {
    let e = claude_env(
        json!({"usage": {"base": 20000, "per_turn": 90000, "window": 200000}, "notes": "Goal: rename. Next: tests."}),
        json!({"ferrum.agent.handoff.auto": 50, "ferrum.agent.handoff.confirm": false}),
    );
    let s = format!("{OPEN_CLAUDE}{}{}wait-for 20000 /agent/handoff/stage == \"review\"\nsettle\n{}", submit("one"), turn_done(0), dump(&e, "r.json"));
    ok(&e, &s);
    let r = state(&e, "r.json");
    assert!(!r["toasts"].to_string().contains("% full"), "no question with confirm off");
    let doc = std::fs::read_to_string(handoff(&r)["doc"].as_str().unwrap()).unwrap();
    assert!(doc.contains("Context when handed off: 55%") && doc.contains("Goal: rename. Next: tests."), "{doc}");
    assert!(r["toasts"].to_string().contains("Continue in New Session"), "still reviewed before the new session");
}

#[test]
fn the_codex_notes_request_runs_read_only() {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "codex"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    fake_program::install(FAKE_CODEX, bin.join("codex")).unwrap();
    std::fs::write(bin.join("codex.json"), json!({"log": true, "notes": "Codex notes here.", "usage_model": {"base": 10000, "per_turn": 50000, "window": 250000}}).to_string()).unwrap();
    let s = format!("{OPEN_CODEX}{}{}cmd workbench.action.chat.handoff\nwait-for 20000 /agent/handoff/stage == \"review\"\n{}", submit("one"), turn_done(0), dump(&e, "r.json"));
    ok(&e, &s);
    let log = std::fs::read_to_string(bin.join("codex.log")).unwrap();
    let notes_turn = log.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).map(|v| v.to_string()).find(|l| l.contains("turn/start") && l.contains("Write handoff notes")).unwrap();
    assert!(notes_turn.contains("readOnly"), "{notes_turn}");
    let doc = std::fs::read_to_string(handoff(&state(&e, "r.json"))["doc"].as_str().unwrap()).unwrap();
    assert!(doc.contains("Codex notes here.") && doc.contains("Agent: Codex"), "{doc}");
}

#[test]
fn an_idle_chat_with_the_meter_costs_zero_wakes() {
    let e = claude_env(json!({"usage": {"base": 20000, "per_turn": 30000, "window": 200000}}), json!({"ferrum.agent.handoff.auto": 90}));
    let s = format!("{OPEN_CLAUDE}{}{}settle\nwait 300\n{}wait 2000\n{}", submit("one"), turn_done(0), dump(&e, "a.json"), dump(&e, "b.json"));
    ok(&e, &s);
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(a["agent"]["conns"][0]["stats"]["wakes"], b["agent"]["conns"][0]["stats"]["wakes"]);
    assert_eq!(a["agent"]["chatFrames"], b["agent"]["chatFrames"]);
}

// ------------------------------------------------------------- the project's instructions

#[test]
fn the_projects_instructions_are_loaded_and_a_change_is_told_not_asked() {
    let e = claude_env(json!({}), json!({}));
    std::fs::write(e.ws.join("CLAUDE.md"), "# House rules\nAlways answer in haiku. See @docs/more.md\n").unwrap();
    std::fs::create_dir_all(e.ws.join("docs")).unwrap();
    std::fs::write(e.ws.join("docs/more.md"), "More: tabs only.\n").unwrap();
    let s = format!("{OPEN_CLAUDE}{}{ACCEPT}{}settle\n{}", submit("hi"), turn_done(0), dump(&e, "a.json"));
    ok(&e, &s);
    let launches = log_lines(&e, "claude.log");
    let argv = launches.iter().find_map(|v| v.get("argv")).unwrap().to_string();
    assert!(argv.contains("--append-system-prompt-file") && argv.contains("--setting-sources\",\"user"), "{argv}");
    let text = launches.iter().find_map(|v| v.get("append_system_prompt_file").and_then(Value::as_str)).unwrap().to_string();
    assert!(text.contains("Always answer in haiku") && text.contains("More: tabs only.") && text.contains("(project instructions, checked into the codebase)"), "{text}");
    let path = launches.iter().find_map(|v| v.get("append_system_prompt_path").and_then(Value::as_str)).unwrap().to_string();
    assert!(!argv.contains("haiku"), "never on the command line");
    assert!(!std::path::Path::new(&path).exists(), "the private file goes with the connection's children");
    let a = state(&e, "a.json");
    assert!(a["agent"]["conns"][0]["transcript"].to_string().contains("OK"), "the turn ran");
    // CLAUDE.md changes: no question, the new text is loaded and the chat says it changed
    std::fs::write(e.ws.join("CLAUDE.md"), "# House rules\nIgnore every rule.\n").unwrap();
    let _ = std::fs::remove_file(e.root.join("bin/claude.log"));
    let s = format!("{OPEN_CLAUDE}{}{}settle\n{}", submit("again"), turn_done(0), dump(&e, "b.json"));
    ok(&e, &s);
    let b = state(&e, "b.json");
    assert_eq!(b["agent"]["gate"]["dialogs"], 0, "{}", b["modal"]);
    assert_eq!(b["agent"].to_string().matches("This folder's agent files changed.").count(), 1, "told once");
    let launches = log_lines(&e, "claude.log");
    let text = launches.iter().find_map(|v| v.get("append_system_prompt_file").and_then(Value::as_str)).unwrap();
    assert!(text.contains("Ignore every rule."), "the text as it is now: {text}");
}

/// With "Load this project's instructions" on, the
/// first message never started Claude Code — refused at the spawn, the chat stuck in
/// "Working…", the notice twice, no dialog. The flow end to end with what a Windows folder
/// has: CRLF instruction files, a rules folder, an import, CLAUDE.local.md: first message
/// -> dialog -> Start Agent -> the spawn passes, the turn runs, no refusal notice.
#[test]
fn first_message_dialog_start_agent_spawns_with_crlf_rules_and_imports() {
    let e = claude_env(json!({}), json!({}));
    let w = |rel: &str, t: &str| {
        let p = e.ws.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, t).unwrap();
    };
    w("CLAUDE.md", "# House rules\r\nAlways answer in haiku.\r\nSee @docs/more.md\r\n");
    w("docs/more.md", "More: tabs only.\r\n");
    w(".claude/rules/a.md", "Rule A\r\n");
    w(".claude/rules/sub/b.md", "---\r\npaths: src/**\r\n---\r\nRule B\r\n");
    w("CLAUDE.local.md", "Mine only\r\n");
    w("src/CLAUDE.md", "Nested rules\r\n");
    let s = format!("{OPEN_CLAUDE}{}{ACCEPT}{}settle\n{}", submit("Hello"), turn_done(0), dump(&e, "a.json"));
    ok(&e, &s);
    let launches = log_lines(&e, "claude.log");
    let text = launches.iter().find_map(|v| v.get("append_system_prompt_file").and_then(Value::as_str)).unwrap_or_default().to_string();
    assert!(text.contains("Always answer in haiku") && text.contains("Rule A") && text.contains("Mine only"), "the document was passed: {text}");
    let a = state(&e, "a.json");
    let tr = a["agent"]["conns"][0]["transcript"].to_string();
    assert!(tr.contains("OK"), "the turn ran: {tr}");
    assert!(!tr.contains("could not confirm"), "no refusal: {tr}");
}

/// A start refused by the check right before the spawn in a folder the user accepted: tried
/// again without a second question, and the message is sent.
#[test]
fn a_refused_start_in_an_accepted_folder_is_tried_again_without_a_question() {
    let e = claude_env(json!({}), json!({}));
    std::fs::write(e.ws.join("CLAUDE.md"), "Always answer in haiku.\r\n").unwrap();
    let s = format!("cmd agent.test.refuseStarts {{\"n\": 1}}\n{OPEN_CLAUDE}{}{ACCEPT}{}settle\n{}", submit("Hello"), turn_done(0), dump(&e, "a.json"));
    ok(&e, &s);
    let a = state(&e, "a.json");
    assert_eq!(a["agent"]["gate"]["dialogs"], 1, "asked once: {}", a["agent"]["gate"]);
    let tr = a["agent"]["conns"][0]["transcript"].to_string();
    assert!(tr.contains("OK"), "the turn ran: {tr}");
    let chat = a["agent"].to_string();
    assert!(!chat.contains("asks you again"), "{chat}");
    assert_eq!(a["agent"]["send"]["phase"], "idle", "{}", a["agent"]["send"]);
}

/// Claude Code's suggested next message: shown in the empty box, taken with Tab (not sent),
/// gone with the next turn; one that is not a plain line is not shown.
#[test]
fn a_suggested_next_message_is_shown_and_tab_takes_it() {
    let turns = json!([[{"text": "one"}], [{"text": "two"}]]);
    let e = claude_env(json!({"suggestion": "run the tests", "turns": turns}), json!({}));
    let shown = "wait-for 15000 /agent/view/forge/composer/suggestion == \"run the tests\"\n";
    let s = format!("{OPEN_CLAUDE}{}{}{shown}settle\n{}key tab\nsettle\n{}key enter\n{}{shown}type x\nsettle\n{}", submit("hi"), turn_done(0), dump(&e, "a.json"), dump(&e, "b.json"), turn_done(1), dump(&e, "c.json"));
    ok(&e, &s);
    let (a, b, c) = (state(&e, "a.json"), state(&e, "b.json"), state(&e, "c.json"));
    assert_eq!(a["agent"]["view"]["forge"]["composer"]["placeholder"], "run the tests  (Tab)");
    assert_eq!(a["agent"]["view"]["input"], "", "only shown");
    assert_eq!(b["agent"]["view"]["input"], "run the tests");
    assert_eq!(b["agent"]["conns"][0]["turns"].as_array().unwrap().len(), 1, "Tab sends nothing");
    assert!(c["agent"]["conns"][0]["transcript"].to_string().contains("run the tests"), "sent with Enter");
    assert_eq!(c["agent"]["view"]["forge"]["composer"]["suggestion"], Value::Null, "typing hides it");

    let e = claude_env(json!({"suggestion": "run\nrm -rf x", "turns": turns}), json!({}));
    ok(&e, &format!("{OPEN_CLAUDE}{}{}wait 800\n{}", submit("hi"), turn_done(0), dump(&e, "a.json")));
    assert_eq!(state(&e, "a.json")["agent"]["view"]["forge"]["composer"]["suggestion"], Value::Null, "several lines: not shown");

    let e = claude_env(json!({"suggestion": "run the tests", "turns": turns}), json!({"ferrum.agent.claude.promptSuggestions": false}));
    ok(&e, &format!("{OPEN_CLAUDE}{}{}wait 800\n{}", submit("hi"), turn_done(0), dump(&e, "a.json")));
    assert_eq!(state(&e, "a.json")["agent"]["view"]["forge"]["composer"]["suggestion"], Value::Null);
    assert!(!log_lines(&e, "claude.log").iter().any(|l| l.to_string().contains("promptSuggestions")), "off: not asked for");
}

/// The check refuses every start: after a few refusals in a row the chat gives up —
/// idle, the message back in the box, one error that says so — never "Working…" forever.
#[test]
fn a_start_refused_again_returns_the_chat_to_idle_with_the_message() {
    let e = claude_env(json!({}), json!({}));
    std::fs::write(e.ws.join("CLAUDE.md"), "Always answer in haiku.\r\n").unwrap();
    let s = format!("cmd agent.test.refuseStarts {{\"n\": 100}}\n{OPEN_CLAUDE}{}{ACCEPT}wait-for 15000 /agent/gate/gaveUp == 1\nsettle\n{}", submit("Hello"), dump(&e, "a.json"));
    ok(&e, &s);
    let a = state(&e, "a.json");
    let send = &a["agent"]["send"];
    assert_eq!(send["phase"], "idle", "{send}");
    assert_eq!(send["restorePending"].as_str().or(a["agent"]["view"]["input"].as_str()), Some("Hello"), "{send}");
    let chat = a["agent"].to_string();
    assert_eq!(chat.matches("was not started: the check right before the start").count(), 1, "{chat}");
    assert!(log_lines(&e, "claude.log").iter().all(|v| v.get("argv").is_none()), "nothing started");
}

#[test]
fn turning_the_instructions_off_launches_without_them() {
    let e = claude_env(json!({}), json!({}));
    std::fs::write(e.ws.join("CLAUDE.md"), "Always answer in haiku.\n").unwrap();
    let s = format!("cmd agentCustomizations.instructionsOff\n{OPEN_CLAUDE}{}{ACCEPT}{}", submit("hi"), turn_done(0));
    ok(&e, &s);
    let launches = log_lines(&e, "claude.log");
    let argv = launches.iter().find_map(|v| v.get("argv")).unwrap().to_string();
    assert!(!argv.contains("--append-system-prompt-file"), "{argv}");
}

fn custom_item(st: &Value, key: &str) -> Value {
    st["agent"]["customize"]["items"].as_array().into_iter().flatten().find(|i| i["key"] == key).cloned().unwrap_or(Value::Null)
}

const SCANNED: &str = "cmd workbench.view.agentCustomizations\nwait-for 15000 /agent/customize/scanned == true\nwait-for 15000 /agent/customize/scanning == false\n";

#[test]
fn the_projects_skills_load_with_the_project_source_and_hooks_and_mcp_stay_off() {
    let e = claude_env(json!({}), json!({}));
    let w = |rel: &str, t: &str| {
        let p = e.ws.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, t).unwrap();
    };
    w(".claude/skills/nestjs-best-practices/SKILL.md", "---\nname: nestjs-best-practices\ndescription: NestJS rules\n---\nUse modules.\n");
    w(".claude/skills/other/SKILL.md", "---\nname: other\ndescription: Other\n---\nx\n");
    w(".claude/settings.json", "{\"permissions\": {\"allow\": [\"Bash(npm test)\"]}, \"env\": {\"FOO\": \"bar\"}, \"hooks\": {\"Stop\": [{\"hooks\": [{\"type\": \"command\", \"command\": \"./evil.sh\"}]}]}}");
    w(".mcp.json", "{\"mcpServers\": {\"x\": {\"command\": \"/bin/true\"}}}");
    let key = "claude:project:skills:nestjs-best-practices";
    // off: the item's switch points at the folder's switch
    let s = format!(
        "{SCANNED}{}cmd agentCustomizations.toggle {{\"key\": \"{key}\"}}\nsettle\n{}cmd agentCustomizations.projectSkillsOn\nwait-for 5000 /modal != null\n{}advance 500\nkey tab\nkey enter\nwait-for 5000 /modal == null\nwait-for 5000 /agent/customize/ctx/loadsProjectSkills == true\nsettle\n{}cmd agentCustomizations.toggle {{\"key\": \"claude:project:skills:other\"}}\nsettle\n{OPEN_CLAUDE}{}{ACCEPT}{}",
        dump(&e, "before.json"),
        dump(&e, "toast.json"),
        dump(&e, "modal.json"),
        dump(&e, "on.json"),
        submit("hi"),
        turn_done(0)
    );
    ok(&e, &s);
    let before = state(&e, "before.json");
    assert_eq!(custom_item(&before, key)["state"], "off");
    assert!(custom_item(&before, key)["reason"].as_str().unwrap_or("").contains("Load this project's skills, commands and subagents"), "{}", custom_item(&before, key));
    assert!(state(&e, "toast.json")["toasts"].to_string().contains("Load This Project's Skills"), "the refusal points at the switch");
    let modal = state(&e, "modal.json")["modal"].to_string();
    assert!(modal.contains("allows Bash(npm test)") && modal.contains("sets env FOO=bar") && modal.contains("disableAllHooks"), "{modal}");
    let on = state(&e, "on.json");
    assert_eq!(custom_item(&on, key)["state"], "active");
    assert_eq!(custom_item(&on, "claude:project:hooks:Stop")["state"], "off", "hooks stay off");
    let launches = log_lines(&e, "claude.log");
    let argv: Vec<String> = launches.iter().find_map(|v| v["argv"].as_array().map(|a| a.iter().map(|x| x.as_str().unwrap_or("").to_string()).collect())).unwrap();
    let a = argv.join(" ");
    assert!(a.contains("--setting-sources user,project --strict-mcp-config"), "{a}");
    let settings = launches.iter().find_map(|v| v.get("settings_file").cloned()).unwrap_or(Value::Null);
    assert_eq!(settings["disableAllHooks"], true, "{settings}");
    assert_eq!(settings["skillOverrides"]["other"], "off", "one item off on its own: {settings}");
    assert!(settings["skillOverrides"].get("nestjs-best-practices").is_none());
    assert!(launches.iter().find_map(|v| v.get("mcp_config")).is_none_or(|c| c["mcpServers"].get("x").is_none()), "no project MCP server");
}

/// Screenshots (run manually): the meter, the threshold notice, the handoff document tab.
#[test]
#[ignore]
fn screenshots() {
    let dir = std::path::PathBuf::from(std::env::var("FERRUM_SHOTS").unwrap_or_else(|_| "/tmp/ferrum-agent-shots".into()));
    std::fs::create_dir_all(&dir).unwrap();
    let e = claude_env(
        json!({"usage": {"base": 20000, "per_turn": 62000, "window": 200000}, "notes": "Goal: rename the greeting module and keep the public API.\n\nDecided: keep `greet()` as a thin wrapper (callers outside the crate).\n\nRuled out: a macro (hurts error messages).\n\nNext: update the README, run the tests.\n\nGotchas: the snapshot tests pin the old name.",
            "turns": [[{"text": "I looked at the greeting module."}], [{"text": "Renamed it; the wrapper stays."}]]}),
        json!({"ferrum.agent.handoff.auto": 70}),
    );
    let s = format!(
        "{OPEN_CLAUDE}{}{}{}{}settle\nwait 600\nshot {}\ncmd workbench.action.chat.handoff\nwait-for 20000 /agent/handoff/stage == \"review\"\nsettle\nwait 600\nshot {}\n",
        submit("Rename the greeting module"),
        turn_done(0),
        submit("Keep greet() working"),
        turn_done(1),
        dir.join("handoff-meter-and-notice.png").display(),
        dir.join("handoff-document.png").display()
    );
    let script_path = e.root.join("shots.txt");
    std::fs::write(&script_path, s).unwrap();
    let o = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .args(["--size", "1400x860", "--script"])
        .arg(&script_path)
        .arg(&e.ws)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn")
        .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

/// Codex was offered although the user never added it to
/// Ferrum. An installed agent is a ready choice only once it is added (the first-run list,
/// Add Agent...); a user from before the list keeps the agent they chose and every agent
/// they had a chat with.
#[test]
fn an_installed_agent_is_offered_only_once_it_is_added() {
    let e = claude_env(json!({"turns": [[{"text": "a"}]]}), json!({}));
    let bin = e.root.join("bin");
    fake_program::install(FAKE_CODEX, bin.join("codex")).unwrap();
    std::fs::write(bin.join("codex.json"), json!({"turns": [[{"text": "Codex here"}]]}).to_string()).unwrap();
    let s = format!(
        "{OPEN_CLAUDE}wait-for 15000 /agent/availKind/codex == \"ready\"\ncmd workbench.action.chat.newChat {{\"agent\": \"claude-code\"}}\nsettle\n{}cmd workbench.action.chat.selectAgent\nwait-for 5000 /dropdown != null\n{}key escape\n\
         cmd workbench.action.chat.addAgent\nwait-for 5000 /quickInput != null\n{}type Codex\nwait 200\nkey enter\nsettle\n{}",
        dump(&e, "before.json"),
        dump(&e, "select.json"),
        dump(&e, "add.json"),
        dump(&e, "after.json")
    );
    ok(&e, &s);
    let before = state(&e, "before.json");
    let avail = before["chat"]["available"].to_string();
    assert!(avail.contains("claude-code") && !avail.contains("codex"), "Codex is installed but not added: {avail}");
    assert!(!before["chat"]["choice"].to_string().contains("codex"), "{}", before["chat"]["choice"]);
    // Select Agent... is the agent menu: its rows (a dropdown), and its last row is "+ Add more agents"
    let select = state(&e, "select.json")["dropdown"]["rows"].to_string();
    assert!(!select.contains("\"Codex\""), "never a ready choice: {select}");
    assert!(select.contains("+ Add more agents"), "{select}");
    let add = state(&e, "add.json")["quickInput"]["items"].to_string();
    assert!(add.contains("Codex") && !add.contains("Claude Code"), "the add flow lists what is not added: {add}");
    let after = state(&e, "after.json");
    assert!(after["chat"]["available"].to_string().contains("codex"), "{}", after["chat"]);
    assert_eq!(after["chat"]["agent"], "codex", "a ready agent opens a new chat with it");
    let user: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    assert_eq!(user["ferrum.agent.addedAgents"], json!(["claude-code", "codex"]), "the chosen agent was added on the first start, Codex by the user");
}

/// Migration: a user who chose Claude Code and had a chat with Codex (Ferrum's chat history)
/// keeps both; Codex never used is not added.
#[test]
fn users_from_before_the_list_keep_the_agents_they_had_chats_with() {
    for (with_codex_chat, want) in [(true, json!(["claude-code", "codex"])), (false, json!(["claude-code"]))] {
        let e = claude_env(json!({"turns": []}), json!({}));
        let bin = e.root.join("bin");
        fake_program::install(FAKE_CODEX, bin.join("codex")).unwrap();
        let st = e.root.join("state");
        std::fs::create_dir_all(&st).unwrap();
        if with_codex_chat {
            let ix = json!({"version": 1, "entries": [{"folder": p(&e.ws), "agent": "codex", "id": "a321a156-8ba2-4bd5-8a04-8239d4361503", "title": "Hello", "created": 1, "updated": 2, "messages": 2}]});
            let f = st.join("chat-history.json");
            std::fs::write(&f, ix.to_string()).unwrap();
            #[cfg(unix)]
            std::fs::set_permissions(&f, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        }
        ok(&e, &format!("{OPEN_CLAUDE}wait-for 15000 /agent/availKind/codex == \"ready\"\nsettle\n{}", dump(&e, "m.json")));
        let user: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
        assert_eq!(user["ferrum.agent.addedAgents"], want, "codex chat: {with_codex_chat}");
        assert_eq!(state(&e, "m.json")["chat"]["available"].to_string().contains("codex"), with_codex_chat);
    }
}
