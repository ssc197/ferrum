//! Agents in a window on a remote host (a WSL distribution), end to end on Linux: the real
//! `ferrum` binary in scripted headless mode with `--remote test+direct:Ubuntu <folder>`,
//! whose connection starts `ferrum-server` directly as a child process (every remote code
//! path but `wsl.exe`). The agent process (`fake_claude`, `fake-codex`, the fake ACP agent)
//! is resolved, started, supervised and relayed by the SERVER; the bridges, the ACP client
//! and the UI run in the client.
//!
//! Two parts:
//! * the native suites, compiled into this binary as modules: `agent_env::run` sees that it
//!   runs inside `agent_remote` and opens every folder on the remote host, so the SAME
//!   scenarios (chat, permission cards, cancel, the gate before every spawn, Review, the
//!   `..` write, process cleanup after trust revocation / folder switch / quit / a client
//!   crash, the first-run welcome and sign-in, typing under a flood, idle energy) run through
//!   the server;
//! * the tests below, which are about the remote host itself.
#![cfg(unix)]
// The native suites are crate roots of their own AND modules here: each names the shared
// helper by path.
#![allow(clippy::duplicate_mod)]

#[path = "agent_env/mod.rs"]
mod agent_env;

#[path = "agent_chat.rs"]
mod chat_suite;
#[path = "agent_claude.rs"]
mod claude_suite;
#[path = "agent_codex.rs"]
mod codex_suite;
#[path = "agent_review.rs"]
mod review_suite;

use agent_env::*;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");
const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"go\"}\n";
const OPEN_CLAUDE: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n";

/// The fake `claude` in a private directory of the remote user's PATH.
fn claude_on_path(e: &Env, script: Value) {
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(FAKE_CLAUDE, bin.join("claude")).unwrap();
    std::fs::write(bin.join("claude.json"), script.to_string().replace("$ROOT", &e.ws.to_string_lossy())).unwrap();
}

fn env_claude(script: Value) -> Env {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    claude_on_path(&e, script);
    e
}

fn transcript(st: &Value) -> String {
    st["agent"]["conns"][0]["transcript"].to_string()
}

fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z ") && !s.contains(") X "))
}

fn gone_within(pid: u32, ms: u64) -> bool {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        if !alive(pid) {
            return true;
        }
        std::thread::yield_now();
    }
    !alive(pid)
}

fn pid_after(text: &str, tag: &str) -> Option<u32> {
    let i = text.find(tag)? + tag.len();
    text[i..].chars().take_while(char::is_ascii_digit).collect::<String>().parse().ok()
}

#[test]
fn this_binary_runs_the_suites_on_the_remote_host() {
    assert!(remote(), "agent_env must see that it runs inside agent_remote");
}

/// What runs where: the agent is a child of the server's reaper, in the folder, with the
/// remote user's environment; the client names the host everywhere.
#[test]
fn the_agent_runs_inside_the_remote_host_and_the_window_says_so() {
    let e = env_claude(json!({"turns": [[{"parent": true}, {"pwd": true}, {"pid": true}, {"text": "Hello from the distribution"}]]}));
    let s = format!("{OPEN_CLAUDE}{}{SUBMIT}{}{}", dump(&e, "w.json"), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let w = state(&e, "w.json");
    // the welcome's rows name the host the agents were looked for on
    let rows = w["agent"]["welcome"]["rows"].to_string();
    assert!(rows.contains("Ready (WSL: Ubuntu)"), "{rows}");
    assert_eq!(w["agent"]["remote"]["host"], "WSL: Ubuntu");
    assert!(w["agent"]["avail"]["claude-code"].to_string().contains(&e.root.join("bin/claude").to_string_lossy().into_owned()), "the server's resolution: {}", w["agent"]["avail"]);
    let a = state(&e, "a.json");
    let tr = transcript(&a);
    assert!(tr.contains("Hello from the distribution"), "{tr}");
    assert!(tr.contains("parent:ferrum-server"), "started by the server's reaper, not by the editor: {tr}");
    assert!(tr.contains(&format!("cwd:{}", e.ws.display())), "{tr}");
    assert!(!a["agent"].to_string().contains("not available in a WSL window"), "the old text is gone");
    assert!(a["agent"]["unavailable"].is_null(), "{}", a["agent"]["unavailable"]);
    // the launch carried the limits, built by the client-side bridge
    let log = std::fs::read_to_string(e.root.join("bin/claude.log")).unwrap_or_default();
    assert!(log.contains("--setting-sources") && log.contains("--strict-mcp-config") && log.contains("disableAllHooks"), "{log}");
    // the UI thread never found a path it needed missing
    assert_eq!(a["agent"]["remote"]["factMisses"], 0, "{}", a["agent"]["remote"]);
    // nothing of the agent survives the window
    let pid = pid_after(&tr, "agentpid:").expect("pid");
    assert!(gone_within(pid, 3000), "the agent is gone after quit");
}

/// A server without the agent service (an older build): the chat says so, plainly, and
/// nothing is probed or started.
#[test]
fn a_server_without_the_agent_service_is_named_as_the_reason() {
    let e = env_claude(json!({"turns": [[{"text": "never"}]]}));
    let s = format!("cmd workbench.action.chat.open\nwait 800\n{SUBMIT}wait 500\n{}", dump(&e, "a.json"));
    let (code, out) = run_remote(&e, &s, &[&p(&e.ws)], &[("FERRUM_SERVER_WITHOUT_CAPS", "agents")]);
    assert_eq!(code, 0, "{out}");
    let a = &state(&e, "a.json")["agent"];
    assert_eq!(a["remote"]["unavailableKind"], "remoteTooOld", "{}", a["remote"]);
    let why = a["unavailable"].as_str().unwrap_or("");
    assert!(why.contains("too old") || why.contains("older build"), "{why}");
    assert!(why.contains("WSL: Ubuntu") && why.contains("Reconnect"), "{why}");
    assert_eq!(a["detectRuns"], 0, "{a}");
    assert_eq!(a["conns"].as_array().map(Vec::len), Some(0));
    assert!(!e.root.join("bin/claude.log").exists(), "nothing ran");
}

/// The link drops (the server is killed): the agent processes die with the server (the
/// reaper's parent-death signal), the chat says the host is not connected.
#[test]
fn a_dropped_link_takes_the_agents_along_and_the_chat_says_why() {
    let e = env_claude(json!({"turns": [[{"pid": true}, {"spawn_detached": true}, {"hang": true}]]}));
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}wait-for 15000 /agent/conns/0/transcript contains \"detached\"\n{}cmd workbench.test.remote.kill\nwait-for 15000 /remote/state == \"disconnected\"\nwait 500\n{}",
        dump(&e, "b.json"),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let tr = transcript(&state(&e, "b.json"));
    let pids: Vec<u32> = ["agentpid:", "detached:"].iter().map(|t| pid_after(&tr, t).unwrap_or_else(|| panic!("no {t} in {tr}"))).collect();
    let gone: Vec<bool> = pids.iter().map(|p| gone_within(*p, 3000)).collect();
    assert!(gone.iter().all(|g| *g), "the stalled agent / its detached grandchild after the link dropped: {gone:?}");
    let a = &state(&e, "a.json")["agent"];
    assert_eq!(a["remote"]["unavailableKind"], "remoteOffline", "{}", a["remote"]);
    assert_eq!(a["conns"].as_array().map(Vec::len), Some(0), "the connections went with the link");
}

/// No probe, no scan and no spawn for a remote folder that is not trusted.
#[test]
fn an_untrusted_remote_folder_runs_nothing_on_the_host() {
    let e = env_with(false, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    claude_on_path(&e, json!({"turns": [[{"text": "never"}]]}));
    let s = format!("cmd workbench.action.chat.open\nwait 1000\n{SUBMIT}wait 500\n{}", dump(&e, "a.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let a = &state(&e, "a.json")["agent"];
    assert_eq!(a["remote"]["unavailableKind"], "restricted", "{}", a["remote"]);
    assert_eq!(a["remote"]["open"], false, "no agent channel for an untrusted folder");
    assert_eq!(a["detectRuns"], 0);
    assert!(!e.root.join("bin/claude.log").exists(), "the fake logs every invocation: nothing ran");
}

/// An idle remote window with a connected agent: no wake, no redraw, no byte on the link,
/// no context switch of the server.
#[test]
fn an_idle_remote_agent_costs_nothing_on_either_side() {
    let e = env_claude(json!({"turns": [[{"text": "done"}]]}));
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}{}wait-for 15000 /agent/conns/0/turns/0/scanned == true\nwait 1500\n{}wait 4000\n{}",
        turn_done(0),
        dump(&e, "i0.json"),
        dump(&e, "i1.json")
    );
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "i0.json"), state(&e, "i1.json"));
    let n = |v: &Value, ptr: &str| v.pointer(ptr).and_then(Value::as_u64).unwrap_or_else(|| panic!("no {ptr} in {}", v["remote"]));
    let wakes = n(&b, "/wakes") - n(&a, "/wakes");
    let redraws = n(&b, "/redraws") - n(&a, "/redraws");
    let link = (n(&b, "/remote/linkBytes/sent") + n(&b, "/remote/linkBytes/received")) - (n(&a, "/remote/linkBytes/sent") + n(&a, "/remote/linkBytes/received"));
    let server = n(&b, "/remote/serverCtxt") - n(&a, "/remote/serverCtxt");
    eprintln!("idle remote agent, 4 s: {wakes} wakes, {redraws} redraws, {link} bytes on the link, {server} server context switches");
    assert_eq!((wakes, redraws, link), (0, 0, 0), "client side");
    assert!(server <= 2, "the server woke up {server} times");
}
