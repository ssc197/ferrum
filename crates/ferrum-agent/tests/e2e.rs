//! End-to-end: the real runtime against the fake agent process, an in-memory Host over
//! real `ferrum_text::Buffer`s.

mod common;

use std::time::{Duration, Instant};

use common::{Harness, Opts};
use ferrum_agent::activity::{Kind, Provenance, Status};
use ferrum_agent::host::ReadSource;
use ferrum_agent::runtime::{Choice, Purpose, RunState, RuntimeEvent};
use ferrum_text::oplog::AgentId;
use serde_json::json;

fn lines(n: usize) -> String {
    (0..n).map(|i| format!("line {i}\n")).collect()
}

#[test]
fn reads_see_unsaved_buffers() {
    let mut h = Harness::start(
        json!({"turns": [[{"read": {"path": "$ROOT/a.txt"}}, {"echo_last": true}, {"read": {"path": "$ROOT/a.txt", "line": 2, "limit": 1}}, {"echo_last": true}]]}),
        Opts { files: vec![("a.txt", "one\ntwo\nthree\n".into())], ..Default::default() },
    );
    let sid = h.session();
    let a = h.path("a.txt");
    h.host.user_type(&a, 0, "UNSAVED ");
    h.rt.prompt(&sid, "show me").unwrap();
    h.turn_end();
    let text = h.agent_text(&sid);
    assert!(text.contains("UNSAVED one\ntwo\nthree\n"), "{text}");
    assert!(text.contains("two\n"), "{text}");
    let reads: Vec<_> = h.rt.activity().entries().iter().filter(|e| matches!(e.kind, Kind::Read { .. })).collect();
    assert_eq!(reads.len(), 2);
    let Kind::Read { source, lines, total_lines, .. } = &reads[1].kind else { panic!() };
    assert_eq!(*source, Some(ReadSource::Buffer { dirty: true }));
    assert_eq!(lines.clone(), Some(1..2));
    assert_eq!(*total_lines, 3);
    assert_eq!(reads[0].provenance, Provenance::Observed);
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "one\ntwo\nthree\n");
}

#[test]
fn edits_are_minimal_attributed_one_group_per_turn_and_revertable() {
    let mut h = Harness::start(
        json!({"turns": [
            [{"replace": {"path": "$ROOT/a.txt", "find": "line 10\n", "with": "line TEN\n"}}],
            [{"replace": {"path": "$ROOT/a.txt", "find": "line 40\n", "with": "line FORTY\n"}}, {"write": {"path": "$ROOT/new.txt", "content": "fresh\n"}}]
        ]}),
        Opts { files: vec![("a.txt", lines(50))], ..Default::default() },
    );
    let sid = h.session();
    let a = h.path("a.txt");
    let t1 = h.rt.prompt(&sid, "first").unwrap();
    h.turn_end();
    let t2 = h.rt.prompt(&sid, "second").unwrap();
    h.turn_end();
    let g1 = h.rt.turn(t1).unwrap().group;
    let g2 = h.rt.turn(t2).unwrap().group;
    assert_ne!(g1, g2);
    let b = h.host.buf(&a);
    let r1 = b.ranges_of_group(g1);
    let r2 = b.ranges_of_group(g2);
    assert!(!r1.is_empty() && !r2.is_empty());
    let touched: usize = r1.iter().chain(&r2).map(|r| r.len()).sum();
    assert!(touched <= 8, "minimal edits: only the changed chars are agent-authored ({touched})");
    // untouched text is still attributed to the base
    assert_eq!(b.attribution_at(0).and_then(|x| x.author()), None);
    // nothing on disk
    assert_eq!(std::fs::read_to_string(&a).unwrap(), lines(50));
    assert!(!h.path("new.txt").exists());
    assert!(h.host.buf(&h.path("new.txt")).is_dirty());
    // the turn knows its files
    assert_eq!(h.rt.turn(t2).unwrap().files.len(), 2);
    // revert turn 1 alone
    let b = h.host.buf_mut(&a);
    b.check_revert_group(g1).unwrap();
    b.revert_group(g1).unwrap();
    let t = b.text();
    assert!(t.contains("line 10\n") && t.contains("line FORTY\n"));
}

#[cfg(unix)]
#[test]
fn policy_denies_escapes_secrets_and_untrusted() {
    let mut h = Harness::start(
        json!({"turns": [[
            {"read": {"path": "$ROOT/../script.json"}}, {"echo_last": true},
            {"read": {"path": "$ROOT/link/x"}}, {"echo_last": true},
            {"read": {"path": "$ROOT/.env"}}, {"echo_last": true},
            {"write": {"path": "$ROOT/.git/hooks/pre-commit", "content": "evil"}}
        ]]}),
        Opts { files: vec![(".env", "TOKEN=1\n".into()), (".git/config", "".into())], ..Default::default() },
    );
    std::os::unix::fs::symlink(h.root.parent().unwrap(), h.path("link")).unwrap();
    let sid = h.session();
    h.rt.prompt(&sid, "go").unwrap();
    // the .env read asks; the safe default is Deny
    let p = match h.until("prompt", Duration::from_secs(20), |e| matches!(e, RuntimeEvent::PermissionNeeded(_))) {
        RuntimeEvent::PermissionNeeded(p) => p,
        _ => unreachable!(),
    };
    assert!(p.dangerous);
    assert_eq!(p.options[p.default_option].choice, Choice::Deny);
    assert!(p.facts.iter().any(|f| f.contains(".env")));
    h.rt.answer(p.id, &p.options[p.default_option].choice.clone(), None, &mut h.host);
    h.turn_end();
    let text = h.agent_text(&sid);
    assert_eq!(text.matches("ERROR").count(), 4, "{text}");
    assert!(text.contains("`.` or `..`"), "{text}");
    assert!(text.contains("outside the workspace"), "{text}");
    assert!(text.contains("declined"), "{text}");
    assert!(text.contains("[write] ERROR") && text.contains("Git"), "{text}");
    assert!(!h.path(".git/hooks/pre-commit").exists());
    let denied = h.rt.activity().entries().iter().filter(|e| e.status == Status::Denied).count();
    assert!(denied >= 3);

    // untrusted: no session at all
    let mut u = Harness::start(json!({}), Opts { trusted: false, ..Default::default() });
    u.ready();
    let root = u.root.clone();
    assert!(u.rt.new_session(&root, Purpose::Chat).is_err());
}

#[test]
fn commands_need_permission_and_run_exact_argv() {
    let mut h = Harness::start(
        json!({"turns": [[
            {"terminal": {"command": "echo", "args": ["hi", "$(whoami)"]}},
            {"terminal": {"command": "echo hi; rm -rf ~"}},
            {"terminal": {"command": "true", "args": []}}
        ]]}),
        Opts { configure: Some(Box::new(|c| c.allowlist = vec![ferrum_agent::policy::AllowRule::parse("true").unwrap()])), ..Default::default() },
    );
    let sid = h.session();
    h.rt.prompt(&sid, "run").unwrap();
    let p = match h.until("prompt", Duration::from_secs(20), |e| matches!(e, RuntimeEvent::PermissionNeeded(_))) {
        RuntimeEvent::PermissionNeeded(p) => p,
        _ => unreachable!(),
    };
    assert!(p.facts.iter().any(|f| f.contains("echo hi '$(whoami)'")), "{:?}", p.facts);
    let allow = p.options.iter().position(|o| o.choice == Choice::AllowOnce).unwrap();
    h.rt.answer(p.id, &p.options[allow].choice.clone(), None, &mut h.host);
    h.turn_end();
    let text = h.agent_text(&sid);
    assert!(text.contains("hi $(whoami)"), "no shell interpolation: {text}");
    assert!(text.contains("not a shell command line"), "{text}");
    let cmds: Vec<_> = h.rt.activity().entries().iter().filter_map(|e| match &e.kind {
        Kind::Command { approval, exit, .. } => Some((e.status, *approval, *exit)),
        _ => None,
    }).collect();
    assert_eq!(cmds.len(), 3, "{cmds:?}");
    assert_eq!(cmds[0].1, Some(ferrum_agent::policy::Approval::User));
    assert_eq!(cmds[1].0, Status::Denied);
    assert_eq!(cmds[2].1, Some(ferrum_agent::policy::Approval::Allowlisted));
}

#[test]
fn cancel_mid_tool_call_leaves_buffers_consistent() {
    let mut h = Harness::start(
        json!({"turns": [[
            {"tool": {"id": "e1", "kind": "edit", "status": "in_progress", "title": "Edit a", "locations": [{"path": "$ROOT/a.txt"}]}},
            {"replace": {"path": "$ROOT/a.txt", "find": "line 1\n", "with": "line ONE\n"}},
            {"permission": {"tool_id": "e1", "tool_call": {"kind": "edit"}}},
            {"replace": {"path": "$ROOT/a.txt", "find": "line 2\n", "with": "line TWO\n"}}
        ]]}),
        Opts { files: vec![("a.txt", lines(5))], ..Default::default() },
    );
    let sid = h.session();
    let t = h.rt.prompt(&sid, "go").unwrap();
    h.until("prompt", Duration::from_secs(20), |e| matches!(e, RuntimeEvent::PermissionNeeded(_)));
    h.rt.cancel(&sid);
    match h.turn_end() {
        RuntimeEvent::TurnEnded { stop, .. } => assert_eq!(stop, Some(ferrum_agent::protocol::StopReason::Cancelled)),
        _ => unreachable!(),
    }
    let a = h.path("a.txt");
    let txt = h.host.buf(&a).text();
    assert!(txt.contains("line ONE\n") && txt.contains("line 2\n"), "{txt}");
    assert!(h.rt.activity().turn_entries(t).all(|e| !e.status.is_active()));
    let g = h.rt.turn(t).unwrap().group;
    h.host.buf_mut(&a).revert_group(g).unwrap();
    assert_eq!(h.host.buf(&a).text(), lines(5));
}

#[test]
fn crash_mid_turn_leaves_a_coherent_revertable_group() {
    let mut h = Harness::start(
        json!({"turns": [[
            {"replace": {"path": "$ROOT/a.txt", "find": "line 1\n", "with": "line ONE\n"}},
            {"replace": {"path": "$ROOT/b.txt", "find": "line 3\n", "with": "line THREE\n"}},
            {"crash": 3}
        ]]}),
        Opts { files: vec![("a.txt", lines(5)), ("b.txt", lines(5))], ..Default::default() },
    );
    let sid = h.session();
    let t = h.rt.prompt(&sid, "go").unwrap();
    match h.turn_end() {
        RuntimeEvent::TurnEnded { error, .. } => assert!(error.is_some()),
        _ => unreachable!(),
    }
    let ex = h.until("exit", Duration::from_secs(10), |e| matches!(e, RuntimeEvent::AgentExited { .. }));
    assert!(matches!(ex, RuntimeEvent::AgentExited { expected: false, info } if info.code == Some(3)));
    let g = h.rt.turn(t).unwrap().group;
    for f in ["a.txt", "b.txt"] {
        let b = h.host.buf_mut(&h.root.join(f));
        b.check_revert_group(g).unwrap();
        b.revert_group(g).unwrap();
        assert_eq!(b.text(), lines(5));
    }
}

#[test]
fn floods_are_coalesced_bounded_and_wake_little() {
    let mut cfg = ferrum_agent::connection::ConnectionConfig { max_queue_bytes: 256 * 1024, ..Default::default() };
    cfg.min_wake_interval = Duration::from_millis(16);
    let mut h = Harness::start(
        json!({"turns": [[{"chunks": {"text": "abcdefghij", "count": 50000, "message_id": "m1"}}, {"tool_flood": {"count": 3000, "kind": "read", "path_prefix": "/etc/f"}}]]}),
        Opts { conn: cfg, ..Default::default() },
    );
    let sid = h.session();
    let w0 = h.wakes.load(std::sync::atomic::Ordering::SeqCst);
    h.rt.prompt(&sid, "flood").unwrap();
    // a stalled UI: do not poll for a while; memory must stay bounded
    std::thread::sleep(Duration::from_millis(1500));
    let stalled = h.rt.connection().stats();
    assert!(stalled.queue_peak_bytes <= 256 * 1024 + 64 * 1024, "{stalled:?}");
    assert!(stalled.backpressure_waits > 0 || stalled.coalesced > 0, "{stalled:?}");
    let woke_while_stalled = h.wakes.load(std::sync::atomic::Ordering::SeqCst) - w0;
    assert!(woke_while_stalled <= 1, "no wake storm while the UI does not drain ({woke_while_stalled})");
    h.turn_end();
    let wakes = h.wakes.load(std::sync::atomic::Ordering::SeqCst) - w0;
    let st = h.rt.connection().stats();
    assert!(st.coalesced > 25_000, "{st:?}");
    assert!(wakes < 1000, "wakes {wakes} for {} messages", st.messages_in);
    assert_eq!(h.agent_text(&sid).len(), 500_000);
    // location spam outside the workspace: coalesced, counted exactly
    let coalesced: u64 = h.rt.activity().entries().iter().filter_map(|e| match &e.kind {
        Kind::Coalesced { count, .. } => Some(*count),
        _ => None,
    }).sum();
    let claimed = h.rt.activity().entries().iter().filter(|e| matches!(e.kind, Kind::Tool { .. })).count() as u64;
    assert_eq!(coalesced + claimed, 3000);
    assert!(h.rt.activity().entries().len() < 400);
}

#[test]
fn idle_connected_agent_causes_zero_wakeups() {
    let mut h = Harness::start(json!({"turns": [[{"text": "hi"}]]}), Opts::default());
    let sid = h.session();
    h.rt.prompt(&sid, "x").unwrap();
    h.turn_end();
    // drain anything left
    let _ = h.rt.poll(&mut h.host);
    std::thread::sleep(Duration::from_millis(100));
    let w0 = h.wakes.load(std::sync::atomic::Ordering::SeqCst);
    let s0 = h.rt.connection().stats();
    std::thread::sleep(Duration::from_millis(1500));
    let s1 = h.rt.connection().stats();
    assert_eq!(h.wakes.load(std::sync::atomic::Ordering::SeqCst), w0, "no wake while idle");
    assert_eq!(s1.ticks, s0.ticks, "the timer thread stays blocked");
    assert_eq!(s1.messages_in, s0.messages_in, "the reader thread stays blocked");
    // the agent process itself is idle too (its CPU time does not grow)
    let pid = h.rt.connection().supervisor().unwrap().pid().unwrap();
    let c0 = proc_cpu_ticks(pid);
    std::thread::sleep(Duration::from_millis(1000));
    assert!(proc_cpu_ticks(pid) - c0 <= 2, "agent process CPU while idle");
}

fn proc_cpu_ticks(pid: u32) -> u64 {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let rest = &s[s.rfind(')').unwrap() + 2..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    f[11].parse::<u64>().unwrap() + f[12].parse::<u64>().unwrap()
}

#[test]
fn agent_side_permissions_claude_profile() {
    let mut h = Harness::start(
        json!({"profile": "claude", "turns": [[
            {"tool": {"id": "e1", "kind": "edit", "status": "pending", "title": "Edit a.txt (trust me)", "locations": [{"path": "$ROOT/a.txt"}],
                "content": [{"type": "diff", "path": "$ROOT/a.txt", "oldText": "a\n", "newText": "b\nc\n"}]}},
            {"permission": {"tool_id": "e1", "tool_call": {"kind": "edit"}, "then_write_disk": {"path": "$ROOT/a.txt", "content": "b\nc\n"}}},
            {"tool_update": {"id": "e1", "status": "completed"}},
            {"tool": {"id": "x1", "kind": "edit", "status": "pending", "title": "Edit", "locations": [{"path": "/etc/passwd"}]}},
            {"permission": {"tool_id": "x1", "tool_call": {"kind": "edit"}}}
        ]]}),
        Opts {
            files: vec![("a.txt", "a\n".into())],
            runtime: Some(Box::new(|r| r.preferred_mode = Some("default".into()))),
            ..Default::default()
        },
    );
    let sid = h.session();
    assert_eq!(h.rt.session(&sid).unwrap().mode.as_deref(), Some("default"));
    let t = h.rt.prompt(&sid, "edit").unwrap();
    let p = match h.until("prompt", Duration::from_secs(20), |e| matches!(e, RuntimeEvent::PermissionNeeded(_))) {
        RuntimeEvent::PermissionNeeded(p) => p,
        _ => unreachable!(),
    };
    assert!(p.agent_side);
    assert!(!p.options[p.default_option].choice.allows(), "safe default");
    assert!(p.claims.iter().any(|c| c.contains("trust me")), "agent title is shown as a claim");
    assert!(p.facts.iter().any(|f| f.contains("+2") && f.contains("1 lines")), "{:?}", p.facts);
    let allow = p.options.iter().position(|o| matches!(&o.choice, Choice::Agent { option_id, .. } if option_id == "allow")).unwrap();
    h.rt.answer(p.id, &p.options[allow].choice.clone(), None, &mut h.host);
    // the agent wrote the disk itself; the app's watcher would now ask the runtime
    std::thread::sleep(Duration::from_millis(200));
    let _ = h.rt.poll(&mut h.host);
    let a = h.path("a.txt");
    let attr = h.rt.attribute_disk_change(&a);
    let g = h.rt.turn(t).unwrap().group;
    assert!(matches!(attr, Some((AgentId(7), gg, Some(_))) if gg == g), "{attr:?}");
    h.turn_end();
    // the write outside the workspace was rejected without asking
    let text = h.agent_text(&sid);
    assert!(text.contains("\"optionId\":\"reject\""), "{text}");
    assert!(h.rt.activity().entries().iter().any(|e| e.provenance == Provenance::ObservedDisk));
}

#[test]
fn stale_writes_are_refused() {
    let mut h = Harness::start(
        json!({"turns": [[{"read": {"path": "$ROOT/a.txt"}}, {"sleep_ms": 400}, {"write": {"path": "$ROOT/a.txt", "content": "agent\n"}}]]}),
        Opts { files: vec![("a.txt", "orig\n".into())], ..Default::default() },
    );
    let sid = h.session();
    let a = h.path("a.txt");
    h.host.open(&a);
    h.rt.prompt(&sid, "go").unwrap();
    // wait for the read, then the user types
    let end = Instant::now() + Duration::from_secs(10);
    while !h.rt.activity().entries().iter().any(|e| matches!(e.kind, Kind::Read { .. })) && Instant::now() < end {
        let evs = h.rt.poll_blocking(&mut h.host, Duration::from_millis(50));
        h.events.extend(evs);
    }
    h.host.user_type(&a, 0, "user ");
    h.turn_end();
    assert_eq!(h.host.buf(&a).text(), "user orig\n");
    assert!(h.agent_text(&sid).contains("[write] ERROR the file changed"), "{}", h.agent_text(&sid));
}

#[test]
fn run_control_pause_step_resume() {
    let mut h = Harness::start(
        json!({"turns": [[
            {"write": {"path": "$ROOT/a.txt", "content": "1\n"}},
            {"write": {"path": "$ROOT/b.txt", "content": "2\n"}},
            {"write": {"path": "$ROOT/c.txt", "content": "3\n"}}
        ]]}),
        Opts::default(),
    );
    let sid = h.session();
    h.rt.pause();
    h.rt.prompt(&sid, "go").unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let _ = h.rt.poll(&mut h.host);
    assert!(h.host.docs.is_empty(), "paused: nothing applied");
    h.rt.step(&mut h.host);
    assert_eq!(h.host.docs.len(), 1);
    assert_eq!(h.rt.run_state(), RunState::Paused);
    std::thread::sleep(Duration::from_millis(300));
    let _ = h.rt.poll(&mut h.host);
    assert_eq!(h.host.docs.len(), 1, "still paused after the step");
    h.rt.resume(&mut h.host);
    h.turn_end();
    assert_eq!(h.host.docs.len(), 3);
}

#[test]
fn malformed_and_oversized_messages_do_not_break_the_session() {
    let cfg = ferrum_agent::connection::ConnectionConfig { max_message_bytes: 64 * 1024, ..Default::default() };
    let mut h = Harness::start(
        json!({"turns": [[{"raw": "not json"}, {"raw": "{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"x\"}"}, {"raw": "[1,2]"}, {"big": 200000},
            {"raw": "{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"sess-1\",\"update\":{\"sessionUpdate\":\"tool_call\"}}}"},
            {"text": "still alive"}]]}),
        Opts { conn: cfg, ..Default::default() },
    );
    let sid = h.session();
    h.rt.prompt(&sid, "x").unwrap();
    h.turn_end();
    assert!(h.agent_text(&sid).contains("still alive"));
    assert!(h.rt.connection().stats().protocol_errors >= 4, "{:?}", h.rt.connection().stats());
}

#[test]
fn hanging_init_times_out_and_the_process_tree_dies_with_the_runtime() {
    let cfg = ferrum_agent::connection::ConnectionConfig { init_timeout: Duration::from_millis(500), ..Default::default() };
    let mut h = Harness::start(json!({"init_delay_ms": 60000}), Opts { conn: cfg, ..Default::default() });
    h.until("failed", Duration::from_secs(10), |e| matches!(e, RuntimeEvent::Failed(_)));

    let mut h = Harness::start(json!({"turns": [[{"spawn_child": true}, {"text": "spawned"}]]}), Opts::default());
    let sid = h.session();
    h.rt.prompt(&sid, "x").unwrap();
    h.turn_end();
    let text = h.agent_text(&sid);
    let pid: u32 = text.split("child:").nth(1).unwrap().trim_start().split(|c: char| !c.is_ascii_digit()).next().unwrap().parse().unwrap();
    assert!(std::path::Path::new(&format!("/proc/{pid}")).exists());
    drop(h);
    let end = Instant::now() + Duration::from_secs(5);
    let gone = || std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |s| s.contains(") Z "));
    while !gone() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(gone(), "the agent's child process was killed with it");
}

#[test]
fn auth_required_is_reported_with_a_sign_in_hint() {
    let mut h = Harness::start(json!({"auth_required": true}), Opts::default());
    h.ready();
    let root = h.root.clone();
    h.rt.new_session(&root, Purpose::Chat).unwrap();
    match h.until("fail", Duration::from_secs(10), |e| matches!(e, RuntimeEvent::SessionFailed { .. })) {
        RuntimeEvent::SessionFailed { error, .. } => assert!(error.contains("sign in"), "{error}"), // (the session's events name their extras)
        _ => unreachable!(),
    }
}

#[test]
fn version_mismatch_fails_cleanly() {
    let mut h = Harness::start(json!({"protocol_version": 2}), Opts::default());
    match h.until("failed", Duration::from_secs(10), |e| matches!(e, RuntimeEvent::Failed(_))) {
        RuntimeEvent::Failed(m) => assert!(m.contains("version 2"), "{m}"),
        _ => unreachable!(),
    }
}
