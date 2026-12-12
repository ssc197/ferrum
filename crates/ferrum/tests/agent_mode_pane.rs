//! Agent Mode: the centre (the Agent header, the
//! project chip, the empty state, the centred column, the file-change card) and the side
//! pane (a turn's review opened from the card's file rows, never an editor tab; the
//! handoff document; the sign-in task sheet), undo that saves to disk in Agent Mode, and
//! `@` served from the Review snapshot instead of the dormant finder.
#![cfg(target_os = "linux")]

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};
use std::path::Path;

const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"go\"}\n";
const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");

const A0: &str = "pub fn a() {\n    1\n}\n";
const B0: &str = "pub fn b() {\n    2\n}\n";
const C0: &str = "pub fn c() {\n    3\n}\n";

fn edit(path: &str, content: &str) -> Value {
    json!({"write_disk": {"path": format!("$ROOT/{path}"), "content": content, "delay_ms": 200}})
}

/// A folder with three Rust files and the fake agent playing `turns`.
fn setup(turns: Value) -> Env {
    let e = env(true, "claude", turns);
    std::fs::create_dir_all(e.ws.join("src")).unwrap();
    std::fs::write(e.ws.join("src/a.rs"), A0).unwrap();
    std::fs::write(e.ws.join("src/b.rs"), B0).unwrap();
    std::fs::write(e.ws.join("src/c.rs"), C0).unwrap();
    e
}

/// The turn that edits the three files (announced writes, as Claude Code makes them).
fn three_files() -> Value {
    json!([
        edit("src/a.rs", "pub fn a() {\n    let x = 1;\n    x\n}\n"),
        edit("src/b.rs", "pub fn b() {\n    let y = 2;\n    y\n}\n"),
        edit("src/c.rs", "pub fn c() {\n    let z = 3;\n    z\n}\n"),
        {"sleep_ms": 600},
        {"text": "I edited three files."}
    ])
}

/// Wait until turn `n` ended and its changes were attributed (`records` writes so far).
fn turn_reviewed(n: usize, records: usize) -> String {
    format!("{}wait-for 20000 /agent/conns/0/turns/{n}/scanned == true\nwait-for 20000 /agent/attribution/records >= {records}\nsettle\n", turn_done(n))
}

fn ok(e: &Env, s: &str, args: &[&str]) {
    let (code, out) = run_local(e, s, args);
    assert_eq!(code, 0, "{out}");
}

fn agent(e: &Env, s: &str) {
    ok(e, s, &["--agent", &p(&e.ws)]);
}

fn doc<'a>(st: &'a Value, name: &str) -> &'a Value {
    st["docs"].as_array().and_then(|d| d.iter().find(|d| d["path"].as_str().is_some_and(|x| x.ends_with(name)))).unwrap_or(&Value::Null)
}

fn disk(e: &Env, rel: &str) -> String {
    std::fs::read_to_string(e.ws.join(rel)).unwrap()
}

fn ends(v: &Value, suffix: &str) -> bool {
    v.as_str().is_some_and(|s| s.ends_with(suffix))
}

#[test]
fn the_agent_header_and_the_empty_state_replace_the_tabs_in_agent_mode() {
    let e = setup(json!([three_files()]));
    let s = format!("settle\n{OPEN}settle\n{}{SUBMIT}{}{}", dump(&e, "empty.json"), turn_reviewed(0, 3), dump(&e, "after.json"));
    agent(&e, &s);
    let a = state(&e, "empty.json");
    let chat = &a["chat"];
    assert_eq!(chat["placement"]["header"], "agent", "{}", chat["placement"]);
    let h = &chat["agentHeader"];
    assert_eq!(h["title"], "New chat", "{h}");
    assert_eq!(h["projectChip"]["text"], "ws", "{h}");
    assert_eq!(h["projectChip"]["fixed"], false, "{h}");
    assert_eq!(h["changes"], Value::Null, "no Changes button before a turn changed files: {h}");
    assert!(chat["header"]["tabs"].as_array().is_none_or(|t| t.is_empty()), "no Chat / Review / History tabs: {}", chat["header"]);
    // the empty state: the heading, the composer under it, the column centred
    let em = &chat["empty"];
    assert_eq!(em["heading"], "What are we working on?", "{em}");
    let col = chat["placement"]["column"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
    let composer = chat["composer"]["rect"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
    assert_eq!(composer[0], col[0], "the composer spans the column (padding 12 0 20): {composer:?} {col:?}");
    assert_eq!(composer[2], col[2]);
    let centre = a["layout"]["centre"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
    assert!(composer[1] < centre[1] + centre[3] * 0.6, "the composer sits under the heading, not at the bottom: {composer:?} {centre:?}");
    assert_eq!(chat["composer"]["placeholder"], "Ask anything \u{b7} @ files \u{b7} / commands \u{b7} paste images");
    assert!(chat["composer"]["chips"].to_string().contains("ProjectChip"), "the footer's first chip is the project chip while the chat is empty: {}", chat["composer"]["chips"]);
    assert_eq!(a["agentMode"]["chatFill"], "editor.background", "the centre is Hearth: {}", a["agentMode"]);
    // after a turn that changed files: the chip is fixed, Changes shows the count
    let b = state(&e, "after.json");
    let h = &b["chat"]["agentHeader"];
    assert_eq!(h["projectChip"]["fixed"], true, "{h}");
    assert_eq!(h["changes"]["count"], 3, "{h}");
    assert_eq!(b["chat"]["empty"], Value::Null);
    let composer = b["chat"]["composer"]["rect"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
    assert!(composer[1] + composer[3] > centre[1] + centre[3] - 40.0, "back at the bottom of the column: {composer:?}");
    assert!(!b["chat"]["composer"]["chips"].to_string().contains("ProjectChip"), "the chip is in the header only after the first message");
}

#[test]
fn the_card_lists_the_files_and_a_row_opens_the_pane_never_a_tab() {
    let e = setup(json!([three_files()]));
    let s = format!(
        "settle\n{OPEN}{SUBMIT}{}{}click-at /chat/changes/0/rows/1/rect\nsettle\n{}key down\nkey enter\nsettle\n{}settle\n{}key escape\nsettle\n{}",
        turn_reviewed(0, 3),
        dump(&e, "card.json"),
        dump(&e, "click.json"),
        dump(&e, "enter.json"),
        dump(&e, "repaint.json"),
        dump(&e, "closed.json")
    );
    agent(&e, &s);
    let c = state(&e, "card.json");
    let card = &c["chat"]["changes"][0];
    let rows = card["rows"].as_array().unwrap_or_else(|| panic!("no change card: {}", c["chat"]));
    assert_eq!(rows.len(), 3, "{card}");
    assert!(rows.iter().all(|r| r["added"].as_u64().unwrap() >= 1 && r["rect"].is_array()), "{card}");
    assert_eq!(card["title"], "3 files changed", "{card}");
    for b in ["keepAll", "review", "undo"] {
        assert!(card["buttons"][b].is_array(), "{b}: {card}");
    }
    assert_eq!(c["agentMode"]["pane"], Value::Null);
    // a click opens the pane on that file; the composer keeps the keyboard
    let k = state(&e, "click.json");
    let pane = &k["agentMode"]["pane"];
    assert_eq!(pane["kind"], "review", "{pane}");
    assert!(ends(&pane["file"], "src/b.rs"), "{pane}");
    assert_eq!(k["focus"], "aux", "a click does not move the focus into the pane");
    assert_eq!(k["tabs"], json!([]), "never an editor tab: {}", k["tabs"]);
    let lay = &k["layout"];
    assert!(lay["pane"][2].as_f64().unwrap() >= 420.0, "{lay}");
    assert!(lay["centre"][2].as_f64().unwrap() >= 480.0, "{lay}");
    assert_eq!(pane["replacesCentre"], false);
    // Down moves to the next row, Enter opens the pane on it and gives it the keyboard
    let en = state(&e, "enter.json");
    assert!(ends(&en["agentMode"]["pane"]["file"], "src/c.rs"), "{}", en["agentMode"]["pane"]);
    assert_eq!(en["focus"], "pane");
    assert!(en["agentMode"]["pane"]["hunks"].as_u64().unwrap() >= 1, "{}", en["agentMode"]["pane"]);
    // the hunks get their colours from the chat's highlighter (at most one repaint later)
    let rp = state(&e, "repaint.json");
    let pn = &rp["agentMode"]["pane"];
    assert!(pn["highlighted"].as_u64().unwrap() >= 1 && pn["pendingHighlight"] == 0, "{pn}");
    assert!(!rp["agent"]["review"]["files"].as_array().unwrap().is_empty());
    assert_eq!(rp["agentMode"]["pane"]["replay"], false, "no Replay controls in Agent Mode");
    // Escape closes the pane and returns to the composer
    let cl = state(&e, "closed.json");
    assert_eq!(cl["agentMode"]["pane"], Value::Null);
    assert_eq!(cl["focus"], "aux");
    assert_eq!(cl["tabs"], json!([]));
}

#[test]
fn changes_toggles_the_pane_and_a_narrow_window_lets_it_replace_the_centre() {
    let e = setup(json!([three_files()]));
    let s = format!(
        "settle\n{OPEN}{SUBMIT}{}key ctrl+shift+r\nsettle\n{}click-at /chat/agentHeader/changes/rect\nsettle\n{}\
         resize 800 700\nsettle\ncmd ferrum.agentMode.toggleChanges\nsettle\n{}click-at /agentMode/pane/back\nsettle\n{}",
        turn_reviewed(0, 3),
        dump(&e, "on.json"),
        dump(&e, "off.json"),
        dump(&e, "narrow.json"),
        dump(&e, "back.json")
    );
    agent(&e, &s);
    let on = state(&e, "on.json");
    assert_eq!(on["agentMode"]["pane"]["kind"], "review", "{}", on["agentMode"]);
    assert_eq!(on["agentMode"]["pane"]["file"], Value::Null);
    assert!(on["agentMode"]["pane"]["stats"].as_str().unwrap().starts_with("3 files"), "{}", on["agentMode"]["pane"]);
    assert_eq!(state(&e, "off.json")["agentMode"]["pane"], Value::Null, "the Changes button toggles");
    let n = state(&e, "narrow.json");
    let pane = &n["agentMode"]["pane"];
    assert_eq!(pane["replacesCentre"], true, "{pane}");
    assert!(pane["back"].is_array(), "the header gets a Back button: {pane}");
    assert_eq!(n["agent"]["chatVisible"], false, "the pane is on screen instead of the chat");
    let b = state(&e, "back.json");
    assert_eq!(b["agentMode"]["pane"], Value::Null);
    assert_eq!(b["agent"]["chatVisible"], true);
}

#[test]
fn undo_restores_the_files_on_disk_and_records_the_saves() {
    let second = json!([edit("src/d.rs", "pub fn d() {}\n"), {"sleep_ms": 600}, {"text": "added d"}]);
    let e = setup(json!([three_files(), second]));
    let s = format!(
        "settle\n{OPEN}{SUBMIT}{}{}click-at /chat/changes/0/buttons/undo\n\
         wait-for 10000 /agent/review/lastAction contains \"Restored\"\nwait-for 10000 /agent/savedCount >= 3\nsettle\n{}{SUBMIT}{}cmd agent.reviewLastTurn\nsettle\n{}",
        turn_reviewed(0, 3),
        dump(&e, "before.json"),
        dump(&e, "undone.json"),
        turn_reviewed(1, 4),
        dump(&e, "next.json")
    );
    agent(&e, &s);
    let b = state(&e, "before.json");
    assert_eq!(b["chat"]["changes"][0]["undoTooltip"], "Restores the files on disk to what they were before this turn. Commands that ran are not undone.", "{}", b["chat"]["changes"]);
    let u = state(&e, "undone.json");
    assert_eq!(disk(&e, "src/a.rs"), A0);
    assert_eq!(disk(&e, "src/b.rs"), B0);
    assert_eq!(disk(&e, "src/c.rs"), C0);
    for f in ["a.rs", "b.rs", "c.rs"] {
        assert_eq!(doc(&u, f)["dirty"], false, "{f}: {}", doc(&u, f));
    }
    assert!(!u["toasts"].to_string().contains("Save All"), "no Save All in Agent Mode: {}", u["toasts"]);
    let saves = u["agent"]["saves"].to_string();
    assert!(["a.rs", "b.rs", "c.rs"].iter().all(|f| saves.contains(f)) && saves.contains("saved by you"), "SavedByFerrum records the saves: {saves}");
    assert_eq!(u["tabs"], json!([]), "no tab was opened for the revert");
    assert_eq!(u["agentMode"]["titleBar"]["openInEditor"]["unsaved"], 0);
    // the next turn's Review: no unannounced change from the undo's saves
    let n = state(&e, "next.json");
    assert_eq!(n["agent"]["review"]["unannounced"], json!([]), "{}", n["agent"]["review"]);
}

#[test]
fn undo_is_refused_when_a_later_turn_depends_on_it_and_nothing_changes() {
    let second = json!([edit("src/a.rs", "pub fn a() {\n    let y = 2;\n    y\n}\n"), {"sleep_ms": 600}, {"text": "again"}]);
    let e = setup(json!([three_files(), second]));
    let s = format!(
        "settle\n{OPEN}{SUBMIT}{}{SUBMIT}{}cmd agent.revertTurn {{\"turn\": 1}}\nsettle\n{}",
        turn_reviewed(0, 3),
        turn_reviewed(1, 4),
        dump(&e, "a.json")
    );
    agent(&e, &s);
    let a = state(&e, "a.json");
    let last = a["agent"]["review"]["lastAction"].as_str().unwrap_or("");
    assert!(last.contains("cannot be reverted alone") && last.contains("Nothing was changed"), "{last}");
    assert_eq!(disk(&e, "src/a.rs"), "pub fn a() {\n    let y = 2;\n    y\n}\n");
    assert_eq!(disk(&e, "src/b.rs"), "pub fn b() {\n    let y = 2;\n    y\n}\n");
    assert_eq!(doc(&a, "a.rs")["dirty"], false);
}

#[test]
fn revert_hunk_and_revert_file_save_only_that_file() {
    let e = setup(json!([three_files()]));
    let s = format!(
        "settle\n{OPEN}{SUBMIT}{}cmd ferrum.agentMode.openChanges {{\"file\": \"{}\"}}\nsettle\ncmd agent.revertHunk {{\"path\": \"{}\", \"hunk\": 0}}\n\
         wait-for 10000 /agent/savedCount >= 1\nsettle\n{}cmd agent.revertFile {{\"path\": \"{}\"}}\nwait-for 10000 /agent/savedCount >= 2\nsettle\n{}",
        turn_reviewed(0, 3),
        p(&e.ws.join("src/a.rs")),
        p(&e.ws.join("src/a.rs")),
        dump(&e, "hunk.json"),
        p(&e.ws.join("src/b.rs")),
        dump(&e, "file.json")
    );
    agent(&e, &s);
    let h = state(&e, "hunk.json");
    assert_eq!(disk(&e, "src/a.rs"), A0);
    assert_eq!(disk(&e, "src/c.rs"), "pub fn c() {\n    let z = 3;\n    z\n}\n", "the other files keep the agent's version");
    assert_eq!(h["agent"]["savedCount"], 1, "{}", h["agent"]["saves"]);
    assert!(h["agent"]["review"]["lastAction"].as_str().unwrap().contains("on disk"), "{}", h["agent"]["review"]["lastAction"]);
    let f = state(&e, "file.json");
    assert_eq!(disk(&e, "src/b.rs"), B0);
    assert_eq!(f["agent"]["savedCount"], 2, "{}", f["agent"]["saves"]);
    assert_eq!(doc(&f, "b.rs")["dirty"], false);
}

/// The fake `claude` with handoff notes, a folder with a fixture `.git/HEAD` and a `git`
/// on the PATH that records every start.
fn claude_env() -> Env {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(FAKE_CLAUDE, bin.join("claude")).unwrap();
    let script = json!({"usage": {"base": 20000, "per_turn": 30000, "window": 200000}, "notes": "Goal: rename. Next: tests.", "turns": [[{"text": "renamed"}]]});
    std::fs::write(bin.join("claude.json"), script.to_string()).unwrap();
    std::fs::write(e.ws.join("a.txt"), "one\n").unwrap();
    std::fs::create_dir_all(e.ws.join(".git")).unwrap();
    std::fs::write(e.ws.join(".git/HEAD"), "ref: refs/heads/feature-pane\n").unwrap();
    let log = e.root.join("git.log");
    let git = bin.join("git");
    std::fs::write(&git, format!("#!/bin/sh\necho \"$@\" >> '{}'\nexit 1\n", log.display())).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
    e
}

#[test]
fn a_handoff_opens_in_the_pane_and_continue_starts_the_new_chat() {
    let e = claude_env();
    let s = format!(
        "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\ncmd workbench.action.chat.submit {{\"text\": \"rename it\"}}\n{}\
         cmd workbench.action.chat.handoff\nwait-for 20000 /agent/handoff/stage == \"review\"\nsettle\n{}\
         click-at /agentMode/pane/buttons/0/rect\nwait-for 5000 /chat/choosing == \"Handoff\"\nclick-at /chat/choice/cards/0/rect\nwait-for 20000 /agent/conns/0/transcript contains \"Continue from this handoff\"\nsettle\n{}",
        turn_done(0),
        dump(&e, "review.json"),
        dump(&e, "end.json")
    );
    agent(&e, &s);
    let r = state(&e, "review.json");
    let pane = &r["agentMode"]["pane"];
    assert_eq!(pane["kind"], "doc", "{pane}");
    assert_eq!(pane["title"], "Handoff", "{pane}");
    let labels: Vec<&str> = pane["buttons"].as_array().unwrap().iter().filter_map(|b| b["label"].as_str()).collect();
    assert_eq!(labels, ["Continue in new chat", "Edit in editor", "Save to project...", "Discard"]);
    assert_eq!(r["tabs"], json!([]), "the document is not in an editor tab");
    assert!(!r["toasts"].to_string().contains("Continue in New Session"), "no sticky notification: the pane is the prompt");
    let doc = std::fs::read_to_string(r["agent"]["handoff"]["doc"].as_str().unwrap()).unwrap();
    assert!(doc.contains("feature-pane"), "the Facts name the branch from .git/HEAD: {doc}");
    assert!(pane["text"].as_str().unwrap_or("").contains("feature-pane"));
    assert_eq!(std::fs::read_to_string(e.root.join("git.log")).unwrap_or_default(), "", "no git process ran");
    let end = state(&e, "end.json");
    assert_eq!(end["agentMode"]["pane"], Value::Null, "Continue closes the pane");
    assert_eq!(end["agent"]["handoff"]["handed"].as_array().unwrap().len(), 1);
}

#[test]
fn sign_in_runs_in_the_task_sheet_without_a_shell() {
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
         cmd agent.test.welcome {{\"do\": \"signIn\", \"agent\": \"claude-code\"}}\nwait-for 15000 /agentMode/sheet != null\nwait-for 15000 /panelViews contains \"agent.signin.claude-code\"\nsettle\n{}\
         click-at /agentMode/sheet/close\nwait-for 15000 /agentMode/sheet == null\nwait-for 15000 /agent/detectRuns >= 2\nsettle\n{}",
        dump(&e, "sheet.json"),
        dump(&e, "closed.json")
    );
    let script_path = e.root.join("script.txt");
    std::fs::write(&script_path, s).unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--script").arg(&script_path).arg("--agent").arg(&e.ws);
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn")
        .env("HOME", e.root.join("home"))
        .env("SHELL", "/bin/sh")
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()));
    let out = common::output(&mut cmd);
    assert_eq!(out.status.code(), Some(0), "{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let st = state(&e, "sheet.json");
    let sh = &st["agentMode"]["sheet"];
    assert_eq!(sh["title"], "Sign in to Claude Code", "{sh}");
    let centre = st["layout"]["centre"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
    let r = sh["rect"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
    assert_eq!(r[3], 280.0, "{sh}");
    assert_eq!(r[1] + r[3], centre[1] + centre[3], "at the bottom of the centre: {r:?} {centre:?}");
    assert_eq!(st["focus"], "panel", "the keyboard is in the terminal");
    let log = std::fs::read_to_string(e.root.join("bin/claude.login.log")).unwrap_or_default();
    assert!(log.contains("args=auth login"), "the fake login command runs in the sheet: {log}");
    let kids: Vec<String> = st["process"]["children"].as_array().unwrap().iter().filter_map(Value::as_str).map(String::from).collect();
    assert!(!kids.iter().any(|k| k == "sh" || k == "bash" || k == "zsh"), "no shell: {kids:?}");
    assert_eq!(st["agentMode"]["sheet"]["shells"], 0);
    let c = state(&e, "closed.json");
    assert_eq!(c["agentMode"]["sheet"], Value::Null);
    assert!(c["agent"]["detectRuns"].as_u64().unwrap() >= 2, "closing the sheet ends the sign-in and checks again");
    assert_eq!(c["focus"], "aux");
}

#[test]
fn at_lists_files_from_the_review_snapshot_not_the_finder() {
    let e = setup(json!([]));
    std::fs::create_dir_all(e.ws.join("docs/deep")).unwrap();
    std::fs::write(e.ws.join("docs/deep/zebra.md"), "z\n").unwrap();
    let s = format!(
        "settle\n{OPEN}type x\nkey backspace\ncmd workbench.action.chat.attachFile\nwait-for 15000 /quickInput/items contains \"zebra.md\"\n{}type zeb\nwait-for 15000 /agent/attach/query == \"zeb\"\nwait-for 15000 /quickInput/items/0 == \"zebra.md\"\n{}key enter\nsettle\n{}",
        dump(&e, "all.json"),
        dump(&e, "zeb.json"),
        dump(&e, "chosen.json")
    );
    agent(&e, &s);
    let a = state(&e, "all.json");
    assert_eq!(a["agentMode"]["services"]["finder"], "dormant");
    // CHANGED: the `@` list is now one walk of the folder with the finder's ignore rules (files and
    // folders, both modes), no longer the Review snapshot's files: the source is "walk", not "tracker"
    assert_eq!(a["agent"]["attach"]["source"], "walk", "{}", a["agent"]["attach"]);
    let items = a["quickInput"]["items"].to_string();
    assert!(items.contains("a.rs") && items.contains("zebra.md"), "{items}");
    let z = state(&e, "zeb.json");
    assert_eq!(z["quickInput"]["items"], json!(["zebra.md"]), "{}", z["quickInput"]);
    assert!(z["agent"]["attach"]["searches"].as_u64().unwrap() >= 2, "a search per query: {}", z["agent"]["attach"]);
    let c = state(&e, "chosen.json");
    assert!(c["agent"]["view"].to_string().contains("zebra.md") || c["chat"].to_string().contains("zebra.md"), "attached: {}", c["chat"]);
    assert!(Path::new(&e.ws).exists());
}

/// Screenshots (run on request): `FERRUM_SHOTS=<dir> cargo test -p ferrum --test
/// agent_mode_pane -- --ignored screenshots`: the empty state, a transcript with the change
/// card and the pane on a file, the narrow window, the handoff pane.
#[test]
#[ignore]
fn screenshots() {
    let dir = std::path::PathBuf::from(std::env::var("FERRUM_SHOTS").unwrap_or_else(|_| "/tmp/ferrum-agent-mode-a4".into()));
    std::fs::create_dir_all(&dir).unwrap();
    let shot = |n: &str| format!("shot {}\n", dir.join(format!("{n}.png")).display());
    let render = |e: &Env, script: &str, size: &str| {
        let sp = e.root.join("script.txt");
        std::fs::write(&sp, script).unwrap();
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"));
        cmd.arg("--size").arg(size).arg("--screenshot").arg(dir.join("unused.png")).arg("--script").arg(&sp).arg("--agent").arg(&e.ws);
        cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
            .env("FERRUM_STATE_DIR", e.root.join("state"))
            .env("FERRUM_LOG", "warn")
            .env("HOME", e.root.join("home"))
            .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()));
        let o = common::output(&mut cmd);
        assert_eq!(o.status.code(), Some(0), "{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    };
    let e = setup(json!([three_files()]));
    let s = format!(
        "settle\n{OPEN}settle\nwait 200\nsettle\n{}{SUBMIT}{}cmd ferrum.agentMode.openChanges {{\"file\": \"{}\"}}\nsettle\nwait 200\nsettle\n{}resize 820 760\nsettle\n{}",
        shot("agent-mode-empty"),
        turn_reviewed(0, 3),
        p(&e.ws.join("src/b.rs")),
        shot("agent-mode-card-and-pane"),
        shot("agent-mode-pane-narrow")
    );
    render(&e, &s, "1440x900");
    let e = claude_env();
    let s = format!(
        "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\ncmd workbench.action.chat.submit {{\"text\": \"rename it\"}}\n{}\
         cmd workbench.action.chat.handoff\nwait-for 20000 /agent/handoff/stage == \"review\"\nsettle\nwait 200\nsettle\n{}",
        turn_done(0),
        shot("agent-mode-handoff-pane")
    );
    render(&e, &s, "1440x900");
}

/// Agent Mode: `@` typed in the composer opens the file and folder popup at the input (the same
/// popup as the editor panel's, not the centred Quick Pick); Enter accepts the selected row and
/// sends nothing; the plus icon opens the system's file dialog instead of a list.
// The round-1 version expected the `@` list in the Quick Pick.
#[test]
fn at_and_the_plus_icon_in_agent_mode() {
    let e = setup(json!([]));
    std::fs::write(e.ws.join("src/zebra.md"), "z\n").unwrap();
    let s = format!(
        "settle\n{OPEN}type @zeb\nwait-for 15000 /agent/view/at/items/0 == \"zebra.md\"\n{}key enter\nsettle\n{}click-at /chat/composer/chips/0/rect\nwait-for 5000 /dialog/open == true\n{}dialog cancel\nsettle\n",
        dump(&e, "at.json"),
        dump(&e, "done.json"),
        dump(&e, "plus.json"),
    );
    agent(&e, &s);
    let a = state(&e, "at.json");
    let at = &a["agent"]["view"]["at"];
    assert!(a["quickInput"].is_null(), "not the centred Quick Pick: {}", a["quickInput"]);
    let (pop, input) = (at["rect"].as_array().unwrap(), at["inputRect"].as_array().unwrap());
    assert!(pop[1].as_f64().unwrap() + pop[3].as_f64().unwrap() <= input[1].as_f64().unwrap() + 1.0 || pop[1].as_f64().unwrap() >= input[1].as_f64().unwrap() + input[3].as_f64().unwrap() - 1.0, "at the input: popup {pop:?} input {input:?}");
    let d = state(&e, "done.json");
    assert_eq!(d["agent"]["view"]["attachments"], json!(["zebra.md"]), "{}", d["agent"]["view"]);
    assert_eq!(d["agent"]["view"]["input"], "", "the @query became the chip");
    assert_eq!(d["agent"]["view"]["at"]["open"], false);
    let p = state(&e, "plus.json");
    assert!(p["quickInput"].is_null() || p["quickInput"]["items"].is_null(), "no in-app list: {}", p["quickInput"]);
    assert_eq!(p["dialog"]["request"]["kind"], "files");
}

// ---- no keyboard ring before a key

/// The state after the window opened in Agent Mode and nothing was pressed.
fn started(e: &Env) -> Value {
    agent(e, &format!("settle\nwait 400\nsettle\n{}", dump(e, "start.json")));
    state(e, "start.json")
}

#[test]
fn no_header_or_page_control_shows_a_focus_ring_before_a_key() {
    // an agent that is ready
    let e = setup(json!([]));
    let st = started(&e);
    assert!(st["agent"]["view"]["ring"].is_null(), "ready agent: {}", st["agent"]["view"]);
    assert!(st["chromeFocus"]["part"].is_null(), "{}", st["chromeFocus"]);
    // an agent whose program is not there: the page that says so
    let e = env_with(
        true,
        "claude",
        json!([]),
        json!({ "ferrum.agent.customAgents": [{ "id": "fake", "name": "Fake Agent", "command": "/nonexistent/agent-bin", "args": [], "preferredMode": "default", "usesClientFs": false, "usesClientTerminal": false }] }),
    );
    let st = started(&e);
    assert!(st["agent"]["view"]["ring"].is_null(), "missing agent: {}", st["agent"]["view"]);
}
