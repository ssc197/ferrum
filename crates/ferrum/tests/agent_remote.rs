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

#[path = "agent_attach.rs"]
mod attach_suite;
#[path = "agent_queue.rs"]
mod queue_suite;
#[path = "agent_handoff.rs"]
mod handoff_suite;
#[path = "agent_auto_mode.rs"]
mod auto_mode_suite;
#[path = "agent_ask.rs"]
mod ask_suite;
#[path = "agent_chat.rs"]
mod chat_suite;
#[path = "agent_claude.rs"]
mod claude_suite;
#[path = "agent_slash.rs"]
mod slash_suite;
#[path = "agent_codex.rs"]
mod codex_suite;
#[path = "agent_review.rs"]
mod review_suite;
#[path = "agent_ux.rs"]
mod ux_suite;
#[path = "agent_security.rs"]
mod security_suite;
#[path = "agent_hardening.rs"]
mod hardening_suite;
#[path = "agent_process_containment.rs"]
mod process_containment_suite;
#[path = "agent_follow.rs"]
mod follow_suite;
#[path = "agent_inline.rs"]
mod inline_suite;
#[path = "agent_typing.rs"]
mod typing_suite;
#[path = "agent_energy.rs"]
mod energy_suite;
#[path = "agent_native_energy.rs"]
mod native_energy_suite;
#[path = "agent_vault_env/mod.rs"]
mod agent_vault_env;

// The Vault suites: the hub, its tools, notices and cards with
// the agent on the remote host; requests are made by the editor, never by the server.
#[path = "agent_vault.rs"]
mod vault_suite;
#[path = "agent_vault_notices.rs"]
mod vault_notices_suite;
#[path = "agent_vault_cards.rs"]
mod vault_cards_suite;
#[path = "agent_vault_approvals.rs"]
mod vault_approvals_suite;
#[path = "agent_vault_hostile.rs"]
mod vault_hostile_suite;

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
        std::thread::sleep(Duration::from_millis(20));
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
    assert!(gone_within(pid, 30_000), "the agent is gone after quit");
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
    let gone: Vec<bool> = pids.iter().map(|p| gone_within(*p, 30_000)).collect();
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

/// The scripted scenario for the native Windows build (`scripts/wsl-e2e/remote-agent.txt`
/// with `fixture-agent.sh`), run here through the local server harness: the same script
/// text (only the fixture's folder and the output folder are substituted), the same
/// fixture layout (the fake `claude` in a private directory named by a USER-layer
/// `customAgents` command; no login, no quota).
#[test]
fn the_windows_scenario_passes_through_the_local_server() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let (proj, bin, cfg, out) = (root.join("proj"), root.join("bin"), root.join("cfg"), root.join("out"));
    for d in [&proj, &bin, &cfg, &out, &root.join("home")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(proj.join("a.txt"), "hello\n").unwrap();
    std::fs::write(proj.join("notes.txt"), "notes\n").unwrap();
    std::fs::copy(FAKE_CLAUDE, bin.join("claude")).unwrap();
    // the fixture's files, taken from the fixture script itself (one source)
    let fixture = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/wsl-e2e/fixture-agent.sh")).unwrap();
    let between = |a: &str, b: &str| {
        let i = fixture.find(a).unwrap_or_else(|| panic!("no {a} in the fixture")) + a.len();
        fixture[i..i + fixture[i..].find(b).unwrap()].to_string()
    };
    std::fs::write(bin.join("claude.json"), between("claude.json\" <<'EOF'\n", "\nEOF")).unwrap();
    let settings = between("settings.json\" <<EOF\n", "\nEOF").replace("$D", &root.to_string_lossy());
    assert!(settings.contains("customAgents") && settings.contains("claude-code"), "{settings}");
    std::fs::write(cfg.join("settings.json"), settings).unwrap();
    let script = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/wsl-e2e/remote-agent.txt")).unwrap();
    let script = script.replace("/tmp/ferrum-win-e2e-agent", &root.to_string_lossy()).replace("OUT\\", &format!("{}/", out.display()));
    std::fs::write(root.join("script.txt"), script).unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--script").arg(root.join("script.txt")).arg("--remote").arg("test+direct:Ubuntu").arg(&proj);
    cmd.env("FERRUM_CONFIG_DIR", &cfg)
        .env("FERRUM_STATE_DIR", root.join("state"))
        .env("FERRUM_LOG", "warn")
        .env("FERRUM_TEST_SERVER", server_bin())
        .env("HOME", root.join("home"))
        .env("SHELL", "/bin/sh")
        .env("XDG_DATA_HOME", root.join("xdg"))
        // the fake is NOT on the PATH: only the user setting names it
        .env("PATH", "/usr/bin:/bin");
    let o = common::output(&mut cmd);
    assert_eq!(o.status.code(), Some(0), "{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let st = |n: &str| -> Value { serde_json::from_str(&std::fs::read_to_string(out.join(n)).unwrap_or_default()).unwrap_or(Value::Null) };
    // what the lead checks in the dumps of the Windows run
    let w = st("agent-welcome.json");
    assert!(w["agent"]["welcome"]["rows"].to_string().contains("Ready (WSL: Ubuntu)"), "{}", w["agent"]["welcome"]);
    let c = st("agent-card-write.json");
    let card = &c["agent"]["cards"][0];
    assert!(card["facts"].to_string().contains("a.txt") && card["facts"].to_string().contains("inside the workspace"), "{card}");
    let t1 = st("agent-turn-1.json");
    let tr = transcript(&t1);
    assert!(tr.contains("parent:ferrum-server") && tr.contains("written"), "{tr}");
    assert_eq!(t1["agent"]["cards"][0]["answer"], "Allow Once");
    assert_eq!(t1["agent"]["attribution"]["records"][0]["verdict"], "agent", "{}", t1["agent"]["attribution"]);
    assert_eq!(std::fs::read_to_string(proj.join("a.txt")).unwrap(), "changed by the agent\n", "written inside the host");
    let cc = st("agent-card-command.json");
    assert!(cc["agent"]["cards"].to_string().contains("rm -rf build"), "{}", cc["agent"]["cards"]);
    let t2 = st("agent-turn-2.json");
    assert!(transcript(&t2).contains("not run"), "Enter on the default (Deny): {}", transcript(&t2));
    assert_eq!(t2["agent"]["remote"]["factMisses"], 0);
    let (i0, i1) = (st("agent-idle-0.json"), st("agent-idle-1.json"));
    let n = |v: &Value, ptr: &str| v.pointer(ptr).and_then(Value::as_u64).unwrap_or(u64::MAX);
    assert_eq!((n(&i1, "/wakes") - n(&i0, "/wakes"), n(&i1, "/redraws") - n(&i0, "/redraws")), (0, 0), "idle with a connected agent");
    assert_eq!(n(&i1, "/remote/linkBytes/sent") + n(&i1, "/remote/linkBytes/received"), n(&i0, "/remote/linkBytes/sent") + n(&i0, "/remote/linkBytes/received"), "no byte on the link while idle");
    // after Close Remote Connection: the stalled agent and its detached grandchild are gone
    let stalled = transcript(&st("agent-stalled.json"));
    let pids: Vec<u32> = [("agentpid:", true), ("detached:", false)]
        .iter()
        .map(|(t, last)| {
            let at = if *last { stalled.rfind(t) } else { stalled.find(t) }.unwrap_or_else(|| panic!("no {t} in {stalled}"));
            pid_after(&stalled[at..], t).unwrap()
        })
        .collect();
    let gone: Vec<bool> = pids.iter().map(|p| gone_within(*p, 30_000)).collect();
    assert!(gone.iter().all(|g| *g), "after the remote connection was closed: {gone:?}");
    let log = std::fs::read_to_string(bin.join("claude.log")).unwrap_or_default();
    assert!(log.contains("--setting-sources") && log.contains("--session-id"), "{log}");
}

/// Time from Send to the first text of the reply with the fake agent, local and through the
/// server (a measurement: printed, bounded loosely).
#[test]
fn time_to_first_token_local_and_remote_is_measured() {
    let measure = |remote: bool| -> Vec<f64> {
        (0..5)
            .map(|_| {
                let e = env_claude(json!({"turns": [[{"text": "first"}]]}));
                let s = format!("{OPEN_CLAUDE}{}{SUBMIT}wait-for 15000 /agent/conns/0/transcript contains \"first\"\n{}", dump(&e, "t0.json"), dump(&e, "t1.json"));
                let (code, out) = if remote { run_remote(&e, &s, &[&p(&e.ws)], &[]) } else { run_local(&e, &s, &[&p(&e.ws)]) };
                assert_eq!(code, 0, "{out}");
                let t = |n: &str| std::fs::metadata(e.root.join(n)).unwrap().modified().unwrap();
                t("t1.json").duration_since(t("t0.json")).unwrap().as_secs_f64() * 1000.0
            })
            .collect()
    };
    let med = |mut v: Vec<f64>| {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        v[v.len() / 2]
    };
    let (l, r) = (med(measure(false)), med(measure(true)));
    eprintln!("time from Send to the first text (fake claude, median of 5): local {l:.1} ms, through the server {r:.1} ms (overhead {:.1} ms)", r - l);
    assert!(r < l + 1500.0, "the remote start took {r:.0} ms against {l:.0} ms locally");
}

/// The bridges' file reads and the policy's facts for a folder on a remote host, against
/// a real server: never outside the folder (also through a link), never a sensitive path,
/// and the UI-thread probe never asks the link (a path it does not have is refused and
/// fetched in the background).
#[test]
fn the_remote_file_view_and_path_facts_follow_the_policy() {
    use ferrum::agent::remote::{RemoteAgents, RemoteFs, RemoteView, to_remote};
    use ferrum_agent::bridge::paths::{FileView, NotRead};
    use ferrum_agent::policy::{FsProbe, PathRules, Policy, PolicyConfig, Verdict};
    use std::path::{Path, PathBuf};
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let (ws, home) = (root.join("ws"), root.join("home"));
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::write(ws.join("src/a.rs"), "fn a() {}\n").unwrap();
    std::fs::write(ws.join(".env"), "TOKEN=secret\n").unwrap();
    std::fs::write(root.join("outside.txt"), "outside\n").unwrap();
    std::fs::write(home.join(".ssh/id_rsa"), "key\n").unwrap();
    std::os::unix::fs::symlink(root.join("outside.txt"), ws.join("link.txt")).unwrap();
    std::os::unix::fs::symlink(&home, ws.join("homelink")).unwrap();
    let wakes = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let w2 = wakes.clone();
    let waker: std::sync::Arc<dyn Fn() + Send + Sync> = std::sync::Arc::new(move || {
        w2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    });
    let spec = ferrum_remote::SpawnSpec::direct(server_bin()).with_env("HOME", &home).with_env("SHELL", "/bin/sh").with_env("XDG_DATA_HOME", root.join("xdg"));
    let conn = ferrum_remote::Connection::spawn(spec, waker.clone()).unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    while !conn.is_connected() {
        assert!(Instant::now() < end, "the server did not answer");
        std::thread::yield_now();
    }
    let host = ferrum_remote::RemoteAgentHost::open(&conn, &to_remote(&ws).unwrap(), true);
    let agents = RemoteAgents::new(host, 1, "WSL: Test".into(), Some(home.clone()), waker);
    let cfg = PolicyConfig { trusted: true, roots: vec![ws.clone()], home: Some(home.clone()), rules: PathRules::Posix, ..Default::default() };
    let view = RemoteView { agents: agents.clone(), cfg: cfg.clone() };
    let roots = [ws.clone()];
    let read = |p: &Path| view.read(&roots, p, 1 << 20);
    assert_eq!(read(&ws.join("src/a.rs")).unwrap(), "fn a() {}\n");
    // outside the folder: directly, through `..`, through a link inside the folder
    assert!(matches!(read(&root.join("outside.txt")), Err(NotRead::Refused(_))), "{:?}", read(&root.join("outside.txt")));
    assert!(read(&PathBuf::from(format!("{}/../outside.txt", ws.display()))).is_err());
    assert!(matches!(read(&ws.join("link.txt")), Err(NotRead::Refused(_))), "a link out of the folder: {:?}", read(&ws.join("link.txt")));
    assert!(read(&ws.join("homelink/.ssh/id_rsa")).is_err(), "a credential store through a link");
    assert!(read(&home.join(".ssh/id_rsa")).is_err());
    // a sensitive path inside the folder is not read without the user
    assert!(matches!(read(&ws.join(".env")), Err(NotRead::Refused(why)) if why.contains("sensitive")), "{:?}", read(&ws.join(".env")));
    assert!(matches!(read(&ws.join("nope.rs")), Err(NotRead::Missing)));
    // the real directory of a link (Claude's "add directory" suggestion): resolved by the host
    assert_eq!(view.real_dir(&ws.join("homelink")), Some(home.clone()));
    assert_eq!(view.real_dir(&ws.join("src")), Some(ws.join("src")));
    assert_eq!(view.real_dir(&ws.join("src/a.rs")), None, "a file is not a directory");
    assert_eq!(view.rules(), PathRules::Posix);
    // The UI thread's probe: answers from the facts, never asks the link itself.
    let ui = RemoteFs { agents: agents.clone(), blocking: false };
    let policy = Policy::new(cfg);
    let fresh = ws.join("src/never-asked.rs");
    assert!(policy.resolve(&ui, &fresh).is_err_and(|e| e.contains("has not reported")), "refused, not fetched on this thread");
    assert_eq!(agents.facts.misses.load(std::sync::atomic::Ordering::SeqCst), 1);
    // ... the background fetch brings it (and wakes the UI)
    let end = Instant::now() + Duration::from_secs(20);
    while agents.facts.get(&fresh).is_none() {
        assert!(Instant::now() < end, "the fact was not fetched");
        std::thread::yield_now();
    }
    assert!(wakes.load(std::sync::atomic::Ordering::SeqCst) >= 1);
    let f = policy.resolve(&ui, &fresh).unwrap();
    assert!(!f.exists && f.root.as_ref().is_some_and(|r| r.1 == "src/never-asked.rs"), "{f:?}");
    // facts the reader thread fetched: the policy's verdicts are the local policy's
    agents.fetch(&[ws.join("link.txt"), ws.join(".env"), ws.join("src/a.rs"), root.join("outside.txt")]);
    assert!(matches!(policy.check_write(&ui, &ws.join("link.txt"), 1).0, Verdict::Deny(why) if why.contains("outside")), "a write through a link out of the folder");
    assert!(matches!(policy.check_read(&ui, &ws.join(".env")).0, Verdict::Ask { dangerous: true, .. }));
    assert!(policy.check_read(&ui, &ws.join("src/a.rs")).0.is_allow());
    assert!(!policy.may_show(&ui, &root.join("outside.txt")));
    assert!(ui.disk_stamp(&ws.join("src/a.rs")).is_some_and(|s| s.0 == 10));
    drop((view, agents));
    conn.shutdown();
}

#[test]
fn the_vault_suites_run_through_the_server() {
    assert!(agent_env::remote());
    // a folder of the host is keyed by the host's label, as the window keys it
    assert_eq!(agent_vault_env::window_key("/w"), format!("{}:/w", agent_vault_env::remote_label()));
    assert!(ferrum_vault::model::folder_key_ok(&agent_vault_env::window_key("/w")));
}

/// While a vault request is in flight in a remote window, no `ferrum-server` of the test
/// holds a key in its memory or on the host's disk, and the engine runs in the client only.
#[cfg(target_os = "linux")]
#[test]
fn the_server_never_holds_a_key() {
    agent_vault_env::check_the_server_never_holds_a_key(&[]);
}

/// `ferrum-server` has no vault code: `cargo tree` finds no path from it to
/// `ferrum-vault` for any target (and does find one from the editor, so the command itself works).
#[test]
fn the_server_does_not_link_the_vault() {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let tree = |pkg: &str| std::process::Command::new(&cargo).args(["tree", "--offline", "--target", "all", "-p", pkg, "-i", "ferrum-vault"]).current_dir(env!("CARGO_MANIFEST_DIR")).output().expect("cargo tree");
    let editor = tree("ferrum");
    assert!(editor.status.success(), "{}", String::from_utf8_lossy(&editor.stderr));
    let server = tree("ferrum-server");
    assert!(!server.status.success(), "ferrum-server links ferrum-vault: {}", String::from_utf8_lossy(&server.stdout));
    assert!(String::from_utf8_lossy(&server.stderr).contains("did not match any packages"), "{}", String::from_utf8_lossy(&server.stderr));
}

// ---------------------------------------------------------------- snapshot slots on the host

/// A server that keeps a copy of what the window sent to it, one file per connection
/// (`<n>.bin` in the returned folder); the server is the wrapper's own process (`exec`).
fn recorder(e: &Env) -> (std::path::PathBuf, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let log = e.root.join("to-server");
    std::fs::create_dir_all(&log).unwrap();
    let w = e.root.join("record-server");
    let (d, fifo) = (log.display(), e.root.join("to-server-fifo").display().to_string());
    std::fs::write(&w, format!("#!/bin/sh\nn=$(ls '{d}' | wc -l)\nrm -f '{fifo}'$n\nmkfifo '{fifo}'$n\nexec 3<&0\ntee '{d}/'$n.bin <&3 >'{fifo}'$n 3<&- &\nexec 3<&-\nexec '{}' \"$@\" <'{fifo}'$n\n", server_bin().display())).unwrap();
    std::fs::set_permissions(&w, std::fs::Permissions::from_mode(0o755)).unwrap();
    (w, log)
}

/// One recorded `AgentSnapshot`: (slot, compare, forget).
type Snapshot = (u32, Option<u32>, Vec<u32>);

/// Every `AgentSnapshot` of each recorded connection: (slot, compare, forget). Every byte must
/// decode (only an incomplete last frame is tolerated).
fn recorded_snapshots(log: &std::path::Path) -> Vec<Vec<Snapshot>> {
    use ferrum_remote_proto::Msg;
    use ferrum_remote_proto::frame::{FrameDecoder, KIND_DATA, Reassembler, find_preamble};
    let mut files: Vec<(usize, std::path::PathBuf)> =
        std::fs::read_dir(log).unwrap().flatten().filter_map(|d| Some((d.file_name().to_str()?.strip_suffix(".bin")?.parse().ok()?, d.path()))).collect();
    files.sort();
    files
        .into_iter()
        .map(|(n, f)| {
            let bytes = std::fs::read(&f).unwrap();
            let Some(Ok(start)) = find_preamble(&bytes) else { panic!("connection {n}: no preamble") };
            let (mut d, mut r, mut out) = (FrameDecoder::default(), Reassembler::default(), Vec::new());
            d.push(&bytes[start..]);
            while let Some(f) = d.next_frame().unwrap_or_else(|e| panic!("connection {n}: {e}")) {
                if f.header.kind != KIND_DATA {
                    continue;
                }
                if let Some(m) = r.push(f.header.chan, f.header.flags, &f.payload).unwrap_or_else(|e| panic!("connection {n}: {e}")) {
                    match Msg::decode(&m) {
                        Msg::AgentSnapshot(s) => out.push((s.slot, s.compare, s.forget.clone())),
                        m @ (Msg::Invalid { .. } | Msg::Unknown { .. }) => panic!("connection {n}: {m:?}"),
                        _ => {}
                    }
                }
            }
            out
        })
        .collect()
}

/// The slots of a connection the server still holds after its messages (taken, not forgotten).
fn live_slots(snaps: &[Snapshot]) -> Vec<u32> {
    let mut live = std::collections::BTreeSet::new();
    for (slot, _, forget) in snaps {
        for f in forget {
            live.remove(f);
        }
        live.insert(*slot);
    }
    live.into_iter().collect()
}

/// Chat turns whose after-snapshots no message uses leave nothing behind on the
/// host: each is released with the next snapshot message (only the last one is held).
#[test]
fn chat_turns_leave_no_snapshot_behind_on_the_host() {
    let n = 5;
    let turns: Vec<Value> = (0..n).map(|i| json!([{"text": format!("t{i}")}])).collect();
    let e = env(true, "claude", json!(turns));
    let (w, log) = recorder(&e);
    let mut s = OPEN.to_string();
    for i in 0..n {
        // the after-snapshot is taken on its own (the grace period passes, no message waits)
        s.push_str(&format!("{SUBMIT}{}wait 3800\nsettle\n", turn_done(i)));
    }
    let (code, out) = run_remote(&e, &s, &[&p(&e.ws)], &[("FERRUM_TEST_SERVER", w.to_str().unwrap())]);
    assert_eq!(code, 0, "{out}");
    let snaps = recorded_snapshots(&log);
    assert_eq!(snaps.len(), 1);
    let afters = snaps[0].iter().filter(|x| x.1.is_some()).count();
    assert_eq!(afters, n, "each turn compared: {:?}", snaps[0]);
    let live = live_slots(&snaps[0]);
    assert!(live.len() <= 1, "slots left on the host: {live:?} ({:?})", snaps[0]);
}

/// A subagent in the background of an agent on the remote host: its start, its late calls and
/// text and its end reach the window's state after the turn that started it.
#[test]
fn a_background_subagent_on_the_remote_host_is_followed_to_its_end() {
    let turn = json!([
        {"agent_launch": {"id": "task1", "description": "Explore the parser"}},
        {"task_started": {"task": "a1", "tool_use": "task1", "background": true}},
        {"async_launched": {"id": "task1", "task": "a1"}},
        {"later": {"after_ms": 400, "steps": [
            {"sub_tool": {"parent": "task1", "task": "a1", "id": "late1", "name": "Grep", "input": {"pattern": "parse_line"}, "result": "src/parser.rs"}},
            {"sub_text": {"parent": "task1", "task": "a1", "text": "Found it."}},
            {"task_end": {"task": "a1", "tool_use": "task1", "status": "completed"}}
        ]}},
        {"text": "Started it"}
    ]);
    let e = env_claude(json!({"turns": [turn]}));
    let done = "wait-for 30000 /agent/conns/0/subagents/task1/state == \"done\"\n";
    let s = format!("{OPEN_CLAUDE}{SUBMIT}{}{done}{}", turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["agent"]["remote"]["host"], "WSL: Ubuntu");
    let conn = &a["agent"]["conns"][0];
    let run = &conn["subagents"]["task1"];
    assert_eq!((&run["state"], &run["background"], &run["taskId"], &run["steps"], &run["answerLen"]), (&json!("done"), &json!(true), &json!("a1"), &json!(["late1"]), &json!(9)), "{run}");
    assert_eq!(conn["turns"].as_array().map(Vec::len), Some(1), "the late lines were no turn: {}", conn["turns"]);
    let tr = transcript(&a);
    assert!(tr.contains("Started it") && !tr.contains("late1"), "{tr}");
    assert!(!conn.to_string().contains("Async agent launched"), "the launch text is never shown: {conn}");
}
