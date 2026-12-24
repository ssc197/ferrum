//! Chat history in the app: "Show Chats..." lists the folder's
//! past chats from a FIXTURE Claude Code store under a temporary HOME (never the real one)
//! and from the fake Codex's `thread/list`, grouped Today / Yesterday / Last 7 days /
//! Older; picking one shows its transcript; the next message resumes it (`--resume <id>`
//! with the launch limits, the gate first; Codex `thread/resume`); the open chat is shown
//! again after a restart without starting anything; rename / delete / clear; a WSL window
//! reads the distribution's store through the server; idle costs nothing.

mod fake_program;
#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");
const FAKE_CODEX: &str = env!("CARGO_BIN_EXE_ferrum-fake-codex");
const OPEN_CLAUDE: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n";
const SHOW: &str = "cmd workbench.action.chat.history\n";

const TODAY: &str = "11111111-1111-4111-8111-111111111111";
const YESTERDAY: &str = "22222222-2222-4222-8222-222222222222";
const WEEK: &str = "33333333-3333-4333-8333-333333333333";
const OLD: &str = "44444444-4444-4444-8444-444444444444";
const HUGE: &str = "55555555-5555-4555-8555-555555555555";
const BROKEN: &str = "66666666-6666-4666-8666-666666666666";
const FOREIGN: &str = "77777777-7777-4777-8777-777777777777";

fn encode(folder: &Path) -> String {
    folder.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

fn home(e: &Env) -> PathBuf {
    e.root.join("home")
}

fn line(v: Value) -> String {
    format!("{v}\n")
}

fn session(dir: &Path, id: &str, folder: &Path, prompt: &str, title: Option<&str>, age: Duration) {
    let f = folder.to_string_lossy();
    let mut s = line(json!({"type": "user", "cwd": f, "sessionId": id, "timestamp": "2026-11-01T10:00:00.000Z", "message": {"role": "user", "content": prompt}}));
    s += &line(json!({"type": "assistant", "cwd": f, "sessionId": id, "message": {"role": "assistant", "content": [{"type": "text", "text": format!("Answer to {prompt}")}, {"type": "tool_use", "id": format!("tu-{id}"), "name": "Bash", "input": {"command": "ls"}}]}}));
    s += &line(json!({"type": "user", "cwd": f, "sessionId": id, "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": format!("tu-{id}"), "content": "a.txt"}]}}));
    if let Some(t) = title {
        s += &line(json!({"type": "ai-title", "aiTitle": t, "sessionId": id}));
    }
    let p = dir.join(format!("{id}.jsonl"));
    std::fs::write(&p, s).unwrap();
    let f = std::fs::File::options().write(true).open(&p).unwrap();
    f.set_modified(SystemTime::now() - age).unwrap();
}

/// The fixture store: four sessions of different ages, a huge one (one 3 MiB line), a
/// malformed one, and another project's session that must never be listed.
fn fixture(e: &Env, folder: &Path) {
    let d = home(e).join(".claude/projects").join(encode(folder));
    std::fs::create_dir_all(&d).unwrap();
    let day = Duration::from_secs(86_400);
    session(&d, TODAY, folder, "fix the parser", Some("Fix the parser bug"), Duration::from_secs(60));
    session(&d, YESTERDAY, folder, "write the docs", None, day);
    session(&d, WEEK, folder, "rename the module", None, day * 3);
    session(&d, OLD, folder, "old refactor", None, day * 30);
    std::fs::write(d.join(format!("{HUGE}.jsonl")), format!("{{\"type\":\"user\",\"message\":{{\"content\":\"{}\"}}}}", "x".repeat(3 << 20))).unwrap();
    std::fs::write(d.join(format!("{BROKEN}.jsonl")), "not json\n{broken\n").unwrap();
    let other = e.root.join("other-project");
    std::fs::create_dir_all(&other).unwrap();
    let od = home(e).join(".claude/projects").join(encode(&other));
    std::fs::create_dir_all(&od).unwrap();
    session(&od, FOREIGN, &other, "secret of another project", Some("Another project"), Duration::from_secs(30));
}

fn claude_on_path(e: &Env, script: Value) {
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let _ = fake_program::install(FAKE_CLAUDE, bin.join("claude"));
    std::fs::write(bin.join("claude.json"), script.to_string()).unwrap();
}

fn env_claude() -> Env {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    claude_on_path(&e, json!({"turns": [[{"text": "Resumed reply"}]]}));
    fixture(&e, &e.ws);
    e
}

/// [`run_local`] with the temporary HOME (the fixture store; never the user's own).
fn run_home(e: &Env, script: &str) -> (i32, String) {
    if remote() {
        return run_remote(e, script, &[&p(&e.ws)], &[]);
    }
    let script_path = e.root.join("script.txt");
    std::fs::write(&script_path, script).unwrap();
    std::fs::create_dir_all(home(e)).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render")
        .arg("--script")
        .arg(&script_path)
        .arg(p(&e.ws))
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn")
        .env("HOME", home(e))
        .env_remove("CLAUDE_CONFIG_DIR")
        .env("CODEX_HOME", home(e).join(".codex"))
        .env("XDG_DATA_HOME", e.root.join("xdg"))
        .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()));
    let out = agent_env::common::output(&mut cmd);
    (out.status.code().unwrap_or(-1), format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

fn spawn_log(e: &Env, name: &str) -> String {
    std::fs::read_to_string(e.root.join("bin").join(name)).unwrap_or_default()
}

/// Pick the first item matching `text` in the open pick.
fn pick(text: &str) -> String {
    format!("type {text}\nwait 100\nkey enter\n")
}

#[test]
fn the_list_is_grouped_ordered_searchable_and_this_folders_only() {
    let e = env_claude();
    let s = format!("{OPEN_CLAUDE}{SHOW}wait-for 15000 /agent/history/picksOpened == 1\nwait-for 15000 /agent/history/gathering == false\n{}type docs\nwait 100\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run_home(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let pick = a["agent"]["history"]["pick"].as_array().cloned().unwrap_or_default();
    let rows: Vec<(String, String)> = pick.iter().map(|r| (r["group"].as_str().unwrap_or("").to_string(), r["label"].as_str().unwrap_or("").to_string())).collect();
    assert_eq!(
        rows,
        vec![
            ("Today".to_string(), "Fix the parser bug".to_string()),
            ("Yesterday".to_string(), "write the docs".to_string()),
            ("Last 7 days".to_string(), "rename the module".to_string()),
            ("Older".to_string(), "old refactor".to_string()),
        ],
        "{a:#}"
    );
    let d0 = pick[0]["description"].as_str().unwrap_or("");
    assert!(d0.starts_with("Claude Code \u{00b7} ") && d0.contains("1 message"), "{d0}");
    let all = a.to_string();
    assert!(!all.contains("Another project") && !all.contains("secret of another project") && !all.contains(FOREIGN), "another project's chat was listed");
    let notes = a["agent"]["history"]["notes"].to_string();
    assert!(notes.contains("unreadable") && notes.contains("too large"), "{notes}");
    assert_eq!(a["quickInput"]["mode"], "pick");
    // search filters the pick
    let b = state(&e, "b.json");
    assert_eq!(b["quickInput"]["items"], json!(["write the docs"]), "{}", b["quickInput"]);
    // nothing was started for listing
    assert_eq!(a["agent"]["conns"].as_array().map(Vec::len), Some(0));
    assert!(!spawn_log(&e, "claude.log").contains("stream-json"));
}

#[cfg(unix)]
#[test]
fn a_picked_chat_shows_its_transcript_and_resumes_with_the_limits() {
    let e = env_claude();
    let s = format!(
        "{OPEN_CLAUDE}{SHOW}wait-for 15000 /agent/history/picksOpened == 1\nwait-for 15000 /agent/history/gathering == false\n{}wait-for 15000 /agent/history/restored/id == \"{TODAY}\"\n{}cmd workbench.action.chat.submit {{\"text\": \"and now the tests\"}}\n{}{}",
        pick("parser"),
        dump(&e, "a.json"),
        turn_done(0),
        dump(&e, "b.json")
    );
    let (code, out) = run_home(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let r = &a["agent"]["history"]["restored"];
    assert_eq!(r["title"], "Fix the parser bug");
    let tr = r["transcript"].to_string();
    assert!(tr.contains("fix the parser") && tr.contains("Answer to fix the parser") && tr.contains("ls"), "{tr}");
    assert_eq!(a["agent"]["conns"].as_array().map(Vec::len), Some(0), "nothing started by opening a past chat");
    let b = state(&e, "b.json");
    let conn = &b["agent"]["conns"][0];
    assert_eq!(conn["session"], TODAY, "{conn}");
    let t = conn["transcript"].to_string();
    assert!(t.contains("fix the parser") && t.contains("and now the tests") && t.contains("Resumed reply"), "{t}");
    assert_eq!(b["agent"]["history"]["resumed"], 1);
    // the launch: --resume <that id>, never --session-id, with every limit
    let log = spawn_log(&e, "claude.log");
    let spawn = log.lines().find(|l| l.contains("stream-json")).unwrap_or_default();
    assert!(spawn.contains(&format!("\"--resume\",\"{TODAY}\"")) && !spawn.contains("--session-id"), "{log}");
    for want in ["--setting-sources", "--strict-mcp-config", "disableAllHooks", "\"--permission-mode\",\"manual\""] {
        assert!(spawn.contains(want), "{want} missing: {spawn}");
    }
    // Ferrum's index: the folder's open chat, owner-only
    let ix = e.root.join("state/chat-history.json");
    let text = std::fs::read_to_string(&ix).unwrap();
    assert!(text.contains(TODAY), "{text}");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&ix).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(!e.ws.join(".ferrum").exists(), "nothing written into the workspace");
}

#[test]
fn the_gate_comes_before_a_resumed_chat_starts() {
    let e = env_claude();
    std::fs::write(e.ws.join("CLAUDE.md"), "Be helpful.\n").unwrap();
    let s = format!(
        "{OPEN_CLAUDE}{SHOW}wait-for 15000 /agent/history/picksOpened == 1\nwait-for 15000 /agent/history/gathering == false\n{}wait-for 15000 /agent/history/restored/id == \"{TODAY}\"\ncmd workbench.action.chat.submit {{\"text\": \"go\"}}\nwait-for 15000 /modal != null\nwait 300\n{}",
        pick("parser"),
        dump(&e, "a.json")
    );
    let (code, out) = run_home(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert!(a["modal"]["message"].as_str().is_some(), "{}", a["modal"]);
    assert!(!spawn_log(&e, "claude.log").contains("--resume"), "no process before the user decided");
}

#[test]
fn a_restart_reopens_the_last_chat_without_starting_anything_and_idles() {
    let e = env_claude();
    let s1 = format!("{OPEN_CLAUDE}{SHOW}wait-for 15000 /agent/history/picksOpened == 1\nwait-for 15000 /agent/history/gathering == false\n{}wait-for 15000 /agent/history/restored/id == \"{YESTERDAY}\"\nwait 300\n", pick("docs"));
    let (code, out) = run_home(&e, &s1);
    assert_eq!(code, 0, "{out}");
    // the second start: the chat shows the same past chat, nothing runs
    let s2 = format!("{OPEN_CLAUDE}wait-for 15000 /agent/history/restored/id == \"{YESTERDAY}\"\nwait 500\n{}wait 3000\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run_home(&e, &s2);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let b = state(&e, "b.json");
    assert!(a["agent"]["history"]["restored"]["transcript"].to_string().contains("write the docs"));
    assert_eq!(b["agent"]["conns"].as_array().map(Vec::len), Some(0), "nothing started");
    assert!(!spawn_log(&e, "claude.log").contains("stream-json"), "no claude process");
    // idle with the reopened chat on screen: no wake, no timer
    assert_eq!(a["wakes"], b["wakes"], "idle woke the UI");
    assert_eq!(a["timers"], b["timers"]);
}

/// The past chat on screen belongs to its folder: another folder opened in the same window
/// starts with an empty chat, its next message resumes nothing, and the first folder shows its chat again.
#[test]
fn another_folder_opened_in_the_window_does_not_show_the_first_folders_chat() {
    if remote() {
        return;
    }
    let e = env_claude();
    let new = e.root.join("new-folder");
    std::fs::create_dir_all(&new).unwrap();
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &new, true).unwrap();
    let s = format!(
        "{OPEN_CLAUDE}{SHOW}wait-for 15000 /agent/history/picksOpened == 1\nwait-for 15000 /agent/history/gathering == false\n{}wait-for 15000 /agent/history/restored/id == \"{YESTERDAY}\"\n{}drop {}\nwait 300\n{OPEN_CLAUDE}wait 500\n{}drop {}\nwait 300\n{OPEN_CLAUDE}wait-for 15000 /agent/history/restored/id == \"{YESTERDAY}\"\n{}",
        pick("docs"),
        dump(&e, "first.json"),
        p(&new),
        dump(&e, "new.json"),
        p(&e.ws),
        dump(&e, "back.json"),
    );
    let (code, out) = run_home(&e, &s);
    let first = state(&e, "first.json");
    assert!(first["agent"]["history"]["restored"].to_string().contains("write the docs"), "{out}");
    let n = state(&e, "new.json");
    assert!(n["workspace"].to_string().contains("new-folder"), "the window is not on the new-folder: {}", n["workspace"]);
    assert!(n["agent"]["history"]["restored"].is_null(), "the first folder's chat is shown in the new-folder: {}", n["agent"]["history"]["restored"]);
    assert_eq!(code, 0, "{out}");
}

#[test]
fn rename_delete_and_clear() {
    let e = env_claude();
    let file = home(&e).join(".claude/projects").join(encode(&e.ws)).join(format!("{OLD}.jsonl"));
    let s = format!(
        "{OPEN_CLAUDE}cmd agent.test.history {{\"do\": \"rename\", \"agent\": \"claude-code\", \"id\": \"{WEEK}\", \"title\": \"My renamed chat\"}}\n\
         cmd agent.test.history {{\"do\": \"delete\", \"agent\": \"claude-code\", \"id\": \"{YESTERDAY}\"}}\n\
         cmd agent.test.history {{\"do\": \"delete\", \"agent\": \"claude-code\", \"id\": \"{OLD}\", \"agentToo\": true}}\n\
         wait 1500\n{SHOW}wait-for 15000 /agent/history/picksOpened == 1\nwait-for 15000 /agent/history/gathering == false\n{}key escape\n\
         cmd agent.test.history {{\"do\": \"clear\"}}\n{SHOW}wait 1500\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run_home(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let labels: Vec<String> = a["agent"]["history"]["pick"].as_array().unwrap().iter().map(|r| r["label"].as_str().unwrap().to_string()).collect();
    assert_eq!(labels, vec!["Fix the parser bug", "My renamed chat"], "{a:#}");
    assert!(file.parent().unwrap().join(format!("{YESTERDAY}.jsonl")).exists(), "remove from list keeps the agent's file");
    assert!(!file.exists(), "delete too: the session file went to the trash");
    assert!(std::fs::read_dir(e.root.join("xdg/Trash/files")).map(|d| d.count()).unwrap_or(0) >= 1, "in the trash, not unlinked");
    // clear: nothing listed any more, the files stay
    let b = state(&e, "b.json");
    assert_eq!(b["agent"]["history"]["pick"], json!([]), "{}", b["agent"]["history"]);
    assert!(file.parent().unwrap().join(format!("{TODAY}.jsonl")).exists());
}

fn env_codex() -> Env {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "codex"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    fake_program::install(FAKE_CODEX, bin.join("codex")).unwrap();
    let ws = e.ws.to_string_lossy().into_owned();
    let script = json!({"log": true, "turns": [[{"text": "First"}], [{"text": "Continued in Codex"}]], "threads": [
        {"id": "019a0000-0000-7000-8000-0000000000aa", "cwd": ws, "name": "Codex old chat", "preview": "old question", "createdAt": 100, "updatedAt": 200, "ephemeral": false,
         "turns": [{"id": "t", "status": "completed", "items": [
            {"type": "userMessage", "id": "u", "content": [{"type": "text", "text": "old codex question"}]},
            {"type": "agentMessage", "id": "m", "text": "old codex answer"}]}]},
        {"id": "019a0000-0000-7000-8000-0000000000bb", "cwd": "/elsewhere", "name": "Not ours", "preview": "x", "createdAt": 1, "updatedAt": 2, "turns": []}
    ]});
    std::fs::write(bin.join("codex.json"), script.to_string()).unwrap();
    e
}

#[test]
fn codex_threads_are_listed_read_and_resumed() {
    let e = env_codex();
    let s = format!(
        "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/codex == \"ready\"\ncmd workbench.action.chat.submit {{\"text\": \"hi\"}}\n{}\
         {SHOW}wait-for 15000 /agent/history/picksOpened == 1\nwait-for 15000 /agent/history/gathering == false\n{}{}wait-for 15000 /agent/history/restored/id == \"019a0000-0000-7000-8000-0000000000aa\"\n{}\
         cmd workbench.action.chat.submit {{\"text\": \"go on\"}}\nwait-for 120000 /agent/conns/0/turns/0/running == false\nwait-for 20000 /agent/conns/0/session == \"019a0000-0000-7000-8000-0000000000aa\"\nwait-for 120000 /agent/conns/0/transcript contains \"Continued in Codex\"\n{}",
        turn_done(0),
        dump(&e, "a.json"),
        pick("Codex old"),
        dump(&e, "b.json"),
        dump(&e, "c.json")
    );
    let (code, out) = run_home(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let labels = a["agent"]["history"]["pick"].to_string();
    assert!(labels.contains("Codex old chat") && !labels.contains("Not ours"), "{labels}");
    let b = state(&e, "b.json");
    assert!(b["agent"]["history"]["restored"]["transcript"].to_string().contains("old codex answer"), "{}", b["agent"]["history"]);
    let c = state(&e, "c.json");
    let t = c["agent"]["conns"][0]["transcript"].to_string();
    assert!(t.contains("old codex question") && t.contains("Continued in Codex"), "{t}");
    let log = spawn_log(&e, "codex.log");
    assert!(log.lines().any(|l| l.contains("\"thread/resume\"") && l.contains("019a0000-0000-7000-8000-0000000000aa")), "{log}");
    assert!(log.lines().any(|l| l.contains("\"thread/list\"")));
}

/// Every status line of a chat names the chat's own agent. A Codex chat,
/// with Claude Code installed too and the default: a new Codex chat (Select Agent) names
/// Codex in its placeholder and pending status; resumed from the history while a Claude
/// chat was on screen, the placeholder names Codex.
#[test]
fn a_resumed_codex_chat_names_codex_everywhere() {
    let e = env_codex();
    let bin = e.root.join("bin");
    fake_program::install(FAKE_CLAUDE, bin.join("claude")).unwrap();
    std::fs::write(bin.join("claude.json"), json!({"turns": [[{"text": "claude here"}]]}).to_string()).unwrap();
    let mut settings: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    settings["ferrum.agent.defaultAgent"] = json!("claude-code");
    // both agents added to Ferrum (an installed agent that is not added is never a choice)
    settings["ferrum.agent.addedAgents"] = json!(["claude-code", "codex"]);
    std::fs::write(e.cfg.join("settings.json"), settings.to_string()).unwrap();
    let s = format!(
        "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/codex == \"ready\"\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\nsettle\n{}\
         cmd workbench.action.chat.selectAgent\nsettle\nclick-at /dropdown/rows/2/rect\nsettle\n{}\
         cmd workbench.action.chat.submit {{\"text\": \"hi\"}}\nwait-for 15000 /chat/pendingStatusSeen contains \"Codex\"\n{}{}\
         cmd workbench.action.chat.selectAgent\nsettle\nclick-at /dropdown/rows/1/rect\nsettle\n\
         {SHOW}wait-for 15000 /agent/history/picksOpened == 1\nwait-for 15000 /agent/history/gathering == false\n{}wait-for 15000 /agent/history/restored/id == \"019a0000-0000-7000-8000-0000000000aa\"\nsettle\n{}",
        dump(&e, "start.json"),
        dump(&e, "new.json"),
        dump(&e, "pending.json"),
        turn_done(0),
        pick("Codex old"),
        dump(&e, "resumed.json"),
    );
    let (code, out) = run_home(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "start.json")["chat"]["agent"], "claude-code");
    let r = state(&e, "resumed.json");
    assert_eq!(r["chat"]["agent"], "codex", "{}", r["chat"]);
    assert!(r["chat"]["composer"]["placeholder"].as_str().unwrap_or("").contains("Message Codex"), "{}", r["chat"]["composer"]);
    let n = state(&e, "new.json");
    assert_eq!(n["chat"]["agent"], "codex", "Select Agent opens a new chat with Codex: {}", n["chat"]);
    assert!(n["chat"]["composer"]["placeholder"].as_str().unwrap_or("").contains("Codex"));
    let pnd = state(&e, "pending.json");
    // every status line the message had (a start can be quicker than a frame)
    let status = pnd["chat"]["pendingStatusSeen"].as_str().unwrap_or("");
    assert!(status.contains("Codex") && !status.contains("Claude"), "{status}");
}

/// A WSL window: Claude Code's store of the DISTRIBUTION (the server's HOME), read by the
/// Ferrum server (`AgentHistory`); picking a chat shows it.
#[test]
fn wsl_reads_the_distributions_store_through_the_server() {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    claude_on_path(&e, json!({"turns": [[{"text": "Resumed reply"}]]}));
    fixture(&e, &e.ws);
    // the folder is trusted as the remote host's folder
    let key = format!("test+Ubuntu:{}", e.ws.display());
    ferrum::trust::record_key_to(&e.cfg.join("workspace-trust.json"), &key, ferrum::trust::identity_full(&e.ws), true, None).unwrap();
    let s = format!("{OPEN_CLAUDE}{SHOW}wait-for 20000 /agent/history/picksOpened == 1\nwait-for 15000 /agent/history/gathering == false\n{}{}wait-for 15000 /agent/history/restored/id == \"{TODAY}\"\n{}", dump(&e, "a.json"), pick("parser"), dump(&e, "b.json"));
    let (code, out) = run_remote(&e, &s, &[&p(&e.ws)], &[]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert!(a["agent"]["history"]["pick"].to_string().contains("Fix the parser bug"), "{}", a["agent"]["history"]);
    assert!(!a.to_string().contains("Another project"));
    assert_eq!(a["agent"]["remote"]["open"], true, "the remote agent host served it: {}", a["agent"]["remote"]);
    let b = state(&e, "b.json");
    assert!(b["agent"]["history"]["restored"]["transcript"].to_string().contains("Answer to fix the parser"));
}

/// Screenshots (run manually: `FERRUM_SHOTS=dir cargo test -p ferrum --test agent_history -- --ignored`).
#[test]
#[ignore]
fn history_screenshots() {
    let dir = PathBuf::from(std::env::var("FERRUM_SHOTS").unwrap_or_else(|_| "/tmp/ferrum-history-shots".into()));
    std::fs::create_dir_all(&dir).unwrap();
    let e = env_claude();
    let s = format!(
        "{OPEN_CLAUDE}{SHOW}wait-for 15000 /agent/history/picksOpened == 1\nwait-for 15000 /agent/history/gathering == false\nwait 300\nshot {}\n{}wait-for 15000 /agent/history/restored/id == \"{TODAY}\"\nwait 500\nshot {}\n",
        dir.join("history-pick.png").display(),
        pick("parser"),
        dir.join("history-resumed-transcript.png").display()
    );
    let script_path = e.root.join("shots.txt");
    std::fs::write(&script_path, s).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--size")
        .arg("1400x860")
        .arg("--script")
        .arg(&script_path)
        .arg(p(&e.ws))
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn")
        .env("HOME", home(&e))
        .env("XDG_DATA_HOME", e.root.join("xdg"))
        .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()));
    let o = cmd.output().unwrap();
    assert!(o.status.success(), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
}

const VAULT_CHAT: &str = "88888888-8888-4888-8888-888888888888";

/// A chat reopened from History holds no
/// record, so a Vault call in it is the agent's claim: the hollow mark and "Reported by the
/// agent", never a check (the store's "completed" is not Ferrum's word).
#[test]
fn a_vault_call_in_a_reopened_chat_is_the_agents_claim() {
    let e = env_claude();
    let d = home(&e).join(".claude/projects").join(encode(&e.ws));
    let f = e.ws.to_string_lossy();
    let input = json!({"connection": "catalogs/catalog/stage", "method": "GET", "path": "/prompts"});
    let mut s = line(json!({"type": "user", "cwd": f, "sessionId": VAULT_CHAT, "timestamp": "2026-11-01T10:00:00.000Z", "message": {"role": "user", "content": "read the prompts"}}));
    s += &line(json!({"type": "assistant", "cwd": f, "sessionId": VAULT_CHAT, "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "tu-v", "name": "mcp__ferrum__fetch", "input": input}]}}));
    s += &line(json!({"type": "user", "cwd": f, "sessionId": VAULT_CHAT, "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "tu-v", "content": "{\"status\":200}"}]}}));
    s += &line(json!({"type": "ai-title", "aiTitle": "Read the vault prompts", "sessionId": VAULT_CHAT}));
    std::fs::write(d.join(format!("{VAULT_CHAT}.jsonl")), s).unwrap();
    let paint = format!("settle\ndump-painted {}\n", e.root.join("p.json").display());
    let script = format!(
        "{OPEN_CLAUDE}{SHOW}wait-for 15000 /agent/history/picksOpened == 1\nwait-for 15000 /agent/history/gathering == false\n{}wait-for 15000 /agent/history/restored/id == \"{VAULT_CHAT}\"\n{paint}{}",
        pick("vault prompts"),
        dump(&e, "a.json")
    );
    let (code, out) = run_home(&e, &script);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let rows: Vec<Value> = a["agent"]["view"]["forge"]["tools"].as_array().cloned().unwrap_or_default();
    assert_eq!(rows.len(), 1, "{}", a["agent"]["view"]["forge"]);
    let t = &rows[0];
    assert_eq!((t["source"].clone(), t["mark"].clone(), t["end"].clone()), (json!("agent"), json!("hollow"), Value::Null), "{t}");
    assert_eq!(t["texts"][0], "Reported by the agent", "{t}");
    // no check, cross or status glyph drawn on the row
    let items: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(e.root.join("p.json")).unwrap()).unwrap();
    let row: Vec<f64> = t["row"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
    let lines = items.iter().filter(|i| i["kind"] == "line" && i["from"][1].as_f64().is_some_and(|y| y >= row[1] && y < row[1] + row[3])).count();
    assert_eq!(lines, 0, "no glyph Ferrum would draw for a result it saw");
}
