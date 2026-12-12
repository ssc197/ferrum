//! End-to-end tests of the built-in Codex bridge: the real ACP client + runtime + policy,
//! the seam, the translator, and a fake `codex app-server` process built from the schema
//! shapes (`src/bin/fake_codex.rs`).

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use common::{Harness, MemHost};
use ferrum_agent::bridge::{self, BridgeKind, BridgeOptions};
use ferrum_agent::connection::{AgentConnection, ConnectionConfig, Waker};
use ferrum_agent::policy::{Policy, PolicyConfig, StdFs};
use ferrum_agent::protocol::{StopReason, ToolContent, ToolKind};
use ferrum_agent::runtime::{AgentRuntime, Choice, Purpose, RuntimeConfig, RuntimeEvent};
use ferrum_agent::transport::{EnvSpec, SpawnSpec, SpawnTarget};
use ferrum_text::oplog::AgentId;
use serde_json::{Value, json};

fn fake_codex() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake-codex"))
}

/// A harness whose agent is the fake `codex app-server` behind the Codex bridge.
fn start(script: Value) -> Harness {
    start_with(script, ConnectionConfig::default(), vec![])
}

fn start_with(script: Value, conn_cfg: ConnectionConfig, files: Vec<(&str, &str)>) -> Harness {
    start_full(script, conn_cfg, files, |_| {})
}

fn start_cfg(script: Value, tweak: impl FnOnce(&mut RuntimeConfig)) -> Harness {
    start_full(script, ConnectionConfig::default(), vec![], tweak)
}

fn start_full(script: Value, conn_cfg: ConnectionConfig, files: Vec<(&str, &str)>, tweak: impl FnOnce(&mut RuntimeConfig)) -> Harness {
    start_env(script, conn_cfg, files, vec![], tweak) // (the body moved to `start_env`, which also takes variables for the spawn)
}

/// [`start_full`] with `env` added to the connection's spawn (as the app's `EnvSpec.set`).
fn start_env(script: Value, conn_cfg: ConnectionConfig, files: Vec<(&str, &str)>, env: Vec<(&str, String)>, tweak: impl FnOnce(&mut RuntimeConfig)) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    for (n, c) in files {
        std::fs::write(root.join(n), c).unwrap();
    }
    let script_path = root.parent().unwrap().join("script.json");
    std::fs::write(&script_path, script.to_string().replace("$ROOT", &root.to_string_lossy())).unwrap();
    let log = root.parent().unwrap().join("native.log");
    let mut set: Vec<(std::ffi::OsString, std::ffi::OsString)> = vec![("FAKE_CODEX_SCRIPT".into(), script_path.clone().into()), ("FAKE_CODEX_LOG".into(), log.into())]; // (a binding, so `env` can be added)
    set.extend(env.into_iter().map(|(k, v)| (k.into(), v.into())));
    let spec = SpawnSpec {
        program: fake_codex(),
        args: vec![], // the bridge's launch args (app-server) come after the spec's own
        env: EnvSpec {
            inherit: true,
            set, // (the list built above, the same two entries plus `env`)
            remove: vec![],
        },
        cwd: root.clone(),
        target: SpawnTarget::Local,
        reaper: None,
        chosen_modes: Vec::new(),
    };
    let transport = bridge::spawn_native(BridgeKind::Codex, &spec, &BridgeOptions::default(), conn_cfg.max_message_bytes).unwrap();
    let wakes = Arc::new(AtomicU64::new(0));
    let w = wakes.clone();
    let waker: Waker = Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    });
    let conn = AgentConnection::start(transport, conn_cfg, waker).unwrap();
    let cfg = PolicyConfig {
        trusted: true,
        roots: vec![root.clone()],
        editor_dirs: vec![root.parent().unwrap().join("state")],
        home: Some(root.parent().unwrap().join("home")),
        ..Default::default()
    };
    let mut rc = RuntimeConfig::new(AgentId(7), "Codex");
    rc.preferred_mode = Some("ask".into());
    tweak(&mut rc);
    let rt = AgentRuntime::new(conn, Policy::new(cfg), Box::new(StdFs), rc);
    Harness { dir, root, rt, host: MemHost::default(), wakes, events: vec![], script: script_path }
}

/// What the fake received from the bridge, one JSON value per line.
fn native_log(h: &Harness) -> Vec<Value> {
    let p = h.root.parent().unwrap().join("native.log");
    std::fs::read_to_string(p).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

fn permission(h: &mut Harness) -> ferrum_agent::runtime::PermissionPrompt {
    match h.until("permission", Duration::from_secs(20), |e| matches!(e, RuntimeEvent::PermissionNeeded(_))) {
        RuntimeEvent::PermissionNeeded(p) => p,
        _ => unreachable!(),
    }
}

fn choose(h: &mut Harness, p: &ferrum_agent::runtime::PermissionPrompt, want: impl Fn(&Choice) -> bool) {
    let c = p.options.iter().find(|o| want(&o.choice)).unwrap().choice.clone();
    assert!(h.rt.answer(p.id, &c, None, &mut h.host));
}

fn allow_once(c: &Choice) -> bool {
    matches!(c, Choice::Agent { kind: ferrum_agent::protocol::PermissionKind::AllowOnce, .. })
}

fn reject(c: &Choice) -> bool {
    *c == Choice::Deny
}

fn decisions(h: &Harness) -> Vec<String> {
    native_log(h).iter().filter_map(|v| v.pointer("/result/decision").and_then(Value::as_str).map(str::to_string)).collect()
}

#[test]
fn prompt_streams_text_thoughts_plan_usage() {
    let mut h = start(json!({"turns": [[
        {"thought": "Thinking hard"},
        {"plan": [["Look", "completed"], ["Answer", "inProgress"]]},
        {"text": "Hello from Codex"},
        {"usage": [1200, 200000]}
    ]]}));
    let t0 = Instant::now();
    let sid = h.session();
    eprintln!("spawn to session ready: {:?}", t0.elapsed());
    let s = h.rt.session(&sid).unwrap();
    assert_eq!(s.mode.as_deref(), Some("ask"));
    assert_eq!(s.modes, vec!["read-only", "ask", "auto-edit", "auto-sandboxed"]);
    assert_eq!(h.rt.init().unwrap().version.as_deref(), Some("0.145.0"));
    h.rt.prompt_with(&sid, "hi", vec![json!({"type": "resource", "resource": {"uri": "file:///w/a.rs", "mimeType": "text/plain", "text": "fn a() {}"}})]).unwrap();
    match h.turn_end() {
        RuntimeEvent::TurnEnded { stop, error, .. } => assert_eq!((stop, error), (Some(StopReason::EndTurn), None)),
        _ => unreachable!(),
    }
    assert_eq!(h.agent_text(&sid), "Hello from Codex");
    let s = h.rt.session(&sid).unwrap();
    assert_eq!(s.plan.len(), 2);
    assert_eq!(s.plan[1].status, "in_progress");
    assert_eq!(s.usage, Some((1200, 200000)));
    assert!(s.transcript.iter().any(|t| matches!(t, ferrum_agent::runtime::TranscriptItem::Thought { text, .. } if text == "Thinking hard")));
    // what Codex was asked
    let log = native_log(&h);
    let ts = log.iter().find(|v| v["method"] == "thread/start").unwrap();
    assert_eq!(ts["params"]["sandbox"], "workspace-write");
    assert_eq!(ts["params"]["approvalPolicy"], "untrusted");
    assert!(ts["params"].get("config").is_none());
    let turn = log.iter().find(|v| v["method"] == "turn/start").unwrap();
    assert_eq!(turn["params"]["input"][0]["text"], "hi");
    assert!(turn["params"]["input"][1]["text"].as_str().unwrap().contains("fn a() {}"));
    assert_eq!(turn["params"]["sandboxPolicy"]["type"], "workspaceWrite");
    assert!(log.iter().all(|v| v.get("jsonrpc").is_none()), "the native protocol omits jsonrpc");
    assert_eq!(log[0]["params"]["clientInfo"]["name"], "ferrum");
}

#[test]
fn edit_with_approval_allow_then_deny() {
    let mut h = start_with(
        json!({"turns": [
            [{"edit": {"path": "a.txt", "new": "one\nTWO\n", "approve": true}}],
            [{"edit": {"path": "a.txt", "new": "one\nTHREE\n", "approve": true}}]
        ]}),
        ConnectionConfig::default(),
        vec![("a.txt", "one\ntwo\n")],
    );
    let sid = h.session();
    let a = h.path("a.txt");
    h.rt.prompt(&sid, "edit").unwrap();
    let p = permission(&mut h);
    assert!(p.agent_side);
    assert_eq!(p.options[p.default_option].choice, Choice::Deny, "safe default first");
    let always = p.options.iter().find(|o| matches!(o.choice, Choice::Agent { kind: ferrum_agent::protocol::PermissionKind::AllowAlways, .. })).unwrap();
    assert!(always.label.contains("rest of this Codex session"), "{}", always.label);
    // the card shows the item's own diff (same tool call id)
    let s = h.rt.session(&sid).unwrap();
    let (id, tc) = s.tool_calls.iter().next().unwrap();
    assert!(id.starts_with("call-"));
    assert_eq!(tc.kind, Some(ToolKind::Edit));
    assert!(matches!(&tc.content.as_ref().unwrap()[0], ToolContent::Diff { old_text: Some(o), new_text, path, .. } if o == "one\ntwo\n" && new_text == "one\nTWO\n" && path == &a));
    choose(&mut h, &p, allow_once);
    h.turn_end();
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "one\nTWO\n");
    // second turn: deny
    h.rt.prompt(&sid, "again").unwrap();
    let p = permission(&mut h);
    choose(&mut h, &p, reject);
    h.turn_end();
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "one\nTWO\n", "declined: unchanged");
    assert_eq!(decisions(&h), vec!["accept", "decline"]);
    let s = h.rt.session(&sid).unwrap();
    assert_eq!(s.tool_calls.len(), 2);
    assert!(s.tool_calls.values().all(|t| t.status.as_ref().is_some_and(|s| s.is_final())));
}

#[test]
fn command_with_approval() {
    let mut h = start(json!({"turns": [[
        {"command": "echo hi", "output": "hi\n", "exit": 0, "approve": true},
        {"command": "rm -rf build", "approve": true}
    ]]}));
    let sid = h.session();
    h.rt.prompt(&sid, "run").unwrap();
    let p = permission(&mut h);
    assert!(p.dangerous, "commands are flagged");
    choose(&mut h, &p, allow_once);
    let p = permission(&mut h);
    choose(&mut h, &p, reject);
    h.turn_end();
    assert_eq!(decisions(&h), vec!["accept", "decline"]);
    let s = h.rt.session(&sid).unwrap();
    let ran = s.tool_calls.values().find(|t| t.title.as_deref() == Some("Run echo hi")).unwrap();
    assert_eq!(ran.kind, Some(ToolKind::Execute));
    assert!(ran.content.as_ref().unwrap().iter().any(|c| matches!(c, ToolContent::Content(b) if b.text().contains("hi\n(exit code 0)"))));
    let declined = s.tool_calls.values().find(|t| t.title.as_deref() == Some("Run rm -rf build")).unwrap();
    assert_eq!(declined.status, Some(ferrum_agent::protocol::ToolStatus::Failed));
}

#[test]
fn cancel_mid_turn_and_while_asking() {
    let mut h = start(json!({"turns": [
        [{"text": "working"}, {"wait_cancel": true}, {"text": "never"}],
        [{"command": "make", "approve": true}, {"text": "never"}]
    ]}));
    let sid = h.session();
    h.rt.prompt(&sid, "long").unwrap();
    // cancel only once the turn is really running: the fake has streamed its first text and
    // now waits for the interrupt (a SessionChanged alone can be the prompt's own echo, and
    // an interrupt sent before `turn/start` reached the agent is a different scenario)
    let end = Instant::now() + Duration::from_secs(120);
    while !h.agent_text(&sid).contains("working") {
        assert!(Instant::now() < end, "the turn never started streaming");
        h.until("text", Duration::from_secs(120), |e| matches!(e, RuntimeEvent::SessionChanged { .. }));
    }
    h.rt.cancel(&sid);
    match h.turn_end() {
        RuntimeEvent::TurnEnded { stop, .. } => assert_eq!(stop, Some(StopReason::Cancelled)),
        _ => unreachable!(),
    }
    assert!(!h.agent_text(&sid).contains("never"));
    // cancel while a permission is pending: Codex gets `cancel`, then the interrupt
    h.rt.prompt(&sid, "build").unwrap();
    permission(&mut h);
    h.rt.cancel(&sid);
    match h.turn_end() {
        RuntimeEvent::TurnEnded { stop, .. } => assert_eq!(stop, Some(StopReason::Cancelled)),
        _ => unreachable!(),
    }
    assert_eq!(decisions(&h), vec!["cancel"]);
    let log = native_log(&h);
    assert_eq!(log.iter().filter(|v| v["method"] == "turn/interrupt").count(), 2);
}

#[test]
fn not_logged_in_asks_to_run_codex_login() {
    let mut h = start(json!({"logged_in": false}));
    h.ready();
    let root = h.root.clone();
    h.rt.new_session(&root, Purpose::Chat).unwrap();
    match h.until("fail", Duration::from_secs(20), |e| matches!(e, RuntimeEvent::SessionFailed { .. })) {
        RuntimeEvent::SessionFailed { error, .. } => assert!(error.contains("sign in"), "{error}"), // (the session's events name their extras)
        _ => unreachable!(),
    }
    assert!(native_log(&h).iter().all(|v| v["method"] != "thread/start"));
}

#[test]
fn unknown_and_broken_messages_are_survived() {
    let mut h = start(json!({"turns": [[
        {"raw": "this is not json"},
        {"raw": "{\"method\":\"brand/newThing\",\"params\":{\"x\":1}}"},
        {"raw": "{\"id\":999999,\"result\":{}}"},
        {"raw": "[1,2,3]"},
        {"request": "item/tool/call"},
        {"request": "totally/unknown"},
        {"text": "still fine"}
    ]]}));
    let sid = h.session();
    h.rt.prompt(&sid, "x").unwrap();
    match h.turn_end() {
        RuntimeEvent::TurnEnded { stop, .. } => assert_eq!(stop, Some(StopReason::EndTurn)),
        _ => unreachable!(),
    }
    assert_eq!(h.agent_text(&sid), "still fine");
    let errs = native_log(&h).iter().filter(|v| v.get("error").is_some()).count();
    assert_eq!(errs, 2, "unknown server requests get a JSON-RPC error");
    assert!(native_log(&h).iter().all(|v| v.pointer("/result/decision").is_none()));
}

#[test]
fn exit_mid_turn_ends_the_turn_with_an_error() {
    let mut h = start(json!({"turns": [[{"command": "sleep 100"}, {"crash": 7}]]}));
    let sid = h.session();
    h.rt.prompt(&sid, "x").unwrap();
    match h.turn_end() {
        RuntimeEvent::TurnEnded { error, stop, .. } => {
            assert_eq!(stop, None);
            let e = error.unwrap();
            assert!(e.contains("exited during the turn") && e.contains("exit code 7"), "{e}");
        }
        _ => unreachable!(),
    }
    let ex = h.until("exit", Duration::from_secs(10), |e| matches!(e, RuntimeEvent::AgentExited { .. }));
    assert!(matches!(ex, RuntimeEvent::AgentExited { expected: false, info } if info.code == Some(7)));
}

#[test]
fn version_outside_the_tested_range() {
    let mut h = start(json!({"version": "0.199.0", "turns": [[{"text": "ok"}]]}));
    let sid = h.session();
    let n = h.until("notice", Duration::from_secs(10), |e| matches!(e, RuntimeEvent::Notice(_)));
    assert!(matches!(&n, RuntimeEvent::Notice(t) if t.contains("Codex 0.199.0 has not been tested with this Ferrum")), "{n:?}");
    h.rt.prompt(&sid, "x").unwrap();
    h.turn_end();
    assert_eq!(h.agent_text(&sid), "ok");
    // a required method missing: a clear failure, not a hang
    let mut h = start(json!({"version": "0.199.0", "missing": ["thread/start"]}));
    h.ready();
    let root = h.root.clone();
    h.rt.new_session(&root, Purpose::Chat).unwrap();
    match h.until("fail", Duration::from_secs(20), |e| matches!(e, RuntimeEvent::SessionFailed { .. })) {
        RuntimeEvent::SessionFailed { error, .. } => assert!(error.contains("does not support `thread/start`"), "{error}"), // (the session's events name their extras)
        _ => unreachable!(),
    }
}

#[test]
fn mode_change_applies_from_the_next_turn() {
    let mut h = start(json!({"turns": [[{"text": "a"}], [{"text": "b"}]]}));
    let sid = h.session();
    h.rt.prompt(&sid, "1").unwrap();
    h.turn_end();
    h.rt.set_mode(&sid, "read-only");
    h.until("mode", Duration::from_secs(10), |e| matches!(e, RuntimeEvent::ModeChanged { .. }));
    h.rt.prompt(&sid, "2").unwrap();
    h.turn_end();
    let turns: Vec<Value> = native_log(&h).into_iter().filter(|v| v["method"] == "turn/start").collect();
    assert_eq!(turns[0]["params"]["approvalPolicy"], "untrusted");
    assert_eq!(turns[1]["params"]["approvalPolicy"], "on-request");
    assert_eq!(turns[1]["params"]["sandboxPolicy"]["type"], "readOnly");
    // never full access
    h.rt.set_mode(&sid, "danger-full-access");
    let n = h.until("refused", Duration::from_secs(10), |e| matches!(e, RuntimeEvent::Notice(_)));
    assert!(matches!(n, RuntimeEvent::Notice(t) if t.contains("did not switch")));
}

#[test]
fn floods_of_deltas_are_bounded() {
    let cfg = ConnectionConfig { max_queue_bytes: 256 * 1024, ..Default::default() };
    let mut h = start_with(json!({"turns": [[{"flood": 30000}, {"output_flood": 5000}]]}), cfg, vec![]);
    let sid = h.session();
    let w0 = h.wakes.load(Ordering::SeqCst);
    h.rt.prompt(&sid, "flood").unwrap();
    h.turn_end();
    assert_eq!(h.agent_text(&sid).len(), 60_000);
    let st = h.rt.connection().stats();
    assert!(st.queue_peak_bytes <= 256 * 1024 + 64 * 1024, "{st:?}");
    let wakes = h.wakes.load(Ordering::SeqCst) - w0;
    assert!(wakes < 2000, "wakes {wakes}");
}

/// Voluntary + involuntary context switches of every thread of `pid`.
fn ctx_switches(pid: u32) -> u64 {
    let mut n = 0;
    if let Ok(rd) = std::fs::read_dir(format!("/proc/{pid}/task")) {
        for t in rd.flatten() {
            if let Ok(s) = std::fs::read_to_string(t.path().join("status")) {
                for l in s.lines() {
                    if l.starts_with("voluntary_ctxt_switches") || l.starts_with("nonvoluntary_ctxt_switches") {
                        n += l.split_whitespace().nth(1).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
                    }
                }
            }
        }
    }
    n
}

fn threads_named(prefix: &str) -> usize {
    std::fs::read_dir("/proc/self/task")
        .map(|rd| rd.flatten().filter(|t| std::fs::read_to_string(t.path().join("comm")).is_ok_and(|c| c.starts_with(prefix))).count())
        .unwrap_or(0)
}

/// Idle: no wakes, no reads, the bridge thread and the native process stay blocked.
#[test]
fn idle_bridged_session_causes_zero_wakeups() {
    let mut h = start(json!({"turns": [[{"text": "hi"}]]}));
    let sid = h.session();
    h.rt.prompt(&sid, "x").unwrap();
    h.turn_end();
    // let the rate-limited trailing wake of the turn's last events pass
    let _ = h.rt.poll_blocking(&mut h.host, Duration::from_millis(200));
    assert!(threads_named("bridge-read") >= 1);
    let pid = h.rt.connection().supervisor().unwrap().pid().unwrap();
    let w0 = h.wakes.load(Ordering::SeqCst);
    let s0 = h.rt.connection().stats();
    let c0 = ctx_switches(pid);
    // wait for events that must not come (not a sleep: returns at once if one arrives)
    let evs = h.rt.poll_blocking(&mut h.host, Duration::from_millis(1500));
    assert!(evs.is_empty(), "{evs:?}");
    let s1 = h.rt.connection().stats();
    assert_eq!(h.wakes.load(Ordering::SeqCst), w0, "no wake while idle");
    assert_eq!(s1.ticks, s0.ticks, "the timer thread stays blocked");
    assert_eq!(s1.messages_in, s0.messages_in);
    assert!(ctx_switches(pid) - c0 <= 2, "the native process stays blocked");
}

#[test]
fn launch_args_are_the_bridges() {
    let spec = SpawnSpec {
        program: "/opt/codex".into(),
        args: vec!["/opt/lib/codex.js".into()],
        env: EnvSpec::default(),
        cwd: "/w".into(),
        target: SpawnTarget::Local,
        reaper: None,
        chosen_modes: Vec::new(),
    };
    // the spec's own args (an interpreted script) stay first
    let s = bridge::native_spawn_spec(BridgeKind::Codex, spec);
    assert_eq!(s.args, vec![std::ffi::OsString::from("/opt/lib/codex.js"), std::ffi::OsString::from("app-server")]);
    assert_eq!(s.program, Path::new("/opt/codex"));
}

const OLD: &str = "019a0000-0000-7000-8000-0000000000aa";
const OTHER: &str = "019a0000-0000-7000-8000-0000000000bb";

fn history_script() -> Value {
    json!({"turns": [[{"text": "Continued"}]], "threads": [
        {"id": OLD, "cwd": "$ROOT", "name": null, "preview": "old question", "createdAt": 100, "updatedAt": 200, "ephemeral": false,
         "turns": [{"id": "t", "status": "completed", "items": [
            {"type": "userMessage", "id": "u", "content": [{"type": "text", "text": "old question"}]},
            {"type": "agentMessage", "id": "m", "text": "old answer"}]}]},
        {"id": OTHER, "cwd": "/somewhere/else", "preview": "not ours", "createdAt": 1, "updatedAt": 2, "turns": []}
    ]})
}

fn ext(h: &mut Harness, params: Value) -> Result<Value, String> {
    let r = h.rt.ext_request(ferrum_agent::bridge::HISTORY_METHOD, params);
    match h.until("history answer", Duration::from_secs(20), |e| matches!(e, RuntimeEvent::ExtDone { req, .. } if *req == r.0)) {
        RuntimeEvent::ExtDone { result, .. } => result,
        _ => unreachable!(),
    }
}

/// Chat history through the bridge: `_ferrum/history` lists this folder's threads only
/// (`thread/list {cwd}`), reads one (`thread/read`, refused for another folder's thread),
/// `session/resume` continues it with `thread/resume` (the transcript given by the
/// caller) and the next prompt goes to that thread; delete is `thread/delete`.
#[test]
fn history_list_read_resume_delete() {
    let mut h = start(history_script());
    h.ready();
    let cwd = h.root.to_string_lossy().into_owned();
    let l = ferrum_agent::history::Listing::from_json(&ext(&mut h, json!({"op": "list", "cwd": cwd})).unwrap());
    assert_eq!(l.items.iter().map(|s| (s.id.as_str(), s.title.as_str())).collect::<Vec<_>>(), vec![(OLD, "old question")]);
    let t = ferrum_agent::history::Transcript::from_json(&ext(&mut h, json!({"op": "read", "sessionId": OLD, "cwd": cwd})).unwrap());
    assert_eq!(t.items.len(), 2, "{t:?}");
    assert!(ext(&mut h, json!({"op": "read", "sessionId": OTHER, "cwd": cwd})).is_err(), "another folder's thread");
    assert!(ext(&mut h, json!({"op": "read", "sessionId": "../x", "cwd": cwd})).is_err());
    // resume with the transcript read above
    let prior = ferrum_agent::runtime::SessionState::restored(OLD, &h.root, Some("old question"), &t.items, 1 << 20);
    let root = h.root.clone();
    h.rt.resume_session(&root, Purpose::Chat, prior).unwrap();
    let sid = match h.until("resumed", Duration::from_secs(20), |e| matches!(e, RuntimeEvent::SessionReady { .. } | RuntimeEvent::SessionFailed { .. })) {
        RuntimeEvent::SessionReady { session, .. } => session, // (the session's events name their extras)
        e => panic!("{e:?}"),
    };
    assert_eq!(sid, OLD);
    assert_eq!(h.rt.session(&sid).unwrap().transcript.len(), 2, "the past messages are the session's transcript");
    h.rt.prompt(&sid, "go on").unwrap();
    h.turn_end();
    assert!(h.agent_text(&sid).contains("Continued"));
    let log = native_log(&h);
    let rs = log.iter().find(|v| v["method"] == "thread/resume").expect("thread/resume sent");
    assert_eq!(rs["params"]["threadId"], OLD);
    assert_eq!(rs["params"]["approvalPolicy"], "untrusted", "resumed in the asking mode");
    assert!(log.iter().any(|v| v["method"] == "turn/start" && v["params"]["threadId"] == OLD));
    assert!(!log.iter().any(|v| v["method"] == "thread/start"));
    // an open chat is not deleted; another is
    assert!(ext(&mut h, json!({"op": "delete", "sessionId": OLD})).is_err());
    assert!(ext(&mut h, json!({"op": "delete", "sessionId": OTHER})).is_ok());
}

// ---------------------------------------------------------------------- slash commands

fn command(h: &mut Harness, sid: &str, name: &str) -> Result<Value, String> {
    let r = h.rt.ext_request(ferrum_agent::slash::COMMAND_METHOD, json!({ "sessionId": sid, "command": name }));
    match h.until("command answer", Duration::from_secs(20), |e| matches!(e, RuntimeEvent::ExtDone { req, .. } if *req == r.0)) {
        RuntimeEvent::ExtDone { result, .. } => result,
        _ => unreachable!(),
    }
}

fn skills_script() -> Value {
    json!({"skills": [
        {"name": "pdf", "description": "Fill PDF forms", "path": "/home/u/.agents/skills/pdf/SKILL.md", "scope": "user", "enabled": true},
        {"name": "release", "description": "Ship it", "path": "$ROOT/.agents/skills/release/SKILL.md", "scope": "repo", "enabled": true},
        {"name": "off", "description": "Turned off", "path": "/home/u/.agents/skills/off/SKILL.md", "scope": "user", "enabled": false},
        {"name": "bad name;rm", "description": "x", "path": "/x/SKILL.md", "scope": "user", "enabled": true}
    ]})
}

/// `/usage` is `account/rateLimits/read` (a card, no turn), `/status` the
/// bridge's own facts.
#[test]
fn slash_usage_reads_the_account_rate_limits_and_status_is_local() {
    let mut h = start(json!({"rate_limits": {"rateLimits": {"limitId": "codex", "primary": {"usedPercent": 7, "windowDurationMins": 300, "resetsAt": 1798014361}, "secondary": {"usedPercent": 40, "windowDurationMins": 10080, "resetsAt": null}, "credits": {"hasCredits": false, "unlimited": false, "balance": null}, "planType": "plus"}, "rateLimitsByLimitId": null}}));
    let sid = h.session();
    let c = command(&mut h, &sid, "usage").expect("usage").to_string();
    assert!(c.contains("plus") && c.contains("7% used") && c.contains("40% used") && c.contains("5-hour window"), "{c}");
    assert!(native_log(&h).iter().any(|v| v["method"] == "account/rateLimits/read"));
    let st = command(&mut h, &sid, "status").expect("status").to_string();
    assert!(st.contains("0.145.0") && st.contains("Manual") && st.contains(&sid), "{st}");
    assert!(command(&mut h, &sid, "doctor").is_err());
    assert!(h.rt.turns().is_empty(), "no turn");
    assert!(!native_log(&h).iter().any(|v| v["method"] == "turn/start"));
}

#[test]
fn slash_usage_on_a_codex_without_the_method_says_so() {
    let mut h = start(json!({"missing": ["account/rateLimits/read"]}));
    let sid = h.session();
    let e = command(&mut h, &sid, "usage").unwrap_err();
    assert!(e.contains("account/rateLimits/read"), "{e}");
}

/// Codex's skills (`skills/list`) are the session's commands; a project (`repo`) skill is
/// marked so the app lists it only behind the folder's switch; a skill turned off in Codex
/// and a name a command cannot have are not listed.
#[test]
fn slash_codex_skills_are_reported_as_commands() {
    let mut h = start(skills_script());
    let sid = h.session();
    let end = Instant::now() + Duration::from_secs(10);
    while h.rt.session(&sid).unwrap().commands.is_empty() && Instant::now() < end {
        let ev = h.rt.poll_blocking(&mut h.host, Duration::from_millis(100));
        h.events.extend(ev);
    }
    let c = h.rt.session(&sid).unwrap().commands.clone();
    let names: Vec<&str> = c.iter().map(|x| x.name.as_str()).collect();
    assert_eq!(names, ["pdf", "release"], "{c:?}");
    assert!(c.iter().all(|x| x.skill));
    assert!(!c[0].project && c[1].project);
    let sl = native_log(&h).into_iter().find(|v| v["method"] == "skills/list").expect("skills/list asked");
    assert_eq!(sl["params"]["cwds"][0], json!(h.root.to_string_lossy()));
}

/// `/pdf <text>` goes to Codex as its `skill` input; a project skill only with the folder's
/// switch on (otherwise it stays text); an unknown `/word` stays text.
#[test]
fn slash_a_codex_skill_is_sent_as_codex_skill_input() {
    let mut h = start(json!({"skills": skills_script()["skills"], "turns": [[{"text": "a"}], [{"text": "b"}], [{"text": "c"}]]}));
    let sid = h.session();
    h.rt.prompt(&sid, "/pdf fill the form").unwrap();
    h.turn_end();
    h.rt.prompt(&sid, "/release now").unwrap();
    h.turn_end();
    h.rt.prompt(&sid, "/nothing here").unwrap();
    h.turn_end();
    let turns: Vec<Value> = native_log(&h).into_iter().filter(|v| v["method"] == "turn/start").collect();
    assert_eq!(turns[0]["params"]["input"][0], json!({"type": "skill", "name": "pdf", "path": "/home/u/.agents/skills/pdf/SKILL.md"}));
    assert_eq!(turns[0]["params"]["input"][1]["text"], "fill the form");
    assert_eq!(turns[1]["params"]["input"][0]["text"], "/release now", "a project skill without the switch is text");
    assert_eq!(turns[2]["params"]["input"][0]["text"], "/nothing here");
}

#[test]
fn slash_a_project_skill_is_sent_as_skill_with_the_switch_on() {
    let mut h = start_cfg(json!({"skills": skills_script()["skills"], "turns": [[{"text": "a"}]]}), |rc| rc.project_skills = true);
    let sid = h.session();
    h.rt.prompt(&sid, "/release").unwrap();
    h.turn_end();
    let turn = native_log(&h).into_iter().find(|v| v["method"] == "turn/start").unwrap();
    assert_eq!(turn["params"]["input"][0]["type"], "skill");
    assert_eq!(turn["params"]["input"][0]["name"], "release");
}

/// `/compact` is `thread/compact/start` and runs as a turn (Codex compacts in a turn of
/// its own: `turn/started`, a `contextCompaction` item, `turn/completed`; checked live with
/// codex-cli 0.145.0); nothing is sent as a prompt.
#[test]
fn slash_compact_is_thread_compaction_as_a_turn() {
    let mut h = start(json!({}));
    let sid = h.session();
    h.rt.prompt(&sid, "/compact").unwrap();
    match h.turn_end() {
        RuntimeEvent::TurnEnded { stop, error, .. } => assert_eq!((stop, error), (Some(StopReason::EndTurn), None)),
        _ => unreachable!(),
    }
    let log = native_log(&h);
    assert!(log.iter().any(|v| v["method"] == "thread/compact/start" && v["params"]["threadId"] == json!(sid)));
    assert!(!log.iter().any(|v| v["method"] == "turn/start"), "not a prompt");
    assert!(h.agent_text(&sid).contains("compacted"), "{}", h.agent_text(&sid));
}

/// `/review` is `review/start` on the thread (uncommitted changes; `/review <text>`: custom
/// instructions), inline: the review's turn streams like any turn and its commands ask
/// through the normal approvals.
#[test]
fn slash_review_is_review_start_and_its_commands_still_ask() {
    let mut h = start(json!({"review": [{"command": "git diff", "output": "diff", "exit": 0, "approve": true}], "review_text": "Looks good: one nit in a.rs"}));
    let sid = h.session();
    h.rt.prompt(&sid, "/review").unwrap();
    let p = permission(&mut h);
    choose(&mut h, &p, reject);
    h.turn_end();
    assert!(h.agent_text(&sid).contains("one nit"), "{}", h.agent_text(&sid));
    assert_eq!(decisions(&h), ["decline"], "the review's command asked and was declined");
    let log = native_log(&h);
    let r = log.iter().find(|v| v["method"] == "review/start").expect("review/start");
    assert_eq!(r["params"]["target"], json!({"type": "uncommittedChanges"}));
    assert_eq!(r["params"]["delivery"], "inline");
    h.rt.prompt(&sid, "/review only the parser").unwrap();
    let p = permission(&mut h);
    choose(&mut h, &p, reject);
    h.turn_end();
    let r: Vec<Value> = native_log(&h).into_iter().filter(|v| v["method"] == "review/start").collect();
    assert_eq!(r[1]["params"]["target"], json!({"type": "custom", "instructions": "only the parser"}));
}

/// `review/start` takes no approval policy: Codex uses the one the thread last got. A
/// review is refused while that one is LESS restrictive than the chat's current mode (the
/// user switched to a mode that asks more since the last turn): it would bypass the mode.
#[test]
fn slash_review_never_runs_under_a_looser_policy_than_the_mode() {
    let mut h = start(json!({"turns": [[{"text": "a"}], [{"text": "b"}]], "review": [], "review_text": "ok"}));
    let sid = h.session();
    h.rt.set_mode(&sid, "auto-edit");
    h.until("mode", Duration::from_secs(10), |e| matches!(e, RuntimeEvent::ModeChanged { .. }));
    h.rt.prompt(&sid, "1").unwrap();
    h.turn_end();
    h.rt.set_mode(&sid, "ask");
    h.until("mode", Duration::from_secs(10), |e| matches!(e, RuntimeEvent::ModeChanged { .. }));
    h.rt.prompt(&sid, "/review").unwrap();
    match h.turn_end() {
        RuntimeEvent::TurnEnded { error: Some(e), .. } => assert!(e.contains("Manual"), "{e}"),
        other => panic!("refused expected: {other:?}"),
    }
    assert!(!native_log(&h).iter().any(|v| v["method"] == "review/start"));
    // after a turn in Ask the thread has Ask: the review runs
    h.rt.prompt(&sid, "2").unwrap();
    h.turn_end();
    h.rt.prompt(&sid, "/review").unwrap();
    h.turn_end();
    assert!(native_log(&h).iter().any(|v| v["method"] == "review/start"));
}

/// `/model` for Codex: the bridge offers Codex's models (`model/list`, hidden ones left out)
/// as the session's model option; a choice is sent with the next `turn/start` (`model`),
/// an unknown value is refused.
#[test]
fn slash_model_codex_models_are_a_config_option_applied_from_the_next_turn() {
    let mut h = start(json!({"models": [
        {"id": "gpt-test", "model": "gpt-test", "displayName": "GPT Test", "description": "d", "hidden": false, "isDefault": true},
        {"id": "gpt-mini", "model": "gpt-mini", "displayName": "GPT Mini", "description": "d", "hidden": false, "isDefault": false},
        {"id": "internal", "model": "internal", "displayName": "Hidden", "description": "d", "hidden": true, "isDefault": false}
    ], "turns": [[{"text": "a"}], [{"text": "b"}]]}));
    let sid = h.session();
    h.rt.prompt(&sid, "1").unwrap();
    h.turn_end();
    let opt = h.rt.session(&sid).unwrap().config_options.iter().find(|o| o.id == "model").cloned().expect("a model option");
    let vals: Vec<&str> = opt.values.iter().map(|(v, _)| v.as_str()).collect();
    assert_eq!(vals, ["gpt-test", "gpt-mini"]);
    assert_eq!(opt.current.as_deref(), Some("gpt-test"));
    h.rt.set_config_option(&sid, "model", "gpt-mini");
    h.rt.prompt(&sid, "2").unwrap();
    h.turn_end();
    let turns: Vec<Value> = native_log(&h).into_iter().filter(|v| v["method"] == "turn/start").collect();
    assert!(turns[0]["params"].get("model").is_none(), "no model until one is chosen");
    assert_eq!(turns[1]["params"]["model"], "gpt-mini");
    assert_eq!(h.rt.session(&sid).unwrap().config_options.iter().find(|o| o.id == "model").and_then(|o| o.current.clone()).as_deref(), Some("gpt-mini"));
    h.rt.set_config_option(&sid, "model", "internal");
    let n = h.until("refused", Duration::from_secs(10), |e| matches!(e, RuntimeEvent::Notice(_)));
    assert!(matches!(n, RuntimeEvent::Notice(_)));
}

/// The effort picker for Codex: the option comes from `model/list` (`supportedReasoningEfforts`);
/// a pick goes with the next `turn/start` as `effort`; Default sends no field; a model
/// without levels offers none.
#[test]
fn effort_option_from_model_list_goes_with_turn_start() {
    let eff = |l: &str| json!({"reasoningEffort": l, "description": "d"});
    let mut h = start(json!({"models": [
        {"id": "gpt-test", "model": "gpt-test", "displayName": "GPT Test", "description": "d", "hidden": false, "isDefault": true,
         "supportedReasoningEfforts": [eff("low"), eff("medium"), eff("high")], "defaultReasoningEffort": "medium"},
        {"id": "gpt-mini", "model": "gpt-mini", "displayName": "GPT Mini", "description": "d", "hidden": false, "isDefault": false}
    ], "turns": [[{"text": "a"}], [{"text": "b"}], [{"text": "c"}]]}));
    let sid = h.session();
    h.rt.prompt(&sid, "1").unwrap();
    h.turn_end();
    let opt = h.rt.session(&sid).unwrap().config_options.iter().find(|o| o.id == "effort").cloned().expect("an effort option");
    let vals: Vec<&str> = opt.values.iter().map(|(v, _)| v.as_str()).collect();
    assert_eq!(vals, ["default", "low", "medium", "high"]);
    assert_eq!(opt.current.as_deref(), Some("default"));
    h.rt.set_config_option(&sid, "effort", "high");
    h.rt.prompt(&sid, "2").unwrap();
    h.turn_end();
    h.rt.set_config_option(&sid, "model", "gpt-mini");
    h.rt.prompt(&sid, "3").unwrap();
    h.turn_end();
    let turns: Vec<Value> = native_log(&h).into_iter().filter(|v| v["method"] == "turn/start").collect();
    assert!(turns[0]["params"].get("effort").is_none());
    assert_eq!(turns[1]["params"]["effort"], "high");
    // the model without levels: the option is gone and the old level is not sent again
    assert!(h.rt.session(&sid).unwrap().config_options.iter().all(|o| o.id != "effort"));
    assert_ne!(turns[2]["params"]["effort"], "high");
}

// ---------------------------------------------------------------- the Vault address

use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use ferrum_agent::runtime::{SessionExtras, VAULT_NOTE_SLICE_1};

/// The test's token: of the exact shape (`launchguard::vault_url_port`), holding a needle word.
const QTOKEN: &str = "zq7leakzq7leakzq7leakzq7leakzq7leakzq7leakA";
/// A token of the exact shape for an address the test process itself holds (an inherited one).
const STALE_TOKEN: &str = "zq7staleZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ";

/// A small HTTP server on `127.0.0.1` the test starts itself: each connection's request head
/// is recorded and answered `200` with `answer`. Stopped and joined when dropped.
struct Served {
    port: u16,
    got: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Served {
    fn start(answer: &'static str) -> Served {
        use std::io::{Read, Write};
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let got = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (g, st) = (got.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            for c in l.incoming() {
                if st.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut c) = c else { continue };
                let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                    match c.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&buf[..n]),
                    }
                }
                g.lock().unwrap().push(String::from_utf8_lossy(&raw).into_owned());
                let _ = c.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{answer}", answer.len()).as_bytes());
                let _ = c.shutdown(std::net::Shutdown::Both);
            }
        });
        Served { port, got, stop, thread: Some(thread) }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/k/{QTOKEN}", self.port)
    }

    fn got(&self) -> Vec<String> {
        self.got.lock().unwrap().clone()
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn http_script() -> Value {
    json!({"turns": [[{"http": {"method": "GET", "path": "/staging-api/items?x=1", "headers": [["Accept", "application/json"]]}}], [{"text": "two"}]]})
}

/// The fake's environment line (`env_names`, `env_needles`) and its `http` entries.
fn fake_env(h: &Harness) -> Value {
    native_log(h).into_iter().find(|v| v.get("env_names").is_some()).expect("the fake logs its environment")
}

fn fake_http(h: &Harness) -> Vec<Value> {
    native_log(h).into_iter().filter_map(|v| v.get("http").cloned()).collect()
}

/// A chat session asked for with `extras`; its event names their id.
fn session_with_extras(h: &mut Harness, extras: Option<SessionExtras>) -> String {
    if h.rt.init().is_none() {
        h.ready();
    }
    let root = h.root.clone();
    let id = extras.as_ref().map(|e| e.id);
    h.rt.new_session_with(&root, Purpose::Chat, extras).unwrap();
    match h.until("session", Duration::from_secs(60), |e| matches!(e, RuntimeEvent::SessionReady { .. } | RuntimeEvent::SessionFailed { .. })) {
        RuntimeEvent::SessionReady { extras, session } => {
            assert_eq!(extras, id);
            session
        }
        other => panic!("{other:?}"),
    }
}

/// Codex's `thread/start` has a member for extra instructions (`developerInstructions` in the
/// 0.145 schema; `baseInstructions` would REPLACE Codex's own and is never sent): the chat's
/// note reaches it, through the runtime's `systemPrompt` append the bridge now advertises. The
/// note is never a user message, the chat's variables never reach Codex's wire, and nothing is
/// a config override.
#[test]
fn the_note_reaches_thread_start_when_the_schema_has_a_member() {
    let schema: Value = serde_json::from_str(&std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex-0.145/ThreadStartParams.json")).unwrap()).unwrap();
    assert_eq!(schema["properties"]["developerInstructions"]["type"], json!(["string", "null"]), "the member the note goes to");
    let mut h = start_cfg(json!({"turns": [[{"text": "one"}], [{"text": "two"}]]}), |c| {
        c.uses_client_fs = false; // as the registry's Codex entry
        c.session_env = true;
    });
    let url = format!("http://127.0.0.1:4242/k/{QTOKEN}");
    let sid = session_with_extras(&mut h, Some(SessionExtras { id: 12, env: vec![("FERRUM_VAULT_URL".into(), url)], note: Some(VAULT_NOTE_SLICE_1.into()) }));
    assert!(h.rt.init().unwrap().system_prompt, "the bridge advertises sessionCapabilities.systemPrompt");
    h.rt.prompt(&sid, "hi").unwrap();
    h.turn_end();
    let log = native_log(&h);
    let starts: Vec<&Value> = log.iter().filter(|v| v["method"] == "thread/start").collect();
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0]["params"]["developerInstructions"], VAULT_NOTE_SLICE_1);
    assert!(starts[0]["params"].get("baseInstructions").is_none(), "Codex's own instructions are never replaced");
    assert!(starts[0]["params"].get("config").is_none(), "nothing is passed as a config override");
    // only thread/start carries it: never a turn's input, never twice
    let with_note = log.iter().filter(|v| v.to_string().contains("FERRUM_VAULT_URL")).count();
    assert_eq!(with_note, 1, "the note is in thread/start only");
    let turn = log.iter().find(|v| v["method"] == "turn/start").unwrap();
    assert_eq!((turn["params"]["input"].as_array().map(Vec::len), &turn["params"]["input"][0]["text"]), (Some(1), &json!("hi")), "{turn}");
    // the variables of `session/new` never reach Codex (its process gets the address from the
    // connection's spawn): no token, no address on its wire
    let wire = log.iter().map(Value::to_string).collect::<String>();
    assert!(!wire.contains("zq7leak") && !wire.contains("127.0.0.1"), "the chat's address is not on Codex's wire");
    // a chat given no extras (a connection of its own: the fake has one thread id): no note
    let mut h = start_cfg(json!({"turns": [[{"text": "one"}]]}), |c| {
        c.uses_client_fs = false;
        c.session_env = true;
    });
    let other = session_with_extras(&mut h, None);
    h.rt.prompt(&other, "again").unwrap();
    h.turn_end();
    let starts: Vec<Value> = native_log(&h).into_iter().filter(|v| v["method"] == "thread/start").collect();
    assert_eq!(starts.len(), 1);
    assert!(starts[0]["params"].get("developerInstructions").is_none(), "{}", starts[0]);
}

/// A Ferrum started from an agent's shell inherits a `FERRUM_VAULT_URL`: Codex never gets it
/// (the connection's spawn sets none). The test re-runs itself in a child process whose
/// environment holds such an address from its start (no `set_var` in a threaded test binary).
#[test]
fn an_inherited_variable_never_reaches_codex() {
    let stale = format!("http://127.0.0.1:1111/k/{STALE_TOKEN}");
    if std::env::var_os("FERRUM_T12_INHERITED").is_none() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "an_inherited_variable_never_reaches_codex", "--test-threads=1", "--nocapture"])
            .env("FERRUM_T12_INHERITED", "1")
            .env("FERRUM_VAULT_URL", &stale)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && text.contains("1 passed"), "the run with an inherited address failed:\n{text}\n{}", String::from_utf8_lossy(&out.stderr));
        return;
    }
    assert_eq!(std::env::var("FERRUM_VAULT_URL").as_deref(), Ok(stale.as_str()), "this process holds the address");
    let mut h = start_env(http_script(), ConnectionConfig::default(), vec![], vec![("FAKE_CODEX_ENV_NEEDLES", "zq7stale".into())], |_| {});
    let sid = h.session();
    h.rt.prompt(&sid, "read it").unwrap();
    h.turn_end();
    let env = fake_env(&h);
    assert!(!env["env_names"].as_array().unwrap().iter().any(|n| n.as_str().is_some_and(|n| n.eq_ignore_ascii_case("FERRUM_VAULT_URL"))), "{env}");
    assert_eq!(env["env_needles"], json!([false]));
    assert_eq!(fake_http(&h), [json!({"error": "no variable"})]);
    assert!(h.agent_text(&sid).contains("http:no variable"), "{}", h.agent_text(&sid));
}

/// The connection's spawn sets the address (as the app will): the fake Codex makes a
/// real request to the address in its own environment; the request carries the token, the
/// fake's log and the chat do not.
#[test]
fn the_fake_codex_calls_the_address_in_its_environment() {
    let served = Served::start("hello");
    let mut h = start_env(http_script(), ConnectionConfig::default(), vec![], vec![("FERRUM_VAULT_URL", served.url()), ("FAKE_CODEX_ENV_NEEDLES", QTOKEN.into())], |_| {});
    let sid = h.session();
    h.rt.prompt(&sid, "read it").unwrap();
    match h.turn_end() {
        RuntimeEvent::TurnEnded { stop, .. } => assert_eq!(stop, Some(StopReason::EndTurn)),
        _ => unreachable!(),
    }
    let got = served.got();
    assert_eq!(got, [format!("GET /k/{QTOKEN}/staging-api/items?x=1 HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAccept: application/json\r\n\r\n", served.port)]);
    assert_eq!(fake_http(&h), [json!({"status": 200, "headers": [["Content-Type", "text/plain"], ["Content-Length", "5"]], "body": "hello"})]);
    assert!(h.agent_text(&sid).contains("http:200 hello"), "{}", h.agent_text(&sid));
    let env = fake_env(&h);
    assert!(env["env_names"].as_array().unwrap().iter().any(|n| n == "FERRUM_VAULT_URL"), "{env}");
    assert_eq!(env["env_needles"], json!([true]));
    // the token is in nothing the fake logged or the chat holds as text
    let log = std::fs::read_to_string(h.root.parent().unwrap().join("native.log")).unwrap();
    assert!(!log.contains("zq7leak"), "the fake's log never holds the address");
    let transcript = format!("{:?}", h.rt.session(&sid).unwrap().transcript);
    assert!(!transcript.contains("zq7leak") && !transcript.contains("127.0.0.1"), "{transcript}");
}

/// A chat continued from History (`session/resume` -> `thread/resume`) gets no note, though
/// the runtime sends a `systemPrompt` append on resume too: `thread/resume`'s schema is not in
/// the fixtures.
#[test]
fn a_resumed_chat_gets_no_note() {
    let mut h = start_cfg(history_script(), |c| c.session_env = true); // the buffer note too
    h.ready();
    let cwd = h.root.to_string_lossy().into_owned();
    let t = ferrum_agent::history::Transcript::from_json(&ext(&mut h, json!({"op": "read", "sessionId": OLD, "cwd": cwd})).unwrap());
    let prior = ferrum_agent::runtime::SessionState::restored(OLD, &h.root, Some("old question"), &t.items, 1 << 20);
    let root = h.root.clone();
    let extras = SessionExtras { id: 9, env: vec![], note: Some(VAULT_NOTE_SLICE_1.into()) };
    h.rt.resume_session_with(&root, Purpose::Chat, prior, Some(extras)).unwrap();
    match h.until("resumed", Duration::from_secs(20), |e| matches!(e, RuntimeEvent::SessionReady { .. } | RuntimeEvent::SessionFailed { .. })) {
        RuntimeEvent::SessionReady { session, extras } => assert_eq!((session.as_str(), extras), (OLD, Some(9))),
        e => panic!("{e:?}"),
    }
    let log = native_log(&h);
    let rs = log.iter().find(|v| v["method"] == "thread/resume").expect("thread/resume sent");
    assert!(rs["params"].get("developerInstructions").is_none() && rs["params"].get("baseInstructions").is_none(), "{rs}");
    assert!(!log.iter().any(|v| v.to_string().contains("FERRUM_VAULT_URL")), "the note is nowhere on Codex's wire");
}

/// The registry's Codex entry does not use the client's file system, so the runtime never sends
/// it the buffer note (Codex writes files itself): the only notes Codex gets are the chat's
/// extras and the inline-edit note.
#[test]
fn the_registry_s_codex_entry_gets_no_buffer_note() {
    let e = ferrum_agent::registry::builtin().into_iter().find(|e| e.id == "codex").expect("the Codex entry");
    assert!(!e.quirks.uses_client_fs);
    let mut h = start_cfg(json!({"turns": [[{"text": "one"}]]}), |c| c.uses_client_fs = e.quirks.uses_client_fs);
    let sid = h.session();
    h.rt.prompt(&sid, "hi").unwrap();
    h.turn_end();
    let ts = native_log(&h).into_iter().find(|v| v["method"] == "thread/start").unwrap();
    assert!(ts["params"].get("developerInstructions").is_none(), "{ts}");
}

// ---------------------------------------------------------------- Propose key

use ferrum_agent::runtime::{VAULT_NOTE, VAULT_NOTE_PROPOSE};

/// A Codex chat whose connection's process got the address (`local_calls`) gets the note the
/// app gives it, the propose sentence last, as its developer instructions; a Codex connection
/// without the address gets no note at all, so never the sentence.
#[test]
fn codex_gets_the_propose_sentence_after_its_note_and_never_without_the_address() {
    let note = format!("{VAULT_NOTE}\n\n{VAULT_NOTE_PROPOSE}");
    let extras = |id: u64| SessionExtras { id, env: vec![("FERRUM_VAULT_URL".into(), format!("http://127.0.0.1:4242/k/{QTOKEN}"))], note: Some(note.clone()) };
    let served = Served::start("hello");
    let mut h = start_env(json!({"turns": [[{"text": "one"}]]}), ConnectionConfig::default(), vec![], vec![("FERRUM_VAULT_URL", served.url())], |c| {
        c.uses_client_fs = false; // as the registry's Codex entry
        c.local_calls = true; // the connection's process got the address at its start
    });
    let sid = session_with_extras(&mut h, Some(extras(21)));
    h.rt.prompt(&sid, "hi").unwrap();
    h.turn_end();
    let starts: Vec<Value> = native_log(&h).into_iter().filter(|v| v["method"] == "thread/start").collect();
    assert_eq!(starts.len(), 1);
    let di = starts[0]["params"]["developerInstructions"].as_str().expect("the note reached thread/start").to_string();
    assert_eq!(di, note);
    assert!(di.ends_with(VAULT_NOTE_PROPOSE), "the sentence comes last");
    assert!(di.find(VAULT_NOTE).unwrap() < di.find(VAULT_NOTE_PROPOSE).unwrap(), "after the note");
    let wire = native_log(&h).iter().map(Value::to_string).collect::<String>();
    assert!(!wire.contains("zq7leak") && !wire.contains("127.0.0.1"), "no address on Codex's wire");
    // a Codex connection whose process has no address: the same extras send nothing
    let mut h = start_cfg(json!({"turns": [[{"text": "one"}]]}), |c| c.uses_client_fs = false);
    h.ready();
    let root = h.root.clone();
    h.rt.new_session_with(&root, Purpose::Chat, Some(extras(22))).unwrap();
    let sid = match h.until("session", Duration::from_secs(60), |e| matches!(e, RuntimeEvent::SessionReady { .. } | RuntimeEvent::SessionFailed { .. })) {
        // the extras were not used at all
        RuntimeEvent::SessionReady { extras: None, session } => session,
        other => panic!("{other:?}"),
    };
    h.rt.prompt(&sid, "hi").unwrap();
    h.turn_end();
    let log = native_log(&h);
    let starts: Vec<&Value> = log.iter().filter(|v| v["method"] == "thread/start").collect();
    assert_eq!(starts.len(), 1);
    assert!(starts[0]["params"].get("developerInstructions").is_none(), "{}", starts[0]);
    assert!(!log.iter().any(|v| v.to_string().contains("_propose")), "the sentence is nowhere on Codex's wire");
}
