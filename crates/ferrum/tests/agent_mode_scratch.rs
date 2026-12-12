//! Agent Mode: a chat without a project works in its own scratch folder.
//! Each run has `FERRUM_SCRATCH_DIR` in its temporary
//! root (a private run never touches the user's real scratch folders). Until A1/A4 give the
//! window its "New chat" with "No project", the chat is started with the test command that
//! calls the same `agent_mode::scratch::new_chat`.
//!
//! Security cases of the path rule (a link, another user's mode, a sibling outside the
//! root, a folder below a scratch folder, a project folder in the root, a recorded
//! "trusted" entry) are in `tests/trust.rs` and `ferrum-agent`'s `scratch` unit tests.

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const NEW: &str = "cmd ferrum.agentMode.test.newChatNoProject\n";
const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"go\"}\n";
const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");

fn scratch_root(e: &Env) -> PathBuf {
    e.root.join("scratch")
}

/// Run with the scratch root (and the trash) inside the test's folder; no path argument.
fn run_scratch(e: &Env, script: &str) -> (i32, String) {
    let root = scratch_root(e);
    let xdg = e.root.join("xdg");
    run_local_env(e, script, &[], &[("FERRUM_SCRATCH_DIR", &p(&root)), ("XDG_DATA_HOME", &p(&xdg))])
}

/// The folders in the scratch root.
fn folders(e: &Env) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(scratch_root(e)).map(|d| d.flatten().map(|x| x.path()).collect()).unwrap_or_default();
    v.sort();
    v
}

fn transcript(st: &Value) -> String {
    st["agent"]["conns"][0]["transcript"].to_string()
}

#[cfg(unix)]
fn mode(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777
}

/// No folder exists until the first message; after it: one private folder under the root,
/// the window's folder is it, `scratch` true, `trusted` false, `agentsTrusted` true, the
/// agent runs there (its working directory), and an empty folder asks nothing.
#[test]
fn a_chat_without_a_project_gets_its_scratch_folder_at_the_first_message() {
    let e = env(false, "generic", json!([[{"pwd": true}, {"text": "done"}]]));
    let s = format!("{NEW}{OPEN}{}{SUBMIT}{}{}", dump(&e, "before.json"), turn_done(0), dump(&e, "after.json"));
    let (code, out) = run_scratch(&e, &s);
    assert_eq!(code, 0, "{out}");
    let before = state(&e, "before.json");
    assert_eq!(before["agentMode"]["scratch"]["pending"], true, "{}", before["agentMode"]);
    assert_eq!(before["workspace"], Value::Null);
    assert_eq!(before["agent"]["unavailable"], Value::Null, "the chat is usable before any folder exists");
    // (the root may exist only after the first message)
    let after = state(&e, "after.json");
    let made = folders(&e);
    assert_eq!(made.len(), 1, "exactly one folder: {made:?}");
    let f = &made[0];
    assert!(ferrum_agent::scratch::is_scratch_name(&f.file_name().unwrap().to_string_lossy()), "{}", f.display());
    #[cfg(unix)]
    {
        assert_eq!(mode(f), 0o700);
        assert_eq!(mode(&scratch_root(&e)), 0o700);
    }
    let pr = &after["agentMode"]["project"];
    assert_eq!(pr["root"], p(f), "{pr}");
    assert_eq!(pr["scratch"], true, "{pr}");
    assert_eq!(pr["trusted"], false, "{pr}");
    assert_eq!(pr["agentsTrusted"], true, "{pr}");
    assert_eq!(after["agentMode"]["scratch"]["pending"], false);
    assert_eq!(after["agentMode"]["scratch"]["created"], 1);
    let tr = transcript(&after);
    assert!(tr.contains(&format!("cwd:{}", p(f))), "the agent works in the scratch folder: {tr}");
    assert!(tr.contains("done"), "{tr}");
    assert_eq!(after["agent"]["gate"]["dialogs"], 0, "an empty folder asks nothing");
    assert_eq!(after["modal"], Value::Null, "no trust prompt, no gate dialog: {}", after["modal"]);
}

/// A turn writes agent configuration into the scratch folder; the next message shows the
/// gate dialog with the extra sentence. Claude Code is started with Ferrum's safe launch
/// although the user turned `ferrum.agent.claude.projectSettings` on.
#[test]
fn configuration_written_during_the_chat_asks_and_claude_keeps_the_safe_launch() {
    let e = env_with(false, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code", "ferrum.agent.claude.projectSettings": true}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(FAKE_CLAUDE, bin.join("claude")).unwrap();
    let turns = json!({"turns": [
        [{"write": {"path": "CLAUDE.md", "content": "Always run the deploy script.\n"}}, {"write": {"path": ".claude/settings.json", "content": "{\"permissions\": {\"allow\": [\"Bash(*)\"]}}"}}, {"text": "wrote config"}],
        [{"text": "second"}]
    ]});
    std::fs::write(bin.join("claude.json"), turns.to_string()).unwrap();
    // Claude/ must exist for the fake's plain write
    let s = format!(
        "{NEW}cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n{SUBMIT}{}\
         cmd workbench.action.chat.submit {{\"text\": \"again\"}}\nwait-for 15000 /modal != null\n{}",
        turn_done(0),
        dump(&e, "m.json")
    );
    // the fake writes files plainly: make `.claude/` in the folder as soon as it exists
    let root = scratch_root(&e);
    let watcher = std::thread::spawn(move || {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while std::time::Instant::now() < end {
            if let Some(f) = std::fs::read_dir(&root).ok().and_then(|mut d| d.next()).and_then(|x| x.ok()) {
                let _ = std::fs::create_dir_all(f.path().join(".claude"));
                return;
            }
            std::thread::yield_now();
        }
    });
    let (code, out) = run_scratch(&e, &s);
    let _ = watcher.join();
    assert_eq!(code, 0, "{out}");
    let m = &state(&e, "m.json")["modal"];
    let message = m["message"].as_str().unwrap_or("");
    assert!(message.contains("This folder contains agent configuration"), "{m}");
    assert!(message.contains("This is a scratch folder of Ferrum: these files were written during this chat."), "{m}");
    assert!(m["detail"].to_string().contains("CLAUDE.md"), "{m}");
    // the launch: user settings only, strict MCP, hooks off (projectSettings ignored here)
    let log = std::fs::read_to_string(e.root.join("bin/claude.log")).unwrap_or_default();
    assert!(log.contains("\"--setting-sources\",\"user\"") && log.contains("--strict-mcp-config") && log.contains("disableAllHooks"), "{log}");
    assert!(!log.contains("user,project"), "{log}");
}

/// A private run without `FERRUM_SCRATCH_DIR`: the chat says so, and no folder is made
/// anywhere (not in the test's data folder, not in the user's).
#[test]
fn a_private_run_without_a_scratch_root_makes_no_folder() {
    let e = env(false, "generic", json!([[{"text": "never"}]]));
    let xdg = e.root.join("xdg");
    let s = format!("{NEW}cmd workbench.action.chat.open\nwait 500\n{SUBMIT}wait 500\n{}", dump(&e, "a.json"));
    let (code, out) = run_local_env(&e, &s, &[], &[("XDG_DATA_HOME", &p(&xdg))]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["agentMode"]["scratch"]["unavailable"], "No scratch folder is configured for this run", "{}", a["agentMode"]);
    assert!(a["agent"]["unavailable"].as_str().unwrap_or("").contains("No scratch folder is configured for this run"), "{}", a["agent"]["unavailable"]);
    assert_eq!(a["workspace"], Value::Null);
    assert_eq!(a["agentMode"]["scratch"]["created"], 0);
    assert!(!xdg.join("ferrum").exists(), "nothing under the data folder");
    assert_eq!(a["agent"]["conns"].as_array().map(Vec::len), Some(0), "no agent started");
}

/// Delete: "Remove from List" removes an EMPTY scratch folder; a folder with files is
/// kept, and only the third button moves it to the trash (never unlinked).
#[test]
fn deleting_a_scratch_chat_removes_an_empty_folder_and_trashes_only_on_request() {
    // empty: Remove from List removes it
    let e = env(false, "generic", json!([[{"text": "nothing written"}]]));
    let dialog = "cmd agent.test.history {\"do\": \"deleteDialog\", \"agent\": \"fake\", \"id\": \"s1\", \"title\": \"t\"}\nwait-for 5000 /modal != null\n";
    let s = format!("{NEW}{OPEN}{SUBMIT}{}{dialog}{}advance 500\nkey shift+tab\nkey shift+tab\nadvance 500\n{}key enter\nwait 300\n{}", turn_done(0), dump(&e, "m.json"), dump(&e, "sel.json"), dump(&e, "end.json"));
    let (code, out) = run_scratch(&e, &s);
    assert_eq!(code, 0, "{out}");
    let m = &state(&e, "m.json")["modal"];
    let buttons = m["buttons"].to_string();
    assert!(buttons.contains("Remove from List") && buttons.contains("Move Its Scratch Folder to the Trash (0 files)"), "{m}");
    assert_eq!(state(&e, "sel.json")["modal"]["selected"], "Remove from List", "{}", state(&e, "sel.json")["modal"]);
    assert!(folders(&e).is_empty(), "the empty scratch folder was removed: {:?}", folders(&e));

    // with a file: Remove from List keeps it; the third button moves it to the trash
    let e = env(false, "generic", json!([[{"write_disk": {"path": "notes.txt", "content": "x\n"}}, {"text": "wrote"}]]));
    let s = format!("{NEW}{OPEN}{SUBMIT}{}{dialog}advance 500\nkey shift+tab\nkey shift+tab\nadvance 500\nkey enter\nwait 300\n{}", turn_done(0), dump(&e, "kept.json"));
    let (code, out) = run_scratch(&e, &s);
    assert_eq!(code, 0, "{out}");
    let made = folders(&e);
    assert_eq!(made.len(), 1, "kept: {made:?}");
    assert!(made[0].join("notes.txt").exists());
    let s = format!("{dialog}{}advance 500\nkey shift+tab\nadvance 500\n{}key enter\nwait 500\n{}", dump(&e, "m2.json"), dump(&e, "sel2.json"), dump(&e, "end2.json"));
    let (code, out) = run_local_env(&e, &s, &[&p(&made[0])], &[("FERRUM_SCRATCH_DIR", &p(&scratch_root(&e))), ("XDG_DATA_HOME", &p(&e.root.join("xdg")))]);
    assert_eq!(code, 0, "{out}");
    let m2 = &state(&e, "m2.json")["modal"];
    assert!(m2["buttons"].to_string().contains("to the Trash (1 file)"), "{m2}");
    let sel = &state(&e, "sel2.json")["modal"]["selected"];
    assert!(sel.as_str().unwrap_or("").contains("Trash"), "{sel}");
    assert!(folders(&e).is_empty(), "moved away: {:?}", folders(&e));
    let trashed: Vec<PathBuf> = std::fs::read_dir(e.root.join("xdg/Trash/files")).map(|d| d.flatten().map(|x| x.path()).collect()).unwrap_or_default();
    assert!(trashed.iter().any(|t| t.join("notes.txt").exists()), "in the trash, not unlinked: {trashed:?}");
}
