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
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    for (n, c) in files {
        std::fs::write(root.join(n), c).unwrap();
    }
    let script_path = root.parent().unwrap().join("script.json");
    std::fs::write(&script_path, script.to_string().replace("$ROOT", &root.to_string_lossy())).unwrap();
    let log = root.parent().unwrap().join("native.log");
    let spec = SpawnSpec {
        program: fake_codex(),
        args: vec![], // the bridge's launch args (app-server) come after the spec's own
        env: EnvSpec {
            inherit: true,
            set: vec![("FAKE_CODEX_SCRIPT".into(), script_path.clone().into()), ("FAKE_CODEX_LOG".into(), log.into())],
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
        RuntimeEvent::SessionFailed { error } => assert!(error.contains("sign in"), "{error}"),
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
        RuntimeEvent::SessionFailed { error } => assert!(error.contains("does not support `thread/start`"), "{error}"),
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
        RuntimeEvent::SessionReady { session } => session,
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
