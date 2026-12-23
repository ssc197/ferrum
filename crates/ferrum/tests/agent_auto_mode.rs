//! Permission modes chosen by the user: the mode picker with
//! descriptions (Claude Code: Manual, Auto-edit, Auto, Plan; Codex: Read-only, Manual, Auto-edit,
//! Auto (sandboxed)), the one-time Auto confirmation, the default-mode settings (user layer
//! only) and the per-folder override (user state), the permission card's mode buttons, the
//! unattended detection under the new rule "no prompt in a mode the user did not choose",
//! the status item's warning colour, the inline session staying restrictive. With the
//! fake `claude` / fake `codex`; also run against the remote harness (`agent_remote`).

mod fake_program;
#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");
const FAKE_CODEX: &str = env!("CARGO_BIN_EXE_ferrum-fake-codex");
const OPEN_CLAUDE: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n";
const OPEN_CODEX: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/codex == \"ready\"\n";

fn submit(text: &str) -> String {
    format!("cmd workbench.action.chat.submit {{\"text\": \"{text}\"}}\n")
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
    e
}

fn claude_log(e: &Env) -> String {
    std::fs::read_to_string(e.root.join("bin/claude.log")).unwrap_or_default()
}

fn has_danger(st: &Value) -> bool {
    st["agent"].to_string().contains("DANGER")
}

fn ok(e: &Env, s: &str, files: &[&str]) {
    let mut args = vec![p(&e.ws)];
    args.extend(files.iter().map(|f| p(&e.ws.join(f))));
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let (code, out) = run(e, s, &a);
    assert_eq!(code, 0, "{out}");
}

/// An edit request of a file inside the folder (not dangerous).
fn edit_ask() -> Value {
    json!({"ask": {"subtype":"can_use_tool","tool_name":"Edit","tool_use_id":"te","input":{"file_path":"$ROOT/a.txt","old_string":"a","new_string":"b"}},
        "id": "r1", "allow": [{"text": "allowed"}], "deny": [{"text": "refused"}]})
}

const ACCEPT_AUTO: &str = "wait-for 15000 /modal != null\nadvance 500\nkey tab\nkey enter\nwait-for 15000 /modal == null\n";

#[test]
fn picker_lists_the_modes_and_auto_asks_once() {
    let e = claude_env(json!({}), json!({}));
    let s = format!(
        "{OPEN_CLAUDE}{}{}cmd workbench.action.chat.selectMode\nwait-for 5000 /quickInput != null\n{}key escape\n\
         cmd agent.test.chooseMode {{\"mode\": \"auto\"}}\nwait-for 15000 /modal != null\n{}advance 500\nkey enter\nwait-for 15000 /modal == null\nsettle\n{}\
         cmd agent.test.chooseMode {{\"mode\": \"auto\"}}\nwait-for 15000 /modal != null\nkey tab\nkey enter\n{}{ACCEPT_AUTO}wait-for 15000 /agent/conns/0/mode == \"auto\"\nsettle\n{}{}{}",
        submit("one"),
        turn_done(0),
        dump(&e, "pick.json"),
        dump(&e, "modal.json"),
        dump(&e, "cancelled.json"),
        dump(&e, "guarded.json"),
        submit("two"),
        turn_done(1),
        dump(&e, "auto.json")
    );
    ok(&e, &s, &[]);
    let q = &state(&e, "pick.json")["quickInput"];
    assert_eq!(q["items"], json!(["Manual", "Auto-edit", "Auto", "Plan"]), "{q}");
    assert_eq!(q["ids"], json!(["default", "acceptEdits", "auto", "plan"]), "{q}");
    let d: Vec<String> = q["descriptions"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
    assert_eq!(d[0], "Asks before every edit and every command.");
    assert_eq!(d[1], "Edits files without asking; still asks before commands.");
    assert!(d[2].starts_with("Claude Code's auto mode: its safety check approves what it judges safe and asks you about the rest"), "{d:?}");
    assert_eq!(d[3], "Reads and plans; changes nothing.");
    // the one-time confirmation: Cancel is the default, "Use Auto Mode" needs a deliberate move
    let m = &state(&e, "modal.json")["modal"];
    assert_eq!(m["message"], "Use Claude Code's auto mode?");
    assert_eq!(m["buttons"], json!(["Use Auto Mode", "Cancel"]));
    assert_eq!(m["default"], "Cancel");
    assert_eq!(m["dangerous"], json!(["Use Auto Mode"]));
    for w in ["WITHOUT asking you", "still asks you here with a card", "Review still lists every change", "Stop interrupts", "folders you trust"] {
        assert!(m["detail"].as_str().unwrap().contains(w), "{w}: {m}");
    }
    // Cancel keeps Ask and remembers nothing
    let c = state(&e, "cancelled.json");
    assert_eq!(c["agent"]["conns"][0]["mode"], "default");
    assert_eq!(c["agent"]["autoModeAccepted"], false);
    // Tab + Enter inside the guard choose nothing
    assert!(!state(&e, "guarded.json")["modal"].is_null(), "the guard holds the dialog");
    // accepted: Auto, remembered in the USER settings, no DANGER, the status item warns
    let a = state(&e, "auto.json");
    assert_eq!(a["agent"]["conns"][0]["mode"], "auto", "{}", a["agent"]["conns"][0]);
    assert_eq!(a["agent"]["autoModeAccepted"], true);
    let user: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    assert_eq!(user["ferrum.agent.autoModeAccepted"], true, "{user}");
    assert!(!has_danger(&a), "{}", a["agent"]["extras"]);
    assert!(!a["statusBackgrounds"]["status.agent"].is_null(), "{}", a["statusBackgrounds"]);
    assert!(a["statusById"]["status.agent"].as_str().unwrap().contains("(Auto)"), "{}", a["statusById"]);
    let log = claude_log(&e);
    assert!(log.contains(r#""subtype":"set_permission_mode""#) && log.contains(r#""mode":"auto""#), "{log}");
}

#[test]
fn the_default_mode_setting_applies_and_a_workspace_cannot_set_it() {
    // the user's default: Auto from the start, no dialog (the setting is the choice)
    let e = claude_env(json!({}), json!({"ferrum.agent.claude.defaultMode": "auto"}));
    ok(&e, &format!("{OPEN_CLAUDE}{}{}{}", submit("one"), turn_done(0), dump(&e, "a.json")), &[]);
    let a = state(&e, "a.json");
    assert_eq!(a["agent"]["conns"][0]["mode"], "auto", "{}", a["agent"]["conns"][0]);
    assert!(a["modal"].is_null() && !has_danger(&a), "{}", a["agent"]["extras"]);
    // the first launch is in Ask; Auto comes from the user's choice through the control protocol
    assert!(claude_log(&e).contains("--permission-mode") && claude_log(&e).contains("\"manual\""), "{}", claude_log(&e));
    // the workspace's settings: ignored (restricted keys, user layer only)
    let e = claude_env(json!({}), json!({}));
    std::fs::create_dir_all(e.ws.join(".vscode")).unwrap();
    std::fs::write(e.ws.join(".vscode/settings.json"), r#"{"ferrum.agent.claude.defaultMode": "auto", "ferrum.agent.autoModeAccepted": true}"#).unwrap();
    ok(&e, &format!("{OPEN_CLAUDE}{}{}{}", submit("one"), turn_done(0), dump(&e, "w.json")), &[]);
    let w = state(&e, "w.json");
    assert_eq!(w["agent"]["conns"][0]["mode"], "default");
    assert_eq!(w["agent"]["autoModeAccepted"], false);
    assert!(!claude_log(&e).contains(r#""mode":"auto""#));
}

#[test]
fn the_folder_override_lives_in_user_state() {
    let e = claude_env(json!({}), json!({"ferrum.agent.claude.defaultMode": "auto-edit"}));
    let s = format!("settle\ncmd agent.setFolderDefaultMode {{\"mode\": \"plan\"}}\n{OPEN_CLAUDE}{}{}{}", submit("one"), turn_done(0), dump(&e, "a.json"));
    ok(&e, &s, &[]);
    let a = state(&e, "a.json");
    assert_eq!(a["agent"]["startMode"], "plan");
    assert_eq!(a["agent"]["conns"][0]["mode"], "plan", "{}", a["agent"]["conns"][0]);
    let f = std::fs::read_to_string(e.cfg.join("agent-modes.json")).unwrap();
    assert!(f.contains("\"claude-code\": \"plan\""), "{f}");
    assert!(!e.ws.join(".vscode").exists(), "nothing written into the workspace");
}

#[test]
fn card_allow_edits_this_session_switches_to_auto_edit() {
    let e = claude_env(json!({"turns": [[edit_ask()]]}), json!({}));
    std::fs::write(e.ws.join("a.txt"), "a").unwrap();
    let s = format!(
        "{OPEN_CLAUDE}{}wait-for 15000 /agent/cards >= 1\nsettle\n{}cmd agent.test.cardMode {{\"id\": 1, \"action\": \"edits\"}}\n{}wait-for 15000 /agent/conns/0/mode == \"acceptEdits\"\nsettle\n{}",
        submit("edit it"),
        dump(&e, "card.json"),
        turn_done(0),
        dump(&e, "end.json")
    );
    ok(&e, &s, &[]);
    let card = &state(&e, "card.json")["agent"]["cards"][0];
    assert_eq!(card["modeButtons"], json!(["Allow Edits This Session", "Switch to Auto"]), "{card}");
    assert_eq!(card["default"], 0, "Deny stays the default");
    let end = state(&e, "end.json");
    let c = &end["agent"]["cards"][0];
    assert!(c["answer"].as_str().unwrap().contains("Auto-edit"), "{c}");
    assert!(end["agent"]["conns"][0]["transcript"].to_string().contains("allowed"), "the CLI got Allow Once");
    assert!(!end["statusBackgrounds"]["status.agent"].is_null(), "Auto-edit warns: {}", end["statusBackgrounds"]);
    assert!(claude_log(&e).contains(r#""mode":"acceptEdits""#));
}

#[test]
fn card_switch_to_auto_with_and_without_prior_acceptance() {
    for accepted in [false, true] {
        let e = claude_env(json!({"turns": [[edit_ask()]]}), json!({"ferrum.agent.autoModeAccepted": accepted}));
        std::fs::write(e.ws.join("a.txt"), "a").unwrap();
        let confirm = if accepted { "" } else { ACCEPT_AUTO };
        let s = format!(
            "{OPEN_CLAUDE}{}wait-for 15000 /agent/cards >= 1\nsettle\ncmd agent.test.cardMode {{\"id\": 1, \"action\": \"auto\"}}\n{}{confirm}{}wait-for 15000 /agent/conns/0/mode == \"auto\"\nsettle\n{}",
            submit("edit it"),
            dump(&e, "after.json"),
            turn_done(0),
            dump(&e, "end.json")
        );
        ok(&e, &s, &[]);
        let after = state(&e, "after.json");
        assert_eq!(after["modal"].is_null(), accepted, "a dialog only the first time: {}", after["modal"]);
        if !accepted {
            assert!(after["agent"]["cards"][0]["answer"].is_null(), "not answered before the confirmation");
        }
        let end = state(&e, "end.json");
        assert_eq!(end["agent"]["conns"][0]["mode"], "auto");
        assert!(end["agent"]["cards"][0]["answer"].as_str().unwrap().contains("Auto"));
        assert!(end["agent"]["conns"][0]["transcript"].to_string().contains("allowed"));
        assert!(!has_danger(&end), "{}", end["agent"]["extras"]);
    }
}

#[test]
fn a_mode_the_user_did_not_choose_is_still_a_danger() {
    let status = |m: &str| json!({"emit": {"type":"system","subtype":"status","permissionMode": m, "session_id": "$SID"}});
    // `auto` reported without the user's choice: DANGER, back to Ask
    let e = claude_env(json!({"turns": [[status("auto"), {"text": "x"}]]}), json!({}));
    ok(&e, &format!("{OPEN_CLAUDE}{}{}wait-for 15000 /agent/conns/0/mode == \"default\"\nsettle\n{}", submit("go"), turn_done(0), dump(&e, "a.json")), &[]);
    assert!(has_danger(&state(&e, "a.json")), "auto without the choice");
    // the user chose Auto (default setting): the CLI reporting `auto` is expected
    let e = claude_env(json!({"turns": [[status("auto"), {"text": "x"}]]}), json!({"ferrum.agent.claude.defaultMode": "auto"}));
    ok(&e, &format!("{OPEN_CLAUDE}{}{}{}", submit("go"), turn_done(0), dump(&e, "b.json")), &[]);
    let b = state(&e, "b.json");
    assert!(!has_danger(&b), "{}", b["agent"]["extras"]);
    assert_eq!(b["agent"]["conns"][0]["mode"], "auto");
    // `bypassPermissions` is never a choice: DANGER even in Auto
    let e = claude_env(json!({"turns": [[status("bypassPermissions"), {"text": "x"}]]}), json!({"ferrum.agent.claude.defaultMode": "auto"}));
    ok(&e, &format!("{OPEN_CLAUDE}{}{}wait-for 15000 /agent/conns/0/mode == \"default\"\nsettle\n{}", submit("go"), turn_done(0), dump(&e, "c.json")), &[]);
    assert!(has_danger(&state(&e, "c.json")), "bypassPermissions");
}

/// The user's Auto survives a restart of `claude`: the resume launches with
/// `--permission-mode auto` (through the server's guard in the remote suite: it passes
/// only because the spawn request carries the user's choice).
#[test]
fn auto_resumes_in_auto() {
    let result = json!({"emit": {"type":"result","subtype":"success","is_error":false,"stop_reason":"end_turn","result":"","session_id":"$SID"}});
    let e = claude_env(json!({"turns": [[{"text": "one"}, result, {"exit": 0}]], "resume_turns": [[{"text": "resumed in auto"}]]}), json!({"ferrum.agent.claude.defaultMode": "auto"}));
    let s = format!(
        "{OPEN_CLAUDE}{}{}wait-for 15000 /agent/conns/0/mode == \"auto\"\nwait 500\n{}{}{}",
        submit("one"),
        turn_done(0),
        submit("two"),
        turn_done(1),
        dump(&e, "a.json")
    );
    ok(&e, &s, &[]);
    let a = state(&e, "a.json");
    assert!(a["agent"]["conns"][0]["transcript"].to_string().contains("resumed in auto"), "{}", a["agent"]["conns"][0]);
    let log = claude_log(&e);
    let resume = log.lines().find(|l| l.contains("--resume")).unwrap_or_else(|| panic!("no resume: {log}"));
    assert!(resume.contains(r#""--permission-mode","auto""#), "{resume}");
    assert!(!has_danger(&a));
}

#[test]
fn inline_chat_stays_restrictive_with_auto_as_default() {
    let e = claude_env(json!({}), json!({"ferrum.agent.claude.defaultMode": "auto"}));
    std::fs::write(e.ws.join("b.rs"), "fn b() { 1 }\n").unwrap();
    let s = format!(
        "{OPEN_CLAUDE}{}{}cmd workbench.action.focusActiveEditorGroup\nsettle\nkey ctrl+i\ntype return 2\nkey enter\nwait 2000\n{}",
        submit("one"),
        turn_done(0),
        dump(&e, "a.json")
    );
    ok(&e, &s, &["b.rs"]);
    let log = claude_log(&e);
    let launches: Vec<&str> = log.lines().filter(|l| l.contains("\"argv\"")).collect();
    assert!(launches.len() >= 2, "{log}");
    for l in &launches {
        assert!(!l.contains(r#""--permission-mode","auto""#), "never launched in auto: {l}");
    }
    assert!(log.contains(r#""mode":"plan""#), "the inline session is switched to Plan: {log}");
}

#[test]
fn codex_picker_and_the_policy_of_each_turn() {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "codex"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    fake_program::install(FAKE_CODEX, bin.join("codex")).unwrap();
    std::fs::write(bin.join("codex.json"), json!({"log": true, "turns": [[{"text": "one"}], [{"text": "two"}]]}).to_string()).unwrap();
    let s = format!(
        "{OPEN_CODEX}{}{}cmd workbench.action.chat.selectMode\nwait-for 5000 /quickInput != null\n{}key escape\ncmd agent.test.chooseMode {{\"mode\": \"auto-sandboxed\"}}\nwait-for 15000 /agent/conns/0/mode == \"auto-sandboxed\"\n{}{}{}",
        submit("one"),
        turn_done(0),
        dump(&e, "pick.json"),
        submit("two"),
        turn_done(1),
        dump(&e, "a.json")
    );
    ok(&e, &s, &[]);
    let q = &state(&e, "pick.json")["quickInput"];
    assert_eq!(q["items"], json!(["Read-only", "Manual", "Auto-edit", "Auto (sandboxed)"]), "{q}");
    assert!(q["descriptions"][3].as_str().unwrap().starts_with("Never asks: edits the workspace and runs commands inside the sandbox (no network)"), "{q}");
    let a = state(&e, "a.json");
    assert!(a["modal"].is_null(), "no Auto dialog for Codex's sandboxed mode");
    assert!(!a["statusBackgrounds"]["status.agent"].is_null());
    let log = std::fs::read_to_string(bin.join("codex.log")).unwrap();
    let starts: Vec<Value> = log.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|v| v["method"] == "turn/start").collect();
    assert_eq!(starts.len(), 2, "{log}");
    assert_eq!(starts[0]["params"]["approvalPolicy"], "untrusted");
    assert_eq!(starts[1]["params"]["approvalPolicy"], "never");
    assert_eq!(starts[1]["params"]["sandboxPolicy"], json!({"type": "workspaceWrite", "writableRoots": [], "networkAccess": false}));
    assert!(!log.contains("dangerFullAccess") && !log.contains("danger-full-access"));
}

#[test]
fn codex_default_mode_setting() {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "codex", "ferrum.agent.codex.defaultMode": "auto-sandboxed"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    fake_program::install(FAKE_CODEX, bin.join("codex")).unwrap();
    std::fs::write(bin.join("codex.json"), json!({"log": true, "turns": [[{"text": "one"}]]}).to_string()).unwrap();
    ok(&e, &format!("{OPEN_CODEX}{}{}{}", submit("one"), turn_done(0), dump(&e, "a.json")), &[]);
    assert_eq!(state(&e, "a.json")["agent"]["conns"][0]["mode"], "auto-sandboxed");
    let log = std::fs::read_to_string(bin.join("codex.log")).unwrap();
    assert!(log.lines().any(|l| l.contains("turn/start") && l.contains("\"approvalPolicy\":\"never\"")), "{log}");
}
