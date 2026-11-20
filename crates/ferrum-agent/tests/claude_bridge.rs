//! The native Claude Code bridge: state-machine unit tests (compiled from the module
//! itself) and end-to-end runs: Ferrum's real ACP client + runtime → the bridge → the fake
//! `claude` (`src/bin/fake_claude.rs`) as real child processes, through a small in-test
//! stand-in for the bridge seam (`MiniSeam`).
//!
//! Until the seam's `bridge/mod.rs` exists the module is compiled here through `#[path]`.
#![allow(dead_code)]

#[path = "../src/bridge/claude.rs"]
mod claude;
mod common;

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use claude::launch::CliFeatures;
use claude::{Bridge, BridgeOut, ChildId, ClaudeBridge, ClaudeConfig};
use common::MemHost;
use crossbeam_channel::{Receiver, Sender, unbounded};
use ferrum_agent::connection::{AgentConnection, ConnectionConfig, Waker};
use ferrum_agent::policy::{Policy, PolicyConfig, StdFs};
use ferrum_agent::protocol::StopReason;
use ferrum_agent::runtime::{AgentRuntime, Choice, PermissionPrompt, Purpose, RuntimeConfig, RuntimeEvent};
use ferrum_agent::transport::memory_pair;
use ferrum_text::oplog::AgentId;
use serde_json::{Value, json};

// ---------------------------------------------------------------------- mini seam

enum Ev {
    Client(Value),
    Line(ChildId, String),
    Exit(ChildId, Option<i32>),
    ClientGone,
}

/// What the stand-in seam observed.
#[derive(Default)]
struct SeamStats {
    /// Bridge calls that produced output (each would wake the UI).
    busy_calls: AtomicU64,
    /// Lines from children.
    child_lines: AtomicU64,
    spawns: AtomicU64,
}

/// A test-only seam: one thread owns the bridge; one reader thread for the client side
/// and one per child; children are plain processes (the real seam supervises them).
fn mini_seam(bridge: ClaudeBridge, extra_env: Vec<(String, String)>) -> (ferrum_agent::transport::Transport, Arc<SeamStats>) {
    let (transport, (agent_read, mut agent_write)) = memory_pair().unwrap();
    let (tx, rx): (Sender<Ev>, Receiver<Ev>) = unbounded();
    let stats = Arc::new(SeamStats::default());
    let t = tx.clone();
    std::thread::spawn(move || {
        let r = BufReader::new(agent_read);
        for line in r.lines() {
            let Ok(line) = line else { break };
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                let _ = t.send(Ev::Client(v));
            }
        }
        let _ = t.send(Ev::ClientGone);
    });
    let st = stats.clone();
    std::thread::spawn(move || {
        let mut bridge = bridge;
        let mut kids: HashMap<ChildId, (Option<ChildStdin>, Arc<Mutex<Child>>)> = HashMap::new();
        let mut pending = bridge.on_start();
        loop {
            if !pending.is_empty() {
                st.busy_calls.fetch_add(1, Ordering::SeqCst);
            }
            for o in std::mem::take(&mut pending) {
                match o {
                    BridgeOut::ToClient(v) => {
                        let _ = writeln!(agent_write, "{v}");
                        let _ = agent_write.flush();
                    }
                    BridgeOut::ToAgent(_) => {}
                    BridgeOut::Fatal(e) => panic!("fatal: {e}"),
                    BridgeOut::Spawn { child, spec } => {
                        st.spawns.fetch_add(1, Ordering::SeqCst);
                        let mut cmd = Command::new(&spec.program);
                        cmd.args(&spec.args).envs(spec.env.iter().map(|(k, v)| (k, v))).envs(extra_env.iter().map(|(k, v)| (k, v)));
                        if let Some(c) = &spec.cwd {
                            cmd.current_dir(c);
                        }
                        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
                        match cmd.spawn() {
                            Ok(mut c) => {
                                let stdin = c.stdin.take();
                                let stdout = c.stdout.take().unwrap();
                                let c = Arc::new(Mutex::new(c));
                                kids.insert(child, (stdin, c.clone()));
                                let t = tx.clone();
                                let st2 = st.clone();
                                std::thread::spawn(move || {
                                    for line in BufReader::new(stdout).lines() {
                                        let Ok(line) = line else { break };
                                        st2.child_lines.fetch_add(1, Ordering::SeqCst);
                                        let _ = t.send(Ev::Line(child, line));
                                    }
                                    let code = c.lock().unwrap().wait().ok().and_then(|s| s.code());
                                    let _ = t.send(Ev::Exit(child, code));
                                });
                            }
                            Err(e) => pending.extend(bridge.on_child_spawn_failed(child, e.to_string())),
                        }
                    }
                    BridgeOut::ToChild { child, line } => {
                        if let Some((Some(stdin), _)) = kids.get_mut(&child) {
                            let _ = writeln!(stdin, "{line}");
                            let _ = stdin.flush();
                        }
                    }
                    BridgeOut::CloseChild { child } => {
                        if let Some((stdin, _)) = kids.get_mut(&child) {
                            stdin.take();
                        }
                    }
                }
            }
            if !pending.is_empty() {
                continue;
            }
            let Ok(ev) = rx.recv() else { break };
            pending = match ev {
                Ev::Client(v) => bridge.on_client(v),
                Ev::Line(c, l) => bridge.on_child_line(c, &l),
                Ev::Exit(c, code) => {
                    kids.remove(&c);
                    bridge.on_child_exit(c, code)
                }
                Ev::ClientGone => {
                    for (_, (stdin, c)) in kids.drain() {
                        drop(stdin);
                        let _ = c.lock().unwrap().kill();
                    }
                    break;
                }
            };
        }
    });
    (transport, stats)
}

// ---------------------------------------------------------------------- harness

struct H {
    dir: tempfile::TempDir,
    root: PathBuf,
    rt: AgentRuntime,
    host: MemHost,
    wakes: Arc<AtomicU64>,
    events: Vec<RuntimeEvent>,
    stats: Arc<SeamStats>,
    log: PathBuf,
}

fn fake_claude() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake_claude"))
}

fn start(script: Value, tweak: impl FnOnce(&mut ClaudeConfig)) -> H {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.txt"), "hello world\n").unwrap();
    let script_path = dir.path().join("script.json");
    std::fs::write(&script_path, script.to_string().replace("$ROOT", &root.to_string_lossy())).unwrap();
    let log = dir.path().join("fake.log");
    let help = "--permission-mode <m> (choices: \"acceptEdits\", \"manual\", \"plan\")\n--setting-sources\n--strict-mcp-config\n--include-partial-messages\n--disallowedTools\n--settings\n--model\n--append-system-prompt\n--add-dir\n  auth   Manage\n";
    let mut cfg = ClaudeConfig::new(fake_claude(), CliFeatures::from_help(help, None), 7);
    tweak(&mut cfg);
    let (transport, stats) = mini_seam(
        ClaudeBridge::new(cfg),
        vec![("FAKE_CLAUDE_SCRIPT".into(), script_path.to_string_lossy().into_owned()), ("FAKE_CLAUDE_LOG".into(), log.to_string_lossy().into_owned())],
    );
    let wakes = Arc::new(AtomicU64::new(0));
    let w = wakes.clone();
    let waker: Waker = Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    });
    let conn = AgentConnection::start(transport, ConnectionConfig::default(), waker).unwrap();
    let pc = PolicyConfig {
        trusted: true,
        roots: vec![root.clone()],
        editor_dirs: vec![root.parent().unwrap().join("state")],
        home: Some(root.parent().unwrap().join("home")),
        ..Default::default()
    };
    let mut rc = RuntimeConfig::new(AgentId(7), "Claude Code");
    rc.preferred_mode = Some("default".into());
    let rt = AgentRuntime::new(conn, Policy::new(pc), Box::new(StdFs), rc);
    H { dir, root, rt, host: MemHost::default(), wakes, events: vec![], stats, log }
}

impl H {
    fn until(&mut self, what: &str, d: Duration, pred: impl Fn(&RuntimeEvent) -> bool) -> RuntimeEvent {
        let end = Instant::now() + d;
        loop {
            if let Some(i) = self.events.iter().position(&pred) {
                return self.events.remove(i);
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                panic!("timed out waiting for {what}; events: {:#?}", self.events);
            }
            let evs = self.rt.poll_blocking(&mut self.host, left.min(Duration::from_millis(200)));
            self.events.extend(evs);
        }
    }

    fn session_for(&mut self, purpose: Purpose) -> String {
        if self.rt.init().is_none() {
            self.until("ready", Duration::from_secs(20), |e| matches!(e, RuntimeEvent::Ready(_)));
        }
        let root = self.root.clone();
        self.rt.new_session(&root, purpose).unwrap();
        match self.until("session", Duration::from_secs(20), |e| matches!(e, RuntimeEvent::SessionReady { .. } | RuntimeEvent::SessionFailed { .. })) {
            RuntimeEvent::SessionReady { session } => session,
            other => panic!("{other:?}"),
        }
    }

    fn session(&mut self) -> String {
        self.session_for(Purpose::Chat)
    }

    fn turn_end(&mut self) -> (Option<StopReason>, Option<String>) {
        match self.until("turn end", Duration::from_secs(30), |e| matches!(e, RuntimeEvent::TurnEnded { .. })) {
            RuntimeEvent::TurnEnded { stop, error, .. } => (stop, error),
            _ => unreachable!(),
        }
    }

    fn permission(&mut self) -> PermissionPrompt {
        match self.until("permission", Duration::from_secs(20), |e| matches!(e, RuntimeEvent::PermissionNeeded(_))) {
            RuntimeEvent::PermissionNeeded(p) => p,
            _ => unreachable!(),
        }
    }

    fn answer(&mut self, p: &PermissionPrompt, option_id: &str) {
        let i = p.options.iter().position(|o| matches!(&o.choice, Choice::Agent { option_id: x, .. } if x == option_id)).unwrap_or_else(|| panic!("{option_id} not in {:?}", p.options));
        self.rt.answer(p.id, i, &mut self.host);
    }

    fn agent_text(&self, sid: &str) -> String {
        self.rt
            .session(sid)
            .unwrap()
            .transcript
            .iter()
            .filter_map(|t| match t {
                ferrum_agent::runtime::TranscriptItem::Agent { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Everything the fake CLI logged: its launches and the lines it received.
    fn cli_log(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.log).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    fn cli_got(&self, pred: impl Fn(&Value) -> bool) -> bool {
        self.cli_log().iter().filter_map(|l| l.get("in")).any(pred)
    }

    fn launches(&self) -> Vec<Vec<String>> {
        self.cli_log()
            .iter()
            .filter_map(|l| l.get("argv").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()))
            .collect()
    }
}

fn edit_ask(id: &str) -> Value {
    json!({"subtype":"can_use_tool","tool_name":"Edit","tool_use_id":"toolu_e1",
        "input":{"file_path":"$ROOT/a.txt","old_string":"hello","new_string":"goodbye"},
        "permission_suggestions":[{"type":"addRules","rules":[{"toolName":"Edit"}],"behavior":"allow","destination":"session"}],
        "title":"Claude wants to edit a.txt", "request_id_hint": id})
}

fn edit_turn() -> Value {
    json!([
        {"emit":{"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"toolu_e1","name":"Edit",
            "input":{"file_path":"$ROOT/a.txt","old_string":"hello","new_string":"goodbye"}}]},"parent_tool_use_id":null}},
        {"ask": edit_ask("r1"), "id":"r1",
         "allow":[{"write":{"path":"a.txt","content":"goodbye world\n"}},
                  {"emit":{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_e1","content":"The file has been updated."}]},"parent_tool_use_id":null}},
                  {"text":"Done."}],
         "deny":[{"emit":{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_e1","is_error":true,"content":"The user denied this."}]},"parent_tool_use_id":null}},
                 {"text":"Not changed."}]}
    ])
}

// ---------------------------------------------------------------------- tests

#[test]
fn prompt_streams_text_and_ends_the_turn() {
    let mut h = start(json!({}), |_| {});
    let sid = h.session();
    let init = h.rt.init().unwrap().clone();
    assert!(init.prompt_embedded_context && init.system_prompt);
    let s = h.rt.session(&sid).unwrap();
    assert_eq!(s.mode.as_deref(), Some("default"));
    assert_eq!(s.mode_names.iter().map(|m| m.1.as_str()).collect::<Vec<_>>(), ["Ask", "Auto-edit", "Plan"]);
    assert!(s.config_options.iter().any(|o| o.id == "model" && o.values.iter().any(|v| v.0 == "haiku")));
    h.rt.prompt(&sid, "Reply with the single word OK").unwrap();
    let (stop, err) = h.turn_end();
    assert_eq!(stop, Some(StopReason::EndTurn), "{err:?}");
    assert_eq!(h.agent_text(&sid), "OK");
    assert_eq!(h.rt.session(&sid).unwrap().usage, Some((115, 200000)));
    // the exact launch
    let l = h.launches();
    assert_eq!(l.len(), 1);
    let a = l[0].join(" ");
    assert!(a.starts_with("-p --output-format stream-json --input-format stream-json --verbose --permission-prompt-tool stdio"), "{a}");
    assert!(a.contains("--permission-mode manual") && a.contains("--setting-sources user") && a.contains("--strict-mcp-config"), "{a}");
    assert!(a.contains(&format!("--session-id {sid}")), "{a}");
    assert!(h.cli_got(|v| v["type"] == "user" && v["message"]["content"][0]["text"] == "Reply with the single word OK"));
}

#[test]
fn edit_with_permission_allow() {
    let mut h = start(json!({"turns":[edit_turn()]}), |_| {});
    let sid = h.session();
    h.rt.prompt(&sid, "Change hello to goodbye in a.txt").unwrap();
    let p = h.permission();
    assert!(p.agent_side);
    let facts = p.facts.join("\n");
    assert!(facts.contains("a.txt"), "{facts}");
    let labels: Vec<&str> = p.options.iter().map(|o| o.label.as_str()).collect();
    assert!(labels.iter().any(|l| l.contains("Always allow Edit for this session")), "{labels:?}");
    // the card belongs to the tool call the transcript shows, with its diff
    let tc = h.rt.session(&sid).unwrap().tool_calls.get("toolu_e1").cloned().expect("tool call row");
    assert!(matches!(&tc.content.as_ref().unwrap()[0], ferrum_agent::protocol::ToolContent::Diff { new_text, .. } if new_text == "goodbye"));
    assert_eq!(std::fs::read_to_string(h.root.join("a.txt")).unwrap(), "hello world\n", "nothing happens before the answer");
    h.answer(&p, "allow");
    let (stop, err) = h.turn_end();
    assert_eq!(stop, Some(StopReason::EndTurn), "{err:?}");
    assert_eq!(std::fs::read_to_string(h.root.join("a.txt")).unwrap(), "goodbye world\n");
    assert!(h.cli_got(|v| v["type"] == "control_response" && v["response"]["response"]["behavior"] == "allow"));
    let tc = h.rt.session(&sid).unwrap().tool_calls.get("toolu_e1").cloned().unwrap();
    assert_eq!(tc.status, Some(ferrum_agent::protocol::ToolStatus::Completed));
}

#[test]
fn edit_with_permission_deny() {
    let mut h = start(json!({"turns":[edit_turn()]}), |_| {});
    let sid = h.session();
    h.rt.prompt(&sid, "Change hello to goodbye in a.txt").unwrap();
    let p = h.permission();
    h.answer(&p, "reject");
    let (stop, _) = h.turn_end();
    assert_eq!(stop, Some(StopReason::EndTurn));
    assert_eq!(std::fs::read_to_string(h.root.join("a.txt")).unwrap(), "hello world\n");
    assert!(h.cli_got(|v| v["response"]["response"]["behavior"] == "deny"));
    assert!(!h.cli_got(|v| v["response"]["response"]["behavior"] == "allow"));
    assert_eq!(h.rt.session(&sid).unwrap().tool_calls["toolu_e1"].status, Some(ferrum_agent::protocol::ToolStatus::Failed));
}

#[test]
fn bash_with_permission() {
    let turn = json!([
        {"ask":{"subtype":"can_use_tool","tool_name":"Bash","tool_use_id":"toolu_b1","input":{"command":"ls -la","description":"List files"}}, "id":"rb",
         "allow":[{"emit":{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_b1","content":"a.txt"}]}}},{"text":"Listed."}]}
    ]);
    let mut h = start(json!({"turns":[turn]}), |_| {});
    let sid = h.session();
    h.rt.prompt(&sid, "list the files").unwrap();
    let p = h.permission();
    assert!(p.facts.join("\n").contains("ls -la") || p.claims.join("\n").contains("ls -la"), "{p:?}");
    let tc = h.rt.session(&sid).unwrap().tool_calls.get("toolu_b1").cloned().unwrap();
    assert_eq!(tc.kind, Some(ferrum_agent::protocol::ToolKind::Execute));
    h.answer(&p, "allow");
    assert_eq!(h.turn_end().0, Some(StopReason::EndTurn));
    assert!(h.cli_got(|v| v["response"]["request_id"] == "rb" && v["response"]["response"]["behavior"] == "allow"));
}

#[test]
fn cancel_mid_turn() {
    let turn = json!([{"text":"Working"},{"wait_interrupt":[]}]);
    let mut h = start(json!({"turns":[turn]}), |_| {});
    let sid = h.session();
    h.rt.prompt(&sid, "do a long thing").unwrap();
    h.until("text", Duration::from_secs(10), |e| matches!(e, RuntimeEvent::SessionChanged { .. }));
    h.rt.cancel(&sid);
    let (stop, err) = h.turn_end();
    assert_eq!(stop, Some(StopReason::Cancelled), "{err:?}");
    assert!(h.cli_got(|v| v["request"]["subtype"] == "interrupt"));
    // a pending permission is denied with interrupt on cancel
    let turn = json!([{"ask": edit_ask("r1"), "id":"r1"}]);
    let mut h = start(json!({"turns":[turn]}), |_| {});
    let sid = h.session();
    h.rt.prompt(&sid, "edit").unwrap();
    let _p = h.permission();
    h.rt.cancel(&sid);
    let (stop, _) = h.turn_end();
    assert_eq!(stop, Some(StopReason::Cancelled));
    assert!(h.cli_got(|v| v["response"]["response"]["behavior"] == "deny" && v["response"]["response"]["interrupt"] == true));
    assert!(!h.cli_got(|v| v["response"]["response"]["behavior"] == "allow"));
}

#[test]
fn mode_switch_success_and_failure() {
    let mut h = start(json!({}), |_| {});
    let sid = h.session();
    h.rt.set_mode(&sid, "acceptEdits");
    h.until("mode", Duration::from_secs(10), |e| matches!(e, RuntimeEvent::ModeChanged { mode, .. } if mode == "acceptEdits"));
    assert!(h.cli_got(|v| v["request"]["subtype"] == "set_permission_mode" && v["request"]["mode"] == "acceptEdits"));
    // unattended modes are refused by the bridge without reaching the CLI
    h.rt.set_mode(&sid, "bypassPermissions");
    h.until("refusal", Duration::from_secs(10), |e| matches!(e, RuntimeEvent::Notice(n) if n.contains("did not switch")));
    assert!(!h.cli_got(|v| v["request"]["mode"] == "bypassPermissions"));

    let mut h = start(json!({"set_mode":"error"}), |_| {});
    let sid = h.session();
    h.rt.set_mode(&sid, "plan");
    match h.until("notice", Duration::from_secs(10), |e| matches!(e, RuntimeEvent::Notice(_))) {
        RuntimeEvent::Notice(n) => assert!(n.contains("Cannot set permission mode"), "{n}"),
        _ => unreachable!(),
    }
    assert_eq!(h.rt.session(&sid).unwrap().mode.as_deref(), Some("default"), "the mode stays until the CLI confirms");
}

#[test]
fn not_logged_in() {
    let turn = json!([
        {"emit":{"type":"assistant","error":"authentication_failed","message":{"id":"x","content":[{"type":"text","text":"Not logged in · Please run /login"}]},"parent_tool_use_id":null}},
        {"emit":{"type":"result","subtype":"success","is_error":true,"result":"Not logged in · Please run /login","session_id":"$SID"}}
    ]);
    let mut h = start(json!({"turns":[turn]}), |_| {});
    let sid = h.session();
    h.rt.prompt(&sid, "hi").unwrap();
    let (stop, err) = h.turn_end();
    assert_eq!(stop, None);
    let err = err.unwrap();
    assert!(err.contains("/login") && err.contains("claude auth login") && err.contains("never sees your credentials"), "{err}");
}

#[test]
fn exit_mid_turn_then_resume() {
    let mut h = start(json!({"turns":[[{"text":"partial"},{"exit":3}]],"resume_turns":[]}), |_| {});
    let sid = h.session();
    h.rt.prompt(&sid, "go").unwrap();
    let (stop, err) = h.turn_end();
    assert_eq!(stop, None);
    let err = err.unwrap();
    assert!(err.contains("exited (exit code 3)"), "{err}");
    assert!(h.rt.is_alive(), "one session's process exiting does not end the connection");
    // the next prompt starts Claude Code again with --resume
    h.rt.prompt(&sid, "go on").unwrap();
    assert_eq!(h.turn_end().0, Some(StopReason::EndTurn));
    let l = h.launches();
    assert_eq!(l.len(), 2);
    assert!(l[1].join(" ").contains(&format!("--resume {sid}")), "{:?}", l[1]);
}

#[test]
fn exit_while_starting_fails_the_session() {
    let mut h = start(json!({"init":{"exit":1}}), |_| {});
    h.until("ready", Duration::from_secs(20), |e| matches!(e, RuntimeEvent::Ready(_)));
    let root = h.root.clone();
    h.rt.new_session(&root, Purpose::Chat).unwrap();
    match h.until("fail", Duration::from_secs(20), |e| matches!(e, RuntimeEvent::SessionFailed { .. })) {
        RuntimeEvent::SessionFailed { error } => assert!(error.contains("exited while starting") && error.contains("/login"), "{error}"),
        _ => unreachable!(),
    }
}

#[test]
fn unknown_and_malformed_lines_are_ignored() {
    let turn = json!([
        {"emit":{"type":"brand_new_message","x":1}},
        {"emit":{"type":"system","subtype":"hook_started","hook_id":"h"}},
        {"emit":{"type":"keep_alive"}},
        {"emit":{"type":"control_request","request_id":"weird","request":{"subtype":"elicitation","message":"?"}}},
        {"emit":"not an object"},
        {"text":"still fine"}
    ]);
    let mut h = start(json!({"turns":[turn]}), |_| {});
    let sid = h.session();
    h.rt.prompt(&sid, "x").unwrap();
    assert_eq!(h.turn_end().0, Some(StopReason::EndTurn));
    assert_eq!(h.agent_text(&sid), "still fine");
    assert!(h.cli_got(|v| v["response"]["request_id"] == "weird" && v["response"]["subtype"] == "error"), "unknown control requests get an error");
}

#[test]
fn chat_and_inline_sessions_are_separate_processes() {
    let mut h = start(json!({}), |_| {});
    let chat = h.session();
    let inline = h.session_for(Purpose::InlineEdit);
    assert_ne!(chat, inline);
    let l = h.launches();
    assert_eq!(l.len(), 2);
    assert!(l[1].iter().any(|a| a.starts_with("--append-system-prompt=")), "the inline note goes in as a system prompt append");
    h.rt.set_config_option(&inline, "model", "haiku");
    h.until("model", Duration::from_secs(10), |e| matches!(e, RuntimeEvent::SessionChanged { session } if *session == inline));
    h.rt.prompt(&inline, "x").unwrap();
    assert_eq!(h.turn_end().0, Some(StopReason::EndTurn));
    assert!(h.cli_got(|v| v["request"]["subtype"] == "set_model" && v["request"]["model"] == "haiku"));
    h.rt.prompt(&chat, "y").unwrap();
    assert_eq!(h.turn_end().0, Some(StopReason::EndTurn));
}

#[test]
fn idle_session_costs_no_wakes() {
    let mut h = start(json!({}), |_| {});
    let sid = h.session();
    h.rt.prompt(&sid, "x").unwrap();
    h.turn_end();
    let _ = h.rt.poll_blocking(&mut h.host, Duration::from_millis(50));
    let (w, busy, lines) = (h.wakes.load(Ordering::SeqCst), h.stats.busy_calls.load(Ordering::SeqCst), h.stats.child_lines.load(Ordering::SeqCst));
    // idle: no events within the window (a blocking wait, not a sleep)
    let evs = h.rt.poll_blocking(&mut h.host, Duration::from_millis(500));
    assert!(evs.is_empty(), "{evs:?}");
    assert_eq!(h.wakes.load(Ordering::SeqCst), w, "no UI wakes while idle");
    assert_eq!(h.stats.busy_calls.load(Ordering::SeqCst), busy);
    assert_eq!(h.stats.child_lines.load(Ordering::SeqCst), lines);
}

