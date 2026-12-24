//! Terminal agents in a remote window: the real program is resolved and started ON THE HOST by
//! its Ferrum server, under the server's own checks (the program shown, the environment, the
//! folder's gate); the approval is kept per host; a server without the capability
//! `terminal-agents` is told nothing and the chat says to reconnect.
//!
//! The host is the test-direct host of `tests/remote.rs` (`--remote test+direct:<name>`: the
//! server binary started as a child, on this machine). Every program is the fake terminal agent;
//! nothing here starts a real agent. What the window sent to the server is read from a copy of
//! the byte stream (a recording wrapper as `FERRUM_TEST_SERVER`), decoded with the protocol's own
//! frame decoder.
#![cfg(target_os = "linux")]

mod term_env;

use ferrum_remote_proto::Msg;
use ferrum_remote_proto::frame::{FrameDecoder, KIND_DATA, Reassembler, find_preamble};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;
use term_env::*;

const TITLE: &str = "Start Fake CLI (terminal agent) in this folder?";
/// Why a start was withdrawn (`termchat::WITHDRAWN_TEXT`).
const WITHDRAWN: &str = "Not started: the folder or the agents of this window changed.";
const RECONNECT: &str = "Reconnect to update the Ferrum server to use terminal agents here.";
const GATE_START: &str = "wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\nadvance 500\nclick-at /modal/rects/0\nsettle\n";
const READY: &str = "raw\nprint fake-ready\\n\n";
const WAIT_READY: &str = "wait-for 20000 /chat/terminal/screen contains \"fake-ready\"\nsettle\n";

/// The server binary (built when missing, as `tests/remote.rs` does).
fn server_bin() -> PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let p = PathBuf::from(env!("CARGO_BIN_EXE_ferrum")).with_file_name("ferrum-server");
        if !p.is_file() {
            let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
            let st = Command::new(cargo).args(["build", "-p", "ferrum-server"]).status().expect("cargo build -p ferrum-server");
            assert!(st.success(), "building ferrum-server failed");
        }
        assert!(p.is_file(), "no server binary at {}", p.display());
        p
    })
    .clone()
}

/// The folder `dir` is trusted on host `name` (`test+<name>:<dir>`).
fn trust_on(e: &Env, name: &str, dir: &Path) {
    let key = format!("test+{name}:{}", dir.display());
    ferrum::trust::record_key_to(&e.cfg.join("workspace-trust.json"), &key, ferrum::trust::identity_full(dir), true, None).unwrap();
}

/// A wrapper that is the server and keeps a copy of everything the window sent to it: one file
/// per connection (`<n>.bin` in the returned folder; a reconnect starts the wrapper again).
/// Returns (the wrapper, the copies' folder). changed (a file per connection)
fn recorder(e: &Env) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let log = e.dir.path().join("to-server");
    std::fs::create_dir_all(&log).unwrap();
    let w = e.dir.path().join("record-server");
    let (d, fifo) = (log.display(), e.dir.path().join("to-server-fifo").display().to_string());
    // the server is the wrapper's own process (`exec`): `workbench.test.remote.kill` kills it
    std::fs::write(&w, format!("#!/bin/sh\nn=$(ls '{d}' | wc -l)\nrm -f '{fifo}'$n\nmkfifo '{fifo}'$n\nexec 3<&0\ntee '{d}/'$n.bin <&3 >'{fifo}'$n 3<&- &\nexec 3<&-\nexec '{}' \"$@\" <'{fifo}'$n\n", server_bin().display())).unwrap();
    std::fs::set_permissions(&w, std::fs::Permissions::from_mode(0o755)).unwrap();
    (w, log)
}

/// The messages of each recorded connection, in order, with the channel each came on. Every
/// byte must decode: a stream without the preamble, a bad frame, a bad
/// message or an unknown one fails the test; only an incomplete last frame (the copy was cut
/// when the window ended) is tolerated.
fn recorded_sessions(log: &Path) -> Vec<Vec<(u32, Msg)>> {
    let mut files: Vec<(usize, PathBuf)> = std::fs::read_dir(log)
        .unwrap()
        .flatten()
        .filter_map(|d| Some((d.file_name().to_str()?.strip_suffix(".bin")?.parse().ok()?, d.path())))
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|(n, f)| {
            let bytes = std::fs::read(&f).unwrap();
            let start = match find_preamble(&bytes) {
                Some(Ok(o)) => o,
                other => panic!("connection {n}: no preamble ({other:?}, {} bytes)", bytes.len()),
            };
            let (mut d, mut r, mut out) = (FrameDecoder::default(), Reassembler::default(), Vec::new());
            d.push(&bytes[start..]);
            // (Ok(None): the end, or an incomplete last frame)
            while let Some(f) = d.next_frame().unwrap_or_else(|e| panic!("connection {n}: a frame does not decode: {e}")) {
                if f.header.kind != KIND_DATA {
                    continue;
                }
                if let Some(m) = r.push(f.header.chan, f.header.flags, &f.payload).unwrap_or_else(|e| panic!("connection {n}: {e}")) {
                    let m = Msg::decode(&m);
                    assert!(!matches!(m, Msg::Invalid { .. } | Msg::Unknown { .. }), "connection {n}: a message does not decode: {m:?}");
                    out.push((f.header.chan, m));
                }
            }
            out
        })
        .collect()
}

/// The messages of every recorded connection, in order. changed
fn recorded(log: &Path) -> Vec<Msg> {
    let s = recorded_sessions(log);
    assert!(!s.is_empty(), "nothing was recorded");
    s.into_iter().flatten().map(|(_, m)| m).collect()
}

/// What of a terminal agent reached the server: (OpenTerminal with an agent field,
/// AgentResolve of a terminal agent, TermVisibility 3 / 4, AgentSnapshot).
fn agent_traffic(msgs: &[Msg]) -> (usize, usize, usize, usize) {
    let mut n = (0, 0, 0, 0);
    for m in msgs {
        match m {
            Msg::OpenTerminal(o) if o.agent_host != 0 || o.expect.is_some() || o.gate.is_some() || o.notify || !o.expect_launch.0.is_empty() => n.0 += 1,
            Msg::AgentResolve(q) if q.program.terminal => n.1 += 1,
            Msg::TermVisibility(v) if v.v >= 3 => n.2 += 1,
            Msg::AgentSnapshot(_) => n.3 += 1,
            _ => {}
        }
    }
    n
}

/// The editor on `folder` on host `name` (`--remote test+direct:<name>`), with the cleared
/// environment of `term_env::run_raw`; the script waits for the connection first. Returns the
/// dump and what the editor and the server printed.
fn run_on(e: &Env, folder: &Path, host: &str, script: &str, extra: &[(&str, &str)]) -> (Value, String) {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dump = e.dir.path().join(format!("dump-{n}.json"));
    let sp = e.dir.path().join(format!("script-{n}.txt"));
    std::fs::write(&sp, format!("wait-for 30000 /remote/state == \"connected\"\nwait-for 20000 /workspace != null\nsettle\n{script}dump-state {}\n", dump.display())).unwrap();
    let server = server_bin();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--script").arg(&sp).arg("--remote").arg(format!("test+direct:{host}")).arg(folder);
    cmd.env_clear()
        .env("PATH", test_path(e))
        .env("HOME", &e.home)
        .env("LANG", "C.UTF-8")
        .env("SHELL", "/bin/sh")
        .env("XDG_CONFIG_HOME", e.dir.path().join("xdg-config"))
        .env("XDG_DATA_HOME", e.dir.path().join("xdg"))
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", &e.state)
        .env("FERRUM_SCRATCH_DIR", &e.scratch)
        .env("FERRUM_LOG", "warn")
        .env("FERRUM_TEST_SERVER", &server);
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let out = term_env::common::output(&mut cmd);
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{text}");
    let st = serde_json::from_str(&std::fs::read_to_string(&dump).unwrap_or_else(|err| panic!("no dump ({err}): {text}"))).expect("the dump is JSON");
    (st, text)
}

/// [`run_on`] on the world's folder on host "Ubuntu" (trusted there).
fn run_remote(e: &Env, script: &str, extra: &[(&str, &str)]) -> (Value, String) {
    trust_on(e, "Ubuntu", &e.ws);
    run_on(e, &e.ws, "Ubuntu", script, extra)
}

fn resolved() -> &'static str {
    "wait-for 30000 /agent/terminal/agents/0/state != \"checking\"\n"
}

fn pick() -> &'static str {
    "cmd agent.test.welcome {\"do\": \"pick\", \"agent\": \"term:fake\"}\n"
}

/// Read the first-run dialog's list to its end with the wheel, then click Start after its guard.
fn read_and_start() -> String {
    format!("advance 500\n{}advance 500\nclick-at /modal/rects/0\nsettle\n", "scroll-at /modal/summary/listRect 20\nsettle\n".repeat(3))
}

/// The chat view, the default fake picked, its first-run dialog up.
fn open_dialog() -> String {
    format!("cmd workbench.action.chat.open\n{}{}wait-for 30000 /modal/message == \"{TITLE}\"\nsettle\n", resolved(), pick())
}

/// The whole first start up to the chat's `state`.
fn start_until(state: &str) -> String {
    format!("{}{}{GATE_START}wait-for 60000 /agent/terminal/chats/0/state == \"{state}\"\nsettle\n", open_dialog(), read_and_start())
}

fn rows(st: &Value) -> Vec<String> {
    st["modal"]["summary"]["details"].as_array().map(|a| a.iter().filter_map(|r| r["text"].as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn set_script(e: &Env, text: &str) {
    std::fs::write(&e.fake_script, text).unwrap();
}

fn banner(st: &Value) -> String {
    st["chat"]["terminal"]["banner"]["text"].as_str().unwrap_or_default().to_string()
}

/// The fake is a bare name found on a `PATH`: `fakeagent` in `dir`, a link to the fake.
fn fake_named_in(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let p = dir.join("fakeagent");
    std::os::unix::fs::symlink(FAKE_TERM, &p).unwrap();
    p
}

/// The host's login `PATH` (the server's login profile in the world's home): `dir` first.
fn host_path_first(e: &Env, dir: &Path) {
    std::fs::write(e.home.join(".profile"), format!("PATH={}:/usr/bin:/bin\nexport PATH\n", dir.display())).unwrap();
}

// ---------------------------------------------------------------- the start on the host

#[test]
fn a_terminal_agent_runs_on_the_host_in_the_hosts_folder() {
    let e = env();
    let (cwd, pid) = (e.dir.path().join("cwd"), e.dir.path().join("pid"));
    set_script(&e, &format!("cwd-to {}\npid-to {}\n{READY}read-key\n", cwd.display(), pid.display()));
    let (w, log) = recorder(&e);
    let (st, _) = run_remote(&e, &format!("{}{WAIT_READY}", start_until("running")), &[("FERRUM_TEST_SERVER", w.to_str().unwrap())]);
    let c = chat(&st, 0);
    assert_eq!(c["remote"], true, "{c}");
    assert_eq!(c["host"], "test+Ubuntu", "{c}");
    assert_eq!(wait_file(&cwd).unwrap().trim(), e.ws.to_string_lossy(), "the host's folder");
    // the pid the server reported is the program's
    let p: u64 = wait_file(&pid).unwrap().trim().parse().unwrap();
    assert_eq!(c["pid"], json!(p), "{c}");
    // the host's program, in the list too
    assert_eq!(st["agent"]["terminal"]["agents"][0]["program"], FAKE_TERM, "{}", st["agent"]["terminal"]["agents"]);
    let msgs = recorded(&log);
    let (opens, resolves, _, snapshots) = agent_traffic(&msgs);
    assert_eq!(opens, 1, "one terminal agent opened on the server");
    assert!(resolves >= 2, "the list's and the start's resolutions are the host's: {resolves}");
    assert!(snapshots >= 1, "the folder's snapshot is the host's");
    let open = msgs.iter().find_map(|m| if let Msg::OpenTerminal(o) = m { Some(o) } else { None }).unwrap();
    assert_eq!(open.cwd.as_ref().map(|c| String::from_utf8_lossy(c.as_bytes()).into_owned()), Some(e.ws.to_string_lossy().into_owned()));
    assert!(open.gate.is_some() && open.expect.is_some() && open.notify, "the start carries the gate and the program shown");
    // (on a host) the snapshot was asked for before the terminal was opened
    let at = |f: &dyn Fn(&Msg) -> bool| msgs.iter().position(f).unwrap();
    assert!(at(&|m| matches!(m, Msg::AgentSnapshot(_))) < at(&|m| matches!(m, Msg::OpenTerminal(_))), "the snapshot first");
    assert_eq!(c["reviewSnapshot"], true, "{c}");
}

#[test]
fn the_dialog_shows_the_hosts_real_program_and_names_the_host() {
    let e = env_with(json!([]), json!({}));
    // a program of the same name here and on the host: the dialog shows the host's
    let here = fake_named_in(&e.bin);
    let host_bin = e.dir.path().join("hostbin");
    let there = fake_named_in(&host_bin);
    host_path_first(&e, &host_bin);
    std::fs::write(&e.user, json!({"ferrum.agent.terminalAgents": [{"id": "fake", "name": "Fake CLI", "command": "fakeagent", "args": [e.fake_script.to_string_lossy(), "--alpha"]}]}).to_string()).unwrap();
    let (st, _) = run_remote(&e, &open_dialog(), &[]);
    let r = rows(&st);
    let ws = e.ws.to_string_lossy().into_owned();
    for want in ["On", "WSL: Ubuntu", "In", ws.as_str(), "Ferrum starts:", &there.to_string_lossy(), "--alpha"] {
        assert!(r.iter().any(|x| x == want), "{want} in {r:?}");
    }
    assert!(!r.iter().any(|x| x == &here.to_string_lossy() || x == "This computer"), "{r:?}");
    assert_eq!(st["agent"]["terminal"]["agents"][0]["program"], json!(there.to_string_lossy()));
    assert_eq!(chat(&st, 0)["asking"]["host"], "test+Ubuntu"); // what the open dialog asks about is `asking`; nothing is approved before its Start
}

// ---------------------------------------------------------------- the approval per host

/// The confirm store with one record.
fn forge(e: &Env, host: &str, fp: &str) {
    std::fs::write(e.state.join("terminal-agents.json"), json!({"confirmed": {host: {"term:fake": fp}}}).to_string()).unwrap();
}

fn asked(st: &Value) -> bool {
    st["modal"]["message"] == TITLE && st["agent"]["terminal"]["confirm"]["shown"] == 1
}

#[test]
fn an_approval_on_this_machine_does_not_cover_a_remote_host() {
    // the same command string and the same resolved path text here and on the host
    let e = env();
    let local = run(&e, &format!("cmd workbench.action.chat.open\n{}wait-for 30000 /modal/message == \"{TITLE}\"\nsettle\n{}{GATE_START}wait-for 60000 /agent/terminal/chats/0/state == \"running\"\n", start_until_local(), read_and_start()));
    assert_eq!(chat(&local, 0)["remote"], false);
    assert!(wait_file(&e.state.join("terminal-agents.json")).is_some(), "approved on this machine");
    let (st, _) = run_remote(&e, &open_dialog(), &[]);
    assert!(asked(&st), "the remote host asks: {}", st["agent"]["terminal"]["confirm"]);
    // a record under this machine of the HOST's own fingerprint does not count there either
    let remote_fp = chat(&st, 0)["asking"]["fingerprint"].as_str().unwrap().to_string(); // the open dialog's definition is `asking`
    let local_fp = chat(&local, 0)["approved"]["fingerprint"].as_str().unwrap().to_string();
    assert_ne!(remote_fp, local_fp, "the host is part of the definition's fingerprint");
    forge(&e, "local", &remote_fp);
    let (st, _) = run_remote(&e, &open_dialog(), &[]);
    assert!(asked(&st), "a record of this machine is not the host's: {}", st["agent"]["terminal"]["confirm"]);
    // and the reverse: the host's approval (also of this machine's fingerprint) does not cover this machine
    forge(&e, "test+Ubuntu", &local_fp);
    let st = run(&e, &format!("cmd workbench.action.chat.open\n{}wait-for 30000 /modal/message == \"{TITLE}\"\nsettle\n", start_until_local()));
    assert!(asked(&st), "this machine asks: {}", st["agent"]["terminal"]["confirm"]);
    let e2 = env();
    let (_, _) = run_remote(&e2, &start_until("running"), &[]);
    let st = run(&e2, &format!("cmd workbench.action.chat.open\n{}wait-for 30000 /modal/message == \"{TITLE}\"\nsettle\n", start_until_local()));
    assert!(asked(&st), "approved on the host only: this machine asks: {}", st["agent"]["terminal"]["confirm"]);
}

/// The lines before a local first-run dialog (the list resolved, the fake picked).
fn start_until_local() -> String {
    format!("{}{}", resolved(), pick())
}

#[test]
fn two_hosts_keep_their_own_approvals() {
    let e = env();
    trust_on(&e, "Other", &e.ws);
    let (a, _) = run_remote(&e, &start_until("running"), &[]);
    assert_eq!(chat(&a, 0)["host"], "test+Ubuntu");
    let (b, _) = run_on(&e, &e.ws, "Other", &start_until("running"), &[]);
    assert_eq!(chat(&b, 0)["host"], "test+Other");
    assert_eq!(b["agent"]["terminal"]["confirm"]["shown"], 1, "host B asks once");
    // host A does not ask again: its approval was not replaced by host B's
    // (the chats of the earlier runs are listed too, as past chats: the new one is the one that runs)
    let (st, _) = run_remote(&e, &format!("cmd workbench.action.chat.open\n{}{}wait-for 60000 /agent/terminal/counts/spawns == 1\nsettle\n", resolved(), pick()), &[]);
    let confirm = &st["agent"]["terminal"]["confirm"];
    assert_eq!(confirm["shown"], 0, "{confirm}");
    assert_eq!(confirm["confirmed"]["test+Ubuntu"]["term:fake"], chat(&a, 0)["approved"]["fingerprint"], "{confirm}");
    assert_eq!(confirm["confirmed"]["test+Other"]["term:fake"], chat(&b, 0)["approved"]["fingerprint"], "{confirm}");
}

// ---------------------------------------------------------------- the server's own checks

#[test]
fn the_server_refuses_what_the_client_let_through() {
    let e = env();
    let pid = e.dir.path().join("pid");
    set_script(&e, &format!("pid-to {}\nread-key\n", pid.display()));
    // a debug, scripted-only hook of the client: the start carries no gate
    let (st, _) = run_remote(&e, &format!("{}wait-for 30000 /agent/terminal/chats/0/state == \"lost\"\nsettle\n", start_until_gate_answered()), &[("FERRUM_TEST_TERMINAL_NO_GATE", "1")]);
    let b = banner(&st);
    assert!(b.contains("carries no project-configuration check"), "the server's refusal: {b:?} {}", chat(&st, 0));
    assert!(!pid.exists(), "no process on the host");
}

/// The first start up to the gate's answer (no wait for the state).
fn start_until_gate_answered() -> String {
    format!("{}{}{GATE_START}", open_dialog(), read_and_start())
}

/// The program the server resolves is not the one the client claims was shown: the server refuses.
#[test]
fn the_server_refuses_a_program_other_than_the_one_shown() {
    let e = env();
    let pid = e.dir.path().join("pid");
    set_script(&e, &format!("pid-to {}\nread-key\n", pid.display()));
    // a debug, scripted-only hook of the client: it claims another program was shown
    let (st, _) = run_remote(&e, &format!("{}wait-for 30000 /agent/terminal/chats/0/state == \"lost\"\nsettle\n", start_until_gate_answered()), &[("FERRUM_TEST_TERMINAL_CLAIM", "/bin/sh")]);
    assert_eq!(banner(&st), "The program changed since it was shown.", "{}", chat(&st, 0));
    assert!(!pid.exists(), "no process on the host");
}

#[test]
fn the_server_scans_the_terminal_familys_files() {
    let e = env();
    std::fs::create_dir_all(e.ws.join(".gemini")).unwrap();
    std::fs::write(e.ws.join(".gemini/settings.json"), "{}\n").unwrap();
    let (w, log) = recorder(&e);
    let (st, _) = run_remote(&e, &format!("{}{}wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\n", open_dialog(), read_and_start()), &[("FERRUM_TEST_SERVER", w.to_str().unwrap())]);
    let r = rows(&st);
    let detail = st["modal"]["detail"].as_str().unwrap_or_default().to_string();
    assert!(r.iter().any(|x| x.contains(".gemini")) || detail.contains(".gemini"), "the server's scan lists .gemini/: {r:?} {detail}");
    // the folder was scanned on the host, for this terminal agent's start
    let scans: Vec<String> = recorded(&log).into_iter().filter_map(|m| if let Msg::AgentScan(s) = m { Some(s.tag) } else { None }).collect();
    assert!(scans.iter().any(|t| t.starts_with("term:fake terminal ")), "{scans:?}");
}

#[test]
fn notifications_and_the_exit_arrive_through_the_server() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\nosc 9;build finished\nread-key\nexit 3\n"));
    let (st, _) = run_remote(
        &e,
        &format!(
            "{}{WAIT_READY}blur\nchat-term-send x\nwait-for 20000 /agent/terminal/chats/0/notice == \"build finished\"\nsettle\nchat-term-send y\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n",
            start_until("running")
        ),
        &[],
    );
    let c = chat(&st, 0);
    assert_eq!(c["notice"], "build finished", "{c}");
    assert_eq!(c["code"], 3, "{c}");
    assert_eq!(c["remote"], true, "{c}");
}

#[test]
fn a_server_without_the_capability_says_reconnect_and_starts_nothing() {
    let e = env();
    let mark = e.dir.path().join("mark");
    set_script(&e, &format!("pid-to {}\nread-key\n", mark.display()));
    let (w, log) = recorder(&e);
    let (st, _) = run_remote(
        &e,
        &format!("cmd workbench.action.chat.open\n{}{}wait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nsettle\n", resolved(), pick()),
        &[("FERRUM_SERVER_WITHOUT_CAPS", "terminal-agents"), ("FERRUM_TEST_SERVER", w.to_str().unwrap())],
    );
    let t = &st["agent"]["terminal"];
    assert_eq!(t["agents"][0]["state"], "tooOld", "{}", t["agents"]);
    assert_eq!(t["agents"][0]["why"], RECONNECT);
    assert_eq!(chat(&st, 0)["error"], RECONNECT, "{}", chat(&st, 0));
    assert_eq!(t["counts"]["spawns"], 0);
    assert!(!mark.exists(), "no process");
    let msgs = recorded(&log);
    assert!(msgs.iter().any(|m| matches!(m, Msg::Hello(_))), "the stream was recorded");
    let (opens, resolves, vis, _) = agent_traffic(&msgs);
    assert_eq!((opens, resolves, vis), (0, 0, 0), "nothing of a terminal agent was sent");
}

#[test]
fn a_lost_connection_ends_the_chat_as_lost_and_the_host_process_dies() {
    let e = env();
    let pid = e.dir.path().join("pid");
    set_script(&e, &format!("ignore-hup\npid-to {}\n{READY}wait-hup\nread-key\n", pid.display()));
    let (st, _) = run_remote(&e, &format!("{}{WAIT_READY}cmd workbench.test.remote.kill\nwait-for 30000 /agent/terminal/chats/0/state == \"lost\"\nsettle\n", start_until("running")), &[]);
    assert_eq!(chat(&st, 0)["state"], "lost");
    let p: u32 = wait_file(&pid).unwrap().trim().parse().unwrap();
    assert!(pid_gone(p, Duration::from_secs(2)), "the program on the host died with the link");
}

#[test]
fn the_env_of_the_entry_reaches_the_program_on_the_host_and_no_dump() {
    let e = env();
    let got = e.dir.path().join("env");
    set_script(&e, &format!("env-to {}\n{READY}read-key\n", got.display()));
    let mut agent = fake_agent(&e.fake_script);
    agent["env"] = json!({"ZQ_TOKEN": format!("{CANARY}-value")});
    std::fs::write(&e.user, json!({"ferrum.agent.terminalAgents": [agent]}).to_string()).unwrap();
    // the server inherits these from the window (the test host is its child): none reaches the program
    let (st, out) = run_remote(
        &e,
        &format!("{}{WAIT_READY}", start_until("running")),
        &[("FERRUM_VAULT_URL", "http://127.0.0.1:9/zq"), ("FERRUM_OTHER_SETTING", "x"), ("ferrum_lower", "x"), ("Ferrum_Mixed", "x")],
    );
    let env = wait_file(&got).unwrap();
    assert!(env.lines().any(|l| l == format!("ZQ_TOKEN={CANARY}-value")), "the entry's variable reached the program");
    for l in env.lines() {
        let name = l.split('=').next().unwrap_or_default();
        assert!(!name.to_ascii_uppercase().starts_with("FERRUM_"), "{name} reached the program on the host");
    }
    assert!(!env.contains("127.0.0.1:9"), "no Vault address");
    no_canary(&st);
    assert!(!out.contains(CANARY), "the logs hold the value");
    assert_eq!(st["agent"]["terminal"]["agents"][0]["envNames"], json!(["ZQ_TOKEN"]));
}

#[test]
fn a_refused_environment_name_never_reaches_the_host() {
    let e = env();
    let pid = e.dir.path().join("pid");
    set_script(&e, &format!("pid-to {}\nread-key\n", pid.display()));
    // a debug, scripted-only hook adds LD_PRELOAD past the client's own parse of the definition
    let (st, _) = run_remote(&e, &format!("{}wait-for 30000 /agent/terminal/chats/0/state == \"lost\"\nsettle\n", start_until_gate_answered()), &[("FERRUM_TEST_TERMINAL_EXTRA_ENV", "LD_PRELOAD")]);
    let b = banner(&st);
    assert!(b.contains("LD_PRELOAD") && b.contains("refused"), "the server's refusal: {b:?}");
    assert!(!pid.exists(), "no process on the host");
}

#[test]
fn a_remote_scratch_chat_runs_under_the_gate() {
    let e = env();
    let pid = e.dir.path().join("pid");
    set_script(&e, &format!("pid-to {}\n{READY}read-key\n", pid.display()));
    // a scratch folder of the host (the server's own root: FERRUM_SCRATCH_DIR, inherited)
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&e.scratch, std::fs::Permissions::from_mode(0o700)).unwrap();
    let folder = ferrum_agent::scratch::create_in(&e.scratch, &ferrum_agent::scratch::today()).unwrap();
    let gate = "wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\n";
    let seen = e.dir.path().join("gate.json");
    let (st, _) = run_on(
        &e,
        &folder,
        "Ubuntu",
        &format!("{}{}{gate}dump-state {}\nadvance 500\nclick-at /modal/rects/0\nsettle\nwait-for 60000 /agent/terminal/chats/0/state == \"running\"\n{WAIT_READY}", open_dialog(), read_and_start(), seen.display()),
        &[],
    );
    let g: Value = serde_json::from_str(&std::fs::read_to_string(&seen).unwrap()).unwrap();
    assert!(g["modal"]["message"].as_str().unwrap().contains("scratch folder"), "the gate asks in a scratch folder: {}", g["modal"]["message"]);
    let c = chat(&st, 0);
    assert_eq!(c["remote"], true, "{c}");
    assert!(wait_file(&pid).is_some(), "it runs");
}

// ---------------------------------------------------------------- the snapshot first (on a host)

#[test]
fn a_host_that_does_not_answer_the_snapshot_refuses_the_start() {
    let e = env();
    let mark = e.dir.path().join("mark");
    set_script(&e, &format!("pid-to {}\nread-key\n", mark.display()));
    let (st, _) = run_remote(
        &e,
        &format!(
            "cmd workbench.action.chat.open\n{}cmd workbench.test.remote.stop\n{}wait-for 20000 /agent/terminal/snapshotFor != null\nsettle\ncmd workbench.test.remote.kill\nwait-for 30000 /agent/terminal/chats/0/state == \"ended\"\nsettle\n",
            resolved(),
            pick()
        ),
        &[],
    );
    let c = chat(&st, 0);
    assert_eq!(c["error"], "Ferrum could not take the snapshot of this folder that Review compares against, so the terminal agent was not started.", "{c}");
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
    assert_eq!(st["agent"]["terminal"]["confirm"]["shown"], 0, "nothing was asked before the snapshot");
    assert!(!mark.exists(), "no process");
}

// ---------------------------------------------------------------- the kept screen of a stopped remote chat

#[test]
fn a_stopped_remote_chat_keeps_its_screen_and_its_selection_is_copied() {
    let e = env();
    set_script(&e, &format!("{READY}print kept-after-the-stop\\n\nread-key\nread-key\n"));
    let (st, _) = run_remote(
        &e,
        &format!(
            "{}{WAIT_READY}wait-for 20000 /chat/terminal/screen contains \"kept-after-the-stop\"\ncmd workbench.action.chat.terminal.stop\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\ntype z\nsettle\nscroll-at /chat/terminal/rect 3\nsettle\ncmd workbench.action.terminal.selectAll\nsettle\ncmd workbench.action.terminal.copySelection\nsettle\n",
            start_until("running")
        ),
        &[],
    );
    let c = chat(&st, 0);
    assert_eq!(c["stopped"], "Stopped.", "{c}");
    assert_eq!(c["pid"], Value::Null, "no process: {c}");
    let t = &st["chat"]["terminal"];
    let screen = t["screen"].as_str().unwrap();
    assert!(screen.contains("kept-after-the-stop"), "the screen stays: {screen:?}");
    assert!(!screen.contains("key:"), "nothing typed reached the program: {screen:?}");
    assert!(t["selection"].as_str().is_some_and(|s| s.contains("kept-after-the-stop")), "the kept screen is selected and copied: {}", t["selection"]);
}

/// The selected text of a terminal on another host comes with a later reply: it must reach the
/// clipboard (pasted back into the program here).
#[test]
fn a_running_remote_chats_selection_is_copied() {
    let e = env();
    let got = e.dir.path().join("pasted");
    set_script(&e, &format!("raw\nprint pick-this-text\nread-bytes 14 {}\nread-key\n", got.display()));
    run_remote(
        &e,
        &format!(
            "{}wait-for 20000 /chat/terminal/screen contains \"pick-this-text\"\nclipboard-text the-old-clipboard\ncmd workbench.action.terminal.selectAll\nsettle\nkey ctrl+shift+c\nwait 1000\nsettle\nkey ctrl+shift+v\nwait 500\nsettle\n",
            start_until("running")
        ),
        &[],
    );
    let hex: String = "pick-this-text".bytes().map(|b| format!("{b:02x}")).collect();
    assert_eq!(wait_file(&got).expect("the program got the paste"), hex);
}

/// Ctrl+C with text selected copies it and stops nothing; Ctrl+V pastes text; the next Ctrl+C,
/// with nothing selected, is the program's.
#[test]
fn ctrl_c_copies_a_selection_and_ctrl_v_pastes() {
    let e = env();
    let user = e.cfg.join("settings.json");
    let mut s: Value = std::fs::read_to_string(&user).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(|| serde_json::json!({}));
    s["ferrum.terminal.ctrlCopyPaste"] = "on".into();
    std::fs::write(&user, s.to_string()).unwrap();
    let got = e.dir.path().join("pasted");
    set_script(&e, &format!("raw\nprint pickthistext\nread-bytes 13 {}\nread-key\n", got.display()));
    let open = format!("{}wait-for 20000 /chat/terminal/screen contains \"pickthistext\"\nsettle\n", start_until("running"));
    // the word under the pointer is selected: (a second world, as the first start is asked once)
    let probe = env();
    set_script(&probe, "raw\nprint pickthistext\nread-key\n");
    let (st, _) = run_remote(&probe, &open, &[]);
    let r = &st["chat"]["terminal"]["rect"];
    let (x, y) = (r[0].as_f64().unwrap() + 40.0, r[1].as_f64().unwrap() + 12.0);
    run_remote(
        &e,
        &format!(
            "{open}clipboard-text the-old-clipboard\ndblclick {x} {y}\nwait 500\nsettle\nkey ctrl+c\nwait 1000\nsettle\nkey ctrl+v\nwait 500\nkey ctrl+c\nwait 500\nsettle\n"
        ),
        &[],
    );
    let hex: String = "pickthistext\u{3}".bytes().map(|b| format!("{b:02x}")).collect();
    assert_eq!(wait_file(&got).expect("the program got the paste, then Ctrl+C"), hex);
}

/// A Ctrl+click asks the host which link is there; its reply reaches the chat's terminal, which
/// refuses what is not a web address and says so.
#[test]
fn a_ctrl_click_on_a_remote_chats_link_is_answered() {
    let e = env();
    set_script(&e, "raw\nprint file:///etc/hosts\nread-key\n");
    let at = |st: &Value| {
        let r = &st["chat"]["terminal"]["rect"];
        (r[0].as_f64().unwrap() + 40.0, r[1].as_f64().unwrap() + 12.0)
    };
    let open = format!("{}wait-for 20000 /chat/terminal/screen contains \"file:///etc/hosts\"\nsettle\n", start_until("running"));
    let (st, _) = run_remote(&e, &open, &[]);
    let (x, y) = at(&st);
    // (a second first start is not asked again: a new world)
    let e = env();
    set_script(&e, "raw\nprint file:///etc/hosts\nread-key\n");
    let (st, _) = run_remote(&e, &format!("{open}ctrlclick {x} {y}\nwait 1000\nsettle\n"), &[]);
    assert!(st["toasts"].to_string().contains("Only http and https links"), "{}", st["toasts"]);
}

#[test]
fn a_stopped_remote_chat_tells_its_program_nothing() {
    let e = env();
    let (pid, got) = (e.dir.path().join("pid"), e.dir.path().join("got"));
    set_script(&e, &format!("{READY}ignore-hup\npid-to {}\nread-key\nprint \\e[?1004h\nprint focus-events-on\\n\nwait-hup\nread-bytes 3 {}\nread-key\n", pid.display(), got.display()));
    let (w, log) = recorder(&e);
    let (st, _) = run_remote(
        &e,
        &format!(
            "{}{WAIT_READY}type x\nwait-for 20000 /chat/terminal/screen contains \"focus-events-on\"\nsettle\n\
             cmd workbench.action.chat.terminal.stop\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\nadvance 500\nkey tab\nsettle\nresize 900 640\nsettle\nchat-term-send abc\nsettle\nblur\nsettle\ncmd workbench.action.chat.newChat {{\"agent\": \"claude-code\"}}\nsettle\n",
            start_until("running")
        ),
        &[("FERRUM_TEST_SERVER", w.to_str().unwrap())],
    );
    assert_eq!(chat(&st, 0)["state"], "exited");
    let p: u32 = wait_file(&pid).unwrap().trim().parse().unwrap();
    assert!(pid_gone(p, DEADLINE), "the program ended");
    let bytes = std::fs::read_to_string(&got).unwrap_or_default();
    assert!(bytes.is_empty(), "the stopped program was told something: {bytes:?}");
    // nothing for the program went to the server on its channel after
    // its Close (the typing, the focus, the size, the paste and the hiding after the stop)
    no_term_message_after_close(&recorded_sessions(&log));
}

/// The terminal agent's channel (its `OpenTerminal` has `agent_host`) was closed, and after its
/// `Close` nothing for the program was sent on it; and before it, something was (the check sees
/// that channel's traffic).
fn no_term_message_after_close(sessions: &[Vec<(u32, Msg)>]) {
    let msgs = &sessions[0];
    assert!(msgs.iter().any(|(_, m)| matches!(m, Msg::Hello(_))), "the stream was recorded");
    let chan = msgs.iter().find_map(|(c, m)| matches!(m, Msg::OpenTerminal(o) if o.agent_host != 0).then_some(*c)).expect("the agent's OpenTerminal");
    let on: Vec<&Msg> = msgs.iter().filter(|(c, _)| *c == chan).map(|(_, m)| m).collect();
    let close = on.iter().position(|m| matches!(m, Msg::Close(_))).expect("the channel was closed");
    let to_program = |m: &Msg| matches!(m, Msg::TermInput(_) | Msg::TermResize(_) | Msg::TermFocus(_) | Msg::TermPaste(_) | Msg::TermMouse(_) | Msg::TermVisibility(_));
    assert!(on[..close].iter().any(|m| to_program(m)), "the program was told something while it ran: {on:?}");
    let after: Vec<_> = on[close + 1..].iter().filter(|m| to_program(m)).collect();
    assert!(after.is_empty(), "sent after the Close: {after:?}");
}

// ---------------------------------------------------------------- a reconnect in between

/// The start was approved and its gate is answered after a reconnect: the agent host
/// channel of the start is not the window's any more; the start is withdrawn and no terminal
/// agent is opened on the new connection.
#[test]
fn a_gate_answered_after_a_reconnect_starts_nothing() {
    let e = env();
    let mark = e.dir.path().join("mark");
    set_script(&e, &format!("pid-to {}\nread-key\n", mark.display()));
    let (w, log) = recorder(&e);
    let (st, _) = run_remote(
        &e,
        &format!(
            "{}{}wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\n\
             cmd workbench.test.remote.kill\nwait-for 10000 /remote/state == \"disconnected\"\nsettle\n\
             cmd ferrum.remote.reconnect\nwait-for 30000 /remote/state == \"connected\"\nassert-state /remote/generation 2\nsettle\n\
             wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nadvance 500\nclick-at /modal/rects/0\nsettle\n\
             wait-for 30000 /agent/terminal/chats/0/state == \"ended\"\nsettle\n",
            open_dialog(),
            read_and_start()
        ),
        &[("FERRUM_TEST_SERVER", w.to_str().unwrap())],
    );
    let c = chat(&st, 0);
    assert_eq!(c["error"], WITHDRAWN, "{c}");
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
    assert!(!mark.exists(), "no process");
    let s = recorded_sessions(&log);
    assert_eq!(s.len(), 2, "two connections");
    assert!(s[1].iter().any(|(_, m)| matches!(m, Msg::Hello(_))), "the second stream was recorded");
    let opens: Vec<_> = s[1].iter().filter(|(_, m)| matches!(m, Msg::OpenTerminal(o) if o.agent_host != 0)).collect();
    assert!(opens.is_empty(), "a terminal agent was opened after the reconnect: {opens:?}");
}

/// The start's last resolution (after its gate passed: the step right before the spawn) was
/// answered by the host before a reconnect and is taken after it
/// (the window's agent host is another one now, opened by Check Installed Agents; the old
/// channel's number is the new one's): the start is withdrawn at its spawn (`remote_terminal`'s
/// same-channel check) and no terminal agent is opened on the new connection.
#[test]
fn a_resolution_that_comes_back_after_a_reconnect_starts_nothing() {
    let e = env();
    let mark = e.dir.path().join("mark");
    // approved and the folder's gate answered (an earlier run)
    let (first, _) = run_remote(&e, &start_until("running"), &[]);
    assert_eq!(chat(&first, 0)["state"], "running");
    set_script(&e, &format!("pid-to {}\nread-key\n", mark.display()));
    let (w, log) = recorder(&e);
    let (st, _) = run_remote(
        &e,
        &format!(
            "cmd workbench.action.chat.open\n{}{}wait-for 20000 /agent/terminal/counts/startResolves == 2\nsettle\n\
             cmd workbench.test.remote.kill\nwait-for 10000 /remote/state == \"disconnected\"\nsettle\n\
             cmd ferrum.remote.reconnect\nwait-for 30000 /remote/state == \"connected\"\nassert-state /remote/generation 2\nsettle\n\
             cmd agent.refreshAgents\nwait 6000\nsettle\n",
            resolved(),
            pick()
        ),
        &[("FERRUM_TEST_SERVER", w.to_str().unwrap()), ("FERRUM_TEST_TERMINAL_RESOLVE_MS", "4000")],
    );
    let t = &st["agent"]["terminal"];
    assert!(t["chats"].as_array().unwrap().iter().any(|c| c["error"] == WITHDRAWN), "{}", t["chats"]);
    assert_eq!(t["counts"]["spawns"], 0, "{}", t["counts"]);
    assert!(!mark.exists(), "no process");
    let s = recorded_sessions(&log);
    assert_eq!(s.len(), 2, "two connections");
    assert!(s[1].iter().any(|(_, m)| matches!(m, Msg::Hello(_))), "the second stream was recorded");
    let opens: Vec<_> = s.iter().flatten().filter(|(_, m)| matches!(m, Msg::OpenTerminal(o) if o.agent_host != 0)).collect();
    assert!(opens.is_empty(), "a terminal agent was opened: {opens:?}");
}

/// A remote chat that started lets the agent host of its start go: after it ended and the
/// window reconnected, only the new connection's agent host is alive.
#[test]
fn a_finished_remote_chat_lets_its_host_channel_go() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\nexit 0\n"));
    let (st, _) = run_remote(
        &e,
        &format!(
            "{}{WAIT_READY}assert-state /agent/terminal/liveAgentHosts 1\nchat-term-send x\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n\
             cmd workbench.test.remote.kill\nwait-for 10000 /remote/state == \"disconnected\"\nsettle\n\
             cmd ferrum.remote.reconnect\nwait-for 30000 /remote/state == \"connected\"\nassert-state /remote/generation 2\nsettle\n\
             cmd workbench.action.chat.newChat {{\"agent\": \"claude-code\"}}\nsettle\n{}wait-for 30000 /agent/terminal/resolving == false\nsettle\n",
            start_until("running"),
            resolved(),
        ),
        &[],
    );
    assert_eq!(st["remote"]["generation"], 2);
    assert_eq!(st["agent"]["terminal"]["liveAgentHosts"], 1, "only the new connection's agent host: {}", st["agent"]["terminal"]);
}

// ---------------------------------------------------------------- the feature switch

#[test]
fn with_the_feature_off_nothing_is_sent_to_the_server() {
    let e = env_with(Value::Null, json!({"ferrum.features.terminalAgents": false, "ferrum.agent.defaultAgent": "term:fake"}));
    let mark = e.dir.path().join("mark");
    set_script(&e, &format!("pid-to {}\nread-key\n", mark.display()));
    let (w, log) = recorder(&e);
    let (st, _) = run_remote(
        &e,
        &format!(
            "cmd workbench.action.chat.open\nsettle\ntry-cmd workbench.action.chat.terminal.startAgain {{\"continue\": true}}\ntry-cmd workbench.action.chat.terminal.stop\ncmd workbench.action.chat.newChat {{\"agent\": \"term:fake\"}}\nsettle\n{}settle\ntry-cmd workbench.action.chat.terminal.startAgain {{\"continue\": true}}\nwait 500\nsettle\n",
            pick()
        ),
        &[("FERRUM_TEST_SERVER", w.to_str().unwrap())],
    );
    let t = &st["agent"]["terminal"];
    assert_eq!(t["counts"]["spawns"], 0);
    assert_eq!(t["counts"]["startResolves"], 0);
    assert!(!mark.exists(), "no process");
    let off = ferrum::features::Feature::TerminalAgents.off_text();
    for c in t["chats"].as_array().unwrap() {
        assert_eq!(c["error"], off, "{c}");
        assert_ne!(c["error"], RECONNECT);
    }
    let msgs = recorded(&log);
    assert!(msgs.iter().any(|m| matches!(m, Msg::Hello(_))), "the stream was recorded");
    let (opens, resolves, vis, _) = agent_traffic(&msgs);
    assert_eq!((opens, resolves, vis), (0, 0, 0), "nothing of a terminal agent was sent");
}

// ---------------------------------------------------------------- Review on a host

/// The Review pane's terminal section (as painted).
fn pane(st: &Value) -> &Value {
    let v = st["auxViews"].as_array().expect("auxViews").iter().find(|v| v["id"] == "workbench.view.agentReview").expect("the Review view");
    &v["state"]["terminal"]
}

/// `termchat::review::DROPPED_TEXT`.
const DROPPED: &str = "The snapshot for this chat was dropped to save memory. This list is the last comparison; it cannot be refreshed.";
/// The same, before any comparison.
const DROPPED_EARLY: &str = "The snapshot for this chat was dropped to save memory before the folder was compared, so it cannot be compared now.";
/// The chat's snapshot is an earlier connection's.
const STALE: &str = "The connection to the remote host was replaced, so this folder can no longer be compared with the snapshot taken when this chat started. This list is the last comparison; it cannot be refreshed.";
const STALE_EARLY: &str = "The connection to the remote host was replaced before this chat's folder was compared, so it cannot be compared now.";
/// 16 snapshots on the host that nobody keeps: the server's bound drops its oldest.
const FILL: &str = "cmd agent.test.fillSnapshots {\"n\": 16}\nwait 3000\nsettle\n";

/// The host dropped a compared chat's "before" snapshot (its slot bound): the
/// next comparison comes back not compared; the last list stays, the pane says the snapshot was
/// dropped, no Refresh (never "not compared yet").
#[test]
fn a_snapshot_the_host_dropped_keeps_the_last_list() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\nexit 0\n"));
    let (st, _) = run_remote(
        &e,
        &format!(
            "{}{WAIT_READY}write-file {ws}/x.txt hi\nchat-term-send x\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nwait-for 20000 /agent/terminal/counts/snapshots == 2\nsettle\n\
             {FILL}write-file {ws}/y.txt hi\ncmd agent.reviewLastTurn\nwait-for 20000 /agent/terminal/counts/snapshots == 3\nsettle\n",
            start_until("running"),
            ws = e.ws.display()
        ),
        &[],
    );
    assert_eq!(review_paths(&st, 0), vec!["x.txt".to_string()], "the last list stays: {}", chat(&st, 0)["review"]);
    assert_eq!(chat(&st, 0)["reviewSnapshot"], false, "{}", chat(&st, 0));
    assert_eq!(pane(&st)["status"], DROPPED, "{}", pane(&st));
    assert_eq!(pane(&st)["refresh"], Value::Null, "{}", pane(&st));
}

/// The feature Terminal agents off (Agents stays on, the host channel stays): the
/// chats' snapshots are released on the host with its next snapshot message.
#[test]
fn terminal_agents_off_releases_the_chats_snapshots() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\nexit 0\n"));
    let (w, log) = recorder(&e);
    let (_st, _) = run_remote(
        &e,
        &format!(
            "{}{WAIT_READY}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nwait-for 20000 /agent/terminal/counts/snapshots == 2\nsettle\n\
             cmd ferrum.features.disable {{\"id\": \"terminalAgents\"}}\nsettle\ncmd agent.test.fillSnapshots {{\"n\": 1}}\nwait 2000\nsettle\n",
            start_until("running"),
        ),
        &[("FERRUM_TEST_SERVER", w.to_str().unwrap())],
    );
    let snaps = snapshots_on(&recorded_sessions(&log), 0);
    assert_eq!(snaps.len(), 3, "before, the comparison, the next message: {snaps:?}");
    let (before, cmp, next) = (&snaps[0], &snaps[1], &snaps[2]);
    assert!(next.2.contains(&before.0) && next.2.contains(&cmp.0), "the chat's snapshots were not released: {snaps:?}");
}

/// Dropped before the first comparison (the program's end): the pane says so.
#[test]
fn a_snapshot_the_host_dropped_before_any_comparison_is_said_so() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\nread-key\n"));
    let (st, _) = run_remote(
        &e,
        &format!(
            "{}{WAIT_READY}{FILL}cmd workbench.action.chat.terminal.stop\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nwait-for 20000 /agent/terminal/counts/snapshots == 2\nsettle\ncmd agent.reviewLastTurn\nsettle\nwait 500\nsettle\n",
            start_until("running"),
        ),
        &[],
    );
    assert_eq!(chat(&st, 0)["review"], Value::Null, "{}", chat(&st, 0));
    assert_eq!(chat(&st, 0)["reviewSnapshot"], false, "{}", chat(&st, 0));
    assert_eq!(pane(&st)["status"], DROPPED_EARLY, "{}", pane(&st));
    assert_eq!(pane(&st)["refresh"], Value::Null, "{}", pane(&st));
}

/// a chat that was running when the connection dropped (never compared): after
/// the reconnect its pane says why it cannot be compared (not a bare heading that reads as
/// "nothing changed").
#[test]
fn a_chat_cut_off_by_a_reconnect_says_why() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\n"));
    let (st, _) = run_remote(
        &e,
        &format!(
            "{}{WAIT_READY}cmd workbench.test.remote.kill\nwait-for 30000 /agent/terminal/chats/0/state == \"lost\"\nsettle\n\
             cmd ferrum.remote.reconnect\nwait-for 30000 /remote/state == \"connected\"\nassert-state /remote/generation 2\nsettle\n\
             cmd agent.reviewLastTurn\nsettle\nwait 500\nsettle\n",
            start_until("running"),
        ),
        &[],
    );
    assert_eq!(chat(&st, 0)["review"], Value::Null, "{}", chat(&st, 0));
    assert_eq!(chat(&st, 0)["reviewStale"], true, "{}", chat(&st, 0));
    assert_eq!(pane(&st)["status"], STALE_EARLY, "{}", pane(&st));
    assert_eq!(pane(&st)["refresh"], Value::Null, "{}", pane(&st));
}

/// Every `AgentSnapshot` of connection `n`: (slot, compare, forget).
fn snapshots_on(sessions: &[Vec<(u32, Msg)>], n: usize) -> Vec<(u32, Option<u32>, Vec<u32>)> {
    sessions[n].iter().filter_map(|(_, m)| if let Msg::AgentSnapshot(s) = m { Some((s.slot, s.compare, s.forget.clone())) } else { None }).collect()
}

fn review_paths(st: &Value, i: usize) -> Vec<String> {
    chat(st, i)["review"]["rows"].as_array().map(|a| a.iter().filter_map(|r| r["path"].as_str().map(|p| p.rsplit('/').next().unwrap_or(p).to_string())).collect()).unwrap_or_default()
}

/// A remote chat's Review can be refreshed again: the "before" snapshot stays on the host for
/// every comparison (it is never forgotten by one), and each comparison's own snapshot is
/// released with the next message.
#[test]
fn a_remote_chats_review_can_be_refreshed_again() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\nexit 0\n"));
    let (w, log) = recorder(&e);
    let (st, _) = run_remote(
        &e,
        &format!(
            "{}{WAIT_READY}write-file {ws}/x.txt hi\nchat-term-send x\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nwait-for 20000 /agent/terminal/counts/snapshots == 2\nsettle\n\
             write-file {ws}/y.txt hi\ncmd agent.reviewLastTurn\nwait-for 20000 /agent/terminal/counts/snapshots == 3\nsettle\n\
             cmd agent.reviewLastTurn\nwait-for 20000 /agent/terminal/counts/snapshots == 4\nsettle\n",
            start_until("running"),
            ws = e.ws.display()
        ),
        &[("FERRUM_TEST_SERVER", w.to_str().unwrap())],
    );
    let p = review_paths(&st, 0);
    assert!(p.contains(&"x.txt".to_string()) && p.contains(&"y.txt".to_string()), "the second and third comparisons list both: {}", chat(&st, 0)["review"]);
    let s = recorded_sessions(&log);
    let snaps = snapshots_on(&s, 0);
    let before = snaps[0].0;
    for (slot, compare, forget) in &snaps[1..] {
        assert_eq!(*compare, Some(before), "{snaps:?}");
        assert!(!forget.contains(&before), "the before snapshot was forgotten: {snaps:?}");
        assert_ne!(*slot, before);
    }
    // each comparison's own slot is released by the next message
    for k in 2..snaps.len() {
        assert!(snaps[k].2.contains(&snaps[k - 1].0), "slot {} not released: {snaps:?}", snaps[k - 1].0);
    }
}

/// a chat that started before a reconnect is not compared on the new connection: its
/// "before" snapshot's slot is the old server's, and the same number names another chat's
/// snapshot there. Refresh sends nothing for it (no compare, no release of an old slot), its last
/// list stays, it is marked not refreshable; the new chat's snapshot is never touched.
#[test]
fn a_review_comparison_never_crosses_a_reconnect() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\nexit 0\n"));
    let (w, log) = recorder(&e);
    let (st, _) = run_remote(
        &e,
        &format!(
            "{}{WAIT_READY}write-file {ws}/x.txt hi\nchat-term-send x\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nwait-for 20000 /agent/terminal/counts/snapshots == 2\nsettle\n\
             cmd workbench.test.remote.kill\nwait-for 10000 /remote/state == \"disconnected\"\nsettle\n\
             cmd ferrum.remote.reconnect\nwait-for 30000 /remote/state == \"connected\"\nassert-state /remote/generation 2\nsettle\n\
             cmd workbench.action.chat.newChat {{\"agent\": \"claude-code\"}}\nsettle\n{}wait-for 60000 /agent/terminal/chats/1/state == \"running\"\nwait-for 20000 /agent/terminal/counts/snapshots == 3\nsettle\n\
             write-file {ws}/y.txt hi\n\
             cmd agent.test.history {{\"do\": \"open\", \"agent\": \"term:fake\", \"of\": \"firstTerminal\"}}\nsettle\nwait-for 20000 /agent/terminal/chats/0/shown == true\n\
             cmd agent.reviewLastTurn\nsettle\nwait 1500\nsettle\n",
            start_until("running"),
            pick(),
            ws = e.ws.display()
        ),
        &[("FERRUM_TEST_SERVER", w.to_str().unwrap())],
    );
    // the old chat: its last list stays, it is not refreshable; the new chat keeps its snapshot
    assert_eq!(review_paths(&st, 0), vec!["x.txt".to_string()], "{}", chat(&st, 0)["review"]);
    assert_eq!(chat(&st, 0)["reviewStale"], true, "{}", chat(&st, 0));
    // a stale snapshot is not one to compare with
    assert_eq!(chat(&st, 0)["reviewSnapshot"], false, "{}", chat(&st, 0));
    // the pane says why, over the last list; no Refresh
    assert_eq!(pane(&st)["status"], STALE, "{}", pane(&st));
    assert_eq!(pane(&st)["refresh"], Value::Null, "{}", pane(&st));
    assert_eq!(chat(&st, 1)["reviewSnapshot"], true, "{}", chat(&st, 1));
    assert_eq!(chat(&st, 1)["reviewStale"], false, "{}", chat(&st, 1));
    let s = recorded_sessions(&log);
    assert_eq!(s.len(), 2, "two connections");
    let snaps = snapshots_on(&s, 1);
    assert!(!snaps.is_empty(), "the new chat's snapshot was taken on the new connection");
    let new_slots: Vec<u32> = snaps.iter().map(|x| x.0).collect();
    for (_, compare, forget) in &snaps {
        assert_eq!(*compare, None, "a comparison crossed the reconnect: {snaps:?}");
        assert!(forget.iter().all(|f| new_slots.contains(f) && *f != new_slots[0]), "an old slot (or the new chat's) was released: {snaps:?}");
    }
}

/// a remote program's last title and notification, and the lost link right
/// after them, handled in one wake: the chat is lost and the title and the notification were
/// still taken (the signals in order, then the end).
#[test]
fn the_last_signals_before_a_lost_link_in_the_same_wake_are_kept() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\ntitle Last words title\nosc 9;last words\nread-key\n"));
    let (st, _) = run_remote(
        &e,
        &format!(
            "{}{WAIT_READY}blur\nchat-term-send x\nhold 3000\ncmd workbench.test.remote.kill\nhold 2000\nsettle\nwait-for 30000 /agent/terminal/chats/0/state == \"lost\"\nsettle\n",
            start_until("running")
        ),
        &[],
    );
    let c = chat(&st, 0);
    assert_eq!(c["state"], "lost", "{c}");
    assert_eq!(c["notice"], "last words", "{c}");
    assert_eq!(c["title"], "Last words title", "{c}");
}

// ---------------------------------------------------------------- in a scratch folder on a host

/// Cancel in the first-run dialog of a remote window, then Start Again: the dialog again (the
/// host's start goes through the same rule); nothing was opened on the server.
#[test]
fn cancel_then_start_again_on_a_host_asks_the_first_run_dialog_again() {
    let e = env();
    let (w, log) = recorder(&e);
    let (st, _) = run_remote(
        &e,
        &format!(
            "{}advance 500\nclick-at /modal/rects/1\nsettle\nwait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nsettle\ncmd workbench.action.chat.terminal.startAgain\nsettle\nwait-for 30000 /modal/message != null\nsettle\n",
            open_dialog()
        ),
        &[("FERRUM_TEST_SERVER", w.to_str().unwrap())],
    );
    assert_eq!(st["modal"]["message"], TITLE, "the first-run dialog again: {}", st["modal"]["message"]);
    assert_eq!(st["agent"]["terminal"]["confirm"]["shown"], 2);
    assert_eq!(st["agent"]["terminal"]["confirm"]["confirmed"], json!({}), "nothing approved");
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
    let (opens, _, _, _) = agent_traffic(&recorded(&log));
    assert_eq!(opens, 0, "nothing was opened on the host");
}

// ---------------------------------------------------------------- the Terminal entry on a host

/// The sentence of a server without `terminal-chat` (`ferrum_remote::term::NO_CHAT_CAPABILITY`).
const RECONNECT_TERMINAL: &str = "Reconnect to update the Ferrum server to use Terminal here.";
/// The lines that open the chat view and choose the Terminal entry (nothing waited for).
const PICK_SHELL: &str = "cmd workbench.action.chat.open\nsettle\ncmd agent.test.welcome {\"do\": \"pick\", \"agent\": \"term:_shell\"}\n";

/// Every `OpenTerminal` of `msgs`.
fn opens_of<'a>(msgs: impl IntoIterator<Item = &'a Msg>) -> Vec<&'a ferrum_remote_proto::msg::OpenTerminal> {
    msgs.into_iter().filter_map(|m| if let Msg::OpenTerminal(o) = m { Some(o) } else { None }).collect()
}

/// [`recorder`], and from the second connection on the server behaves as one without
/// `terminal-chat` (its debug switch: a protocol 19 server).
fn recorder_older_after_reconnect(e: &Env) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let log = e.dir.path().join("to-server");
    std::fs::create_dir_all(&log).unwrap();
    let w = e.dir.path().join("record-server-older");
    let (d, fifo) = (log.display(), e.dir.path().join("to-server-fifo").display().to_string());
    std::fs::write(&w, format!("#!/bin/sh\nn=$(ls '{d}' | wc -l)\nif [ \"$n\" -ge 1 ]; then FERRUM_SERVER_WITHOUT_CAPS=terminal-chat; export FERRUM_SERVER_WITHOUT_CAPS; fi\nrm -f '{fifo}'$n\nmkfifo '{fifo}'$n\nexec 3<&0\ntee '{d}/'$n.bin <&3 >'{fifo}'$n 3<&- &\nexec 3<&-\nexec '{}' \"$@\" <'{fifo}'$n\n", server_bin().display())).unwrap();
    std::fs::set_permissions(&w, std::fs::Permissions::from_mode(0o755)).unwrap();
    (w, log)
}

/// The user settings that make `/bin/sh -c <command>` the shell (links resolved).
fn sh_settings(command: &str) -> Value {
    let sh = std::fs::canonicalize("/bin/sh").expect("/bin/sh");
    json!({"terminal.integrated.shell.linux": sh.to_string_lossy(), "terminal.integrated.shellArgs.linux": ["-c", command]})
}

/// `mark` makes an empty file: wait for the file itself.
fn wait_exists(p: &Path) -> bool {
    let end = std::time::Instant::now() + DEADLINE;
    while std::time::Instant::now() < end {
        if p.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

#[test]
fn terminal_runs_the_hosts_shell_in_the_hosts_folder() {
    let e = shell_env();
    let (cwd, pid) = (e.dir.path().join("cwd"), e.dir.path().join("pid"));
    set_script(&e, &format!("cwd-to {}\npid-to {}\n{READY}read-key\n", cwd.display(), pid.display()));
    let (w, log) = recorder(&e);
    let (st, _) = run_remote(&e, &format!("{PICK_SHELL}{START_FAKE}{WAIT_READY}"), &[("FERRUM_TEST_SERVER", w.to_str().unwrap())]);
    let c = chat(&st, 0);
    assert_eq!((&c["state"], &c["agent"], &c["name"], &c["remote"]), (&json!("running"), &json!("term:_shell"), &json!("Terminal"), &json!(true)), "{c}");
    assert_eq!(wait_file(&cwd).unwrap().trim(), e.ws.to_string_lossy(), "the host's folder");
    let p: u64 = wait_file(&pid).unwrap().trim().parse().unwrap();
    assert_eq!(c["pid"], json!(p), "{c}");
    let msgs = recorded(&log);
    let opens = opens_of(&msgs);
    assert_eq!(opens.len(), 1, "{opens:?}");
    let o = opens[0];
    // exactly what a terminal in a chat is: no variable, no agent field
    let want = ferrum_remote_proto::msg::OpenTerminal {
        shell: Some(FAKE_TERM.into()),
        args: vec![e.fake_script.to_string_lossy().into_owned()],
        cwd: Some(ferrum_remote_proto::RemotePath::parse(&e.ws.to_string_lossy()).unwrap()),
        env: Vec::new(),
        cols: o.cols,
        rows: o.rows,
        scrollback: o.scrollback,
        osc52: 0,
        visibility: o.visibility,
        agent_host: 0,
        expect: None,
        gate: None,
        notify: true,
        expect_launch: Default::default(),
        chat: true,
        vault: None,
    };
    assert_eq!(o, &want);
    // the title: the host's name (`<where> — Terminal`)
    let id = c["id"].as_str().unwrap();
    let ix: Value = serde_json::from_str(&std::fs::read_to_string(e.state.join("chat-history.json")).expect("the chat index")).unwrap();
    let entry = ix["entries"].as_array().unwrap().iter().find(|x| x["id"] == id).cloned().unwrap_or_else(|| panic!("no entry: {ix}"));
    assert_eq!(entry["title"], "Ubuntu \u{2014} Terminal");
    no_canary(&st);
}

/// No user setting: nothing is named, and the server starts the host user's login shell
/// (`$SHELL` of the host: `/bin/sh` here) with the user's arguments.
#[test]
fn without_a_setting_the_host_users_login_shell_runs() {
    let e = shell_env_with(json!({"terminal.integrated.shell.linux": null, "terminal.integrated.shellArgs.linux": null}));
    let marker = e.dir.path().join("login-shell-ran");
    std::fs::write(&e.user, json!({"terminal.integrated.shellArgs.linux": ["-c", format!(": > {}; read x", marker.display())]}).to_string()).unwrap();
    let (w, log) = recorder(&e);
    let (st, _) = run_remote(&e, &format!("{PICK_SHELL}{START_FAKE}"), &[("FERRUM_TEST_SERVER", w.to_str().unwrap())]);
    assert_eq!(chat(&st, 0)["state"], "running", "{}", chat(&st, 0));
    assert!(wait_exists(&marker), "the host's login shell ran");
    let msgs = recorded(&log);
    let opens = opens_of(&msgs);
    assert_eq!(opens.len(), 1);
    assert_eq!((&opens[0].shell, opens[0].chat, opens[0].env.is_empty()), (&None, true, true), "{:?}", opens[0]);
}

#[test]
fn a_server_without_terminal_chat_says_reconnect_and_sends_nothing() {
    let e = shell_env();
    let mark = e.dir.path().join("mark");
    set_script(&e, &format!("mark {}\nread-key\n", mark.display()));
    let (w, log) = recorder(&e);
    let (st, _) = run_remote(
        &e,
        &format!("{PICK_SHELL}wait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nsettle\nwait 1000\nsettle\n"),
        &[("FERRUM_SERVER_WITHOUT_CAPS", "terminal-chat"), ("FERRUM_TEST_SERVER", w.to_str().unwrap())],
    );
    assert_eq!(chat(&st, 0)["error"], RECONNECT_TERMINAL, "{}", chat(&st, 0));
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
    // such a server would have started a plain terminal (the fake marks its start)
    assert!(!mark.exists(), "a process ran on the host");
    let msgs = recorded(&log);
    assert!(msgs.iter().any(|m| matches!(m, Msg::Hello(_))), "the stream was recorded");
    assert!(opens_of(&msgs).is_empty(), "a terminal was opened on the server");
}

#[test]
fn no_dialog_and_no_gate_on_a_host() {
    let e = shell_env();
    std::fs::create_dir_all(e.ws.join(".claude")).unwrap();
    std::fs::write(e.ws.join(".claude").join("settings.json"), "{\"hooks\": {}}").unwrap();
    std::fs::create_dir_all(e.ws.join(".gemini")).unwrap();
    std::fs::write(e.ws.join(".gemini/settings.json"), "{}\n").unwrap();
    std::fs::write(e.ws.join("AGENTS.md"), "Do things.\n").unwrap();
    let mark = e.dir.path().join("ran");
    set_script(&e, &format!("mark {}\nread-key\n", mark.display()));
    let (w, log) = recorder(&e);
    let (st, _) = run_remote(&e, &format!("{PICK_SHELL}{START_FAKE}settle\n"), &[("FERRUM_TEST_SERVER", w.to_str().unwrap())]);
    assert!(st["modal"].is_null() || st["modal"]["message"].is_null(), "a dialog: {}", st["modal"]);
    assert_eq!(st["agent"]["terminal"]["confirm"]["shown"], 0);
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 1);
    assert!(wait_exists(&mark), "the shell ran");
    let msgs = recorded(&log);
    assert!(!msgs.iter().any(|m| matches!(m, Msg::AgentScan(_))), "the folder was scanned for a gate");
    assert!(!msgs.iter().any(|m| matches!(m, Msg::AgentResolve(q) if q.program.terminal)), "a program was resolved");
    assert_eq!(opens_of(&msgs).len(), 1);
}

#[test]
fn a_lost_connection_ends_the_terminal_as_lost_and_the_host_process_dies() {
    let e = shell_env();
    let pid = e.dir.path().join("pid");
    set_script(&e, &format!("ignore-hup\npid-to {}\n{READY}wait-hup\nread-key\n", pid.display()));
    let (st, _) = run_remote(&e, &format!("{PICK_SHELL}{START_FAKE}{WAIT_READY}cmd workbench.test.remote.kill\nwait-for 30000 /agent/terminal/chats/0/state == \"lost\"\nsettle\n"), &[]);
    assert_eq!(chat(&st, 0)["state"], "lost");
    let p: u32 = wait_file(&pid).unwrap().trim().parse().unwrap();
    assert!(pid_gone(p, Duration::from_secs(5)), "the shell on the host died with the link");
}

/// (Requirement 5) The server's own environment holds the Vault address in three spellings,
/// another `FERRUM_` name and a plain canary name; its login profile exports one more. The shell
/// records the NAMES of its environment only: the plain one is there (so it inherited the
/// server's environment), no `FERRUM_` name in any case is.
#[test]
fn the_shell_on_a_host_has_no_ferrum_name() {
    let e = shell_env();
    let names = e.dir.path().join("names");
    std::fs::write(&e.user, sh_settings(&format!("env | sed 's/=.*//' > {}; echo names-done; read x", names.display())).to_string()).unwrap();
    std::fs::write(e.home.join(".profile"), "FERRUM_FROM_PROFILE=zq7canary-rc\nexport FERRUM_FROM_PROFILE\nZQ7_PROFILE_PLAIN=yes\nexport ZQ7_PROFILE_PLAIN\n").unwrap();
    let (st, _) = run_remote(
        &e,
        &format!("{PICK_SHELL}wait-for 30000 /chat/terminal/screen contains \"names-done\"\nsettle\n"),
        &[
            ("FERRUM_VAULT_URL", "http://127.0.0.1:9/zq7canary-vault"),
            ("ferrum_vault_url", "http://127.0.0.1:9/zq7canary-vault2"),
            ("Ferrum_Vault_Url", "http://127.0.0.1:9/zq7canary-vault3"),
            ("FERRUM_TEST_SOMETHING", "zq7canary-env"),
            ("ZQ7_PLAIN_NAME", "yes"),
        ],
    );
    let text = std::fs::read_to_string(&names).expect("the names");
    let got: Vec<&str> = text.lines().collect();
    assert!(got.contains(&"PATH") && got.contains(&"ZQ7_PLAIN_NAME"), "the recorder works and the server's environment is inherited: {got:?}");
    let ferrum: Vec<&&str> = got.iter().filter(|n| n.to_ascii_uppercase().starts_with("FERRUM_")).collect();
    assert!(ferrum.is_empty(), "FERRUM_ names reached the shell on the host: {ferrum:?}");
    assert!(!text.contains(CANARY));
    no_canary(&st);
}

/// (Requirement 3) Start Again after a reconnect opens one new terminal on the new connection:
/// nothing of the old channel is replayed.
#[test]
fn start_again_after_a_reconnect_opens_one_terminal_on_the_new_connection() {
    let e = shell_env();
    set_script(&e, &format!("{READY}read-key\n"));
    let (w, log) = recorder(&e);
    let (st, _) = run_remote(
        &e,
        &format!(
            "{PICK_SHELL}{START_FAKE}{WAIT_READY}cmd workbench.test.remote.kill\nwait-for 30000 /agent/terminal/chats/0/state == \"lost\"\nsettle\n\
             cmd ferrum.remote.reconnect\nwait-for 30000 /remote/state == \"connected\"\nassert-state /remote/generation 2\nsettle\n\
             cmd workbench.action.chat.terminal.startAgain\nwait-for 60000 /agent/terminal/counts/spawns == 2\nwait-for 30000 /agent/terminal/chats/0/state == \"running\"\nsettle\n"
        ),
        &[("FERRUM_TEST_SERVER", w.to_str().unwrap())],
    );
    assert_eq!(chat(&st, 0)["state"], "running", "{}", chat(&st, 0));
    let s = recorded_sessions(&log);
    assert_eq!(s.len(), 2, "two connections");
    for (n, sess) in s.iter().enumerate() {
        let opens = opens_of(sess.iter().map(|(_, m)| m));
        assert_eq!(opens.len(), 1, "connection {n}: {opens:?}");
        assert!(opens[0].chat, "connection {n}");
    }
}

/// (Requirement 3) The capability is asked again after a reconnect: the new server lacks
/// `terminal-chat`, so Start Again says to reconnect and nothing is sent to it.
#[test]
fn start_again_after_a_reconnect_to_an_older_server_sends_nothing() {
    let e = shell_env();
    let pid = e.dir.path().join("pid");
    set_script(&e, &format!("pid-to {}\n{READY}read-key\n", pid.display()));
    let (w, log) = recorder_older_after_reconnect(&e);
    let (st, _) = run_remote(
        &e,
        &format!(
            "{PICK_SHELL}{START_FAKE}{WAIT_READY}cmd workbench.test.remote.kill\nwait-for 30000 /agent/terminal/chats/0/state == \"lost\"\nsettle\n\
             cmd ferrum.remote.reconnect\nwait-for 30000 /remote/state == \"connected\"\nassert-state /remote/generation 2\nsettle\n\
             cmd workbench.action.chat.terminal.startAgain\nwait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nsettle\nwait 1000\nsettle\n"
        ),
        &[("FERRUM_TEST_SERVER", w.to_str().unwrap())],
    );
    assert_eq!(chat(&st, 0)["error"], RECONNECT_TERMINAL, "{}", chat(&st, 0));
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 1);
    let first: u32 = wait_file(&pid).unwrap().trim().parse().unwrap();
    assert!(pid_gone(first, Duration::from_secs(5)), "the first shell died with its link");
    let s = recorded_sessions(&log);
    assert_eq!(s.len(), 2, "two connections");
    assert_eq!(opens_of(s[0].iter().map(|(_, m)| m)).len(), 1, "the first server got the terminal");
    assert!(s[1].iter().any(|(_, m)| matches!(m, Msg::Hello(_))), "the second stream was recorded");
    assert!(opens_of(s[1].iter().map(|(_, m)| m)).is_empty(), "a terminal was opened on the older server");
}

// ---------------------------------------------------------------- Review for a host's Terminal

/// A fresh remote window, no AI chat before: the Terminal entry is the window's first chat. Its
/// "before" snapshot is taken on the host (beside the start), so Review lists what the shell made.
#[test]
fn review_lists_changes_when_terminal_is_the_first_chat_of_a_remote_window() {
    let e = shell_env();
    set_script(&e, &format!("{READY}read-key\n"));
    let (w, log) = recorder(&e);
    let (st, _) = run_remote(
        &e,
        &format!(
            "{PICK_SHELL}{START_FAKE}{WAIT_READY}wait-for 30000 /agent/terminal/counts/snapshots == 1\nsettle\n\
             write-file {ws}/made.txt hi\ncmd agent.reviewLastTurn\nwait-for 30000 /agent/terminal/counts/snapshots == 2\nsettle\n",
            ws = e.ws.display()
        ),
        &[("FERRUM_TEST_SERVER", w.to_str().unwrap())],
    );
    assert_eq!(chat(&st, 0)["state"], "running", "{}", chat(&st, 0));
    let p = review_paths(&st, 0);
    assert!(p.contains(&"made.txt".to_string()), "the file the shell made is listed: {}", chat(&st, 0)["review"]);
    assert_ne!(pane(&st)["status"], "No snapshot of the folder was taken for this chat.", "{}", pane(&st));
    // the folder was walked by the host's server, never on this machine
    let s = recorded_sessions(&log);
    assert!(!snapshots_on(&s, 0).is_empty(), "the host took the snapshot");
}

/// Start Again after a reconnect: the window's agent host channel went with the old connection and
/// nothing reopened it, so the start opens it before the snapshot of the new run is asked for.
#[test]
fn review_lists_changes_when_terminal_starts_again_after_a_reconnect() {
    let e = shell_env();
    set_script(&e, &format!("{READY}read-key\n"));
    let (w, log) = recorder(&e);
    let (st, _) = run_remote(
        &e,
        &format!(
            "{PICK_SHELL}{START_FAKE}{WAIT_READY}cmd workbench.test.remote.kill\nwait-for 30000 /agent/terminal/chats/0/state == \"lost\"\nsettle\n\
             cmd ferrum.remote.reconnect\nwait-for 30000 /remote/state == \"connected\"\nassert-state /remote/generation 2\nsettle\n\
             cmd workbench.action.chat.terminal.startAgain\nwait-for 60000 /agent/terminal/counts/spawns == 2\nwait-for 30000 /agent/terminal/chats/0/state == \"running\"\n{WAIT_READY}\
             wait-for 30000 /agent/terminal/chats/0/reviewSnapshot == true\nsettle\n\
             write-file {ws}/again.txt hi\ncmd agent.reviewLastTurn\nwait-for 30000 /agent/terminal/chats/0/review/rows/0/path contains \"again.txt\"\nsettle\n",
            ws = e.ws.display()
        ),
        &[("FERRUM_TEST_SERVER", w.to_str().unwrap())],
    );
    assert_eq!(chat(&st, 0)["state"], "running", "{}", chat(&st, 0));
    assert!(review_paths(&st, 0).contains(&"again.txt".to_string()), "the file the second run made is listed: {}", chat(&st, 0)["review"]);
    // the snapshot of the second run was taken on the second connection
    let s = recorded_sessions(&log);
    assert_eq!(s.len(), 2, "two connections");
    assert!(!snapshots_on(&s, 1).is_empty(), "the new connection's host took the snapshot");
}

/// As `output_that_arrives_while_idle_asks_for_a_frame` (term_agents_ui), for the shell on a host:
/// a frame of the host's terminal arrives while idle and a frame of the window is asked for.
#[test]
fn output_from_the_hosts_shell_while_idle_asks_for_a_frame() {
    let e = shell_env();
    set_script(&e, "print AAA\\n\nsleep 1500\nprint BBB\\n\nread-key\n");
    let (a, b) = (e.dir.path().join("a.json"), e.dir.path().join("b.json"));
    let _ = run_remote(&e, &format!("{PICK_SHELL}{START_FAKE}wait-for 30000 /chat/terminal/screen contains \"AAA\"\nsettle\ndump-state {}\nwait-for 20000 /chat/terminal/screen contains \"BBB\"\ndump-state {}\n", a.display(), b.display()), &[]);
    let (a, b): (Value, Value) = (serde_json::from_str(&std::fs::read_to_string(&a).unwrap()).unwrap(), serde_json::from_str(&std::fs::read_to_string(&b).unwrap()).unwrap());
    let (ra, rb) = (a["redraws"].as_u64().unwrap(), b["redraws"].as_u64().unwrap());
    assert!(rb > ra, "the output of the program came with no frame asked: redraws {ra} -> {rb}");
}
