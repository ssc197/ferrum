//! The Vault: `_ferrum/mcp` and the connection card in the runtime. The agent is
//! played by hand over `transport::memory_pair()`, so every message the runtime sends to
//! it (and every one it does not send) is seen.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use common::MemHost;
use ferrum_agent::activity::{Kind, Status};
use ferrum_agent::connection::{AgentConnection, ConnectionConfig};
use ferrum_agent::jsonrpc::codes;
use ferrum_agent::policy::{Policy, PolicyConfig, StdFs};
use ferrum_agent::protocol::{MAX_MCP_MESSAGE, McpRequest};
use ferrum_agent::runtime::{AgentRuntime, Choice, ConnectionCard, McpEnd, McpReqId, PermissionPrompt, PromptId, Purpose, RuntimeConfig, RuntimeEvent};
use ferrum_agent::transport::memory_pair;
use ferrum_text::oplog::AgentId;
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(20);

struct Wire {
    _dir: tempfile::TempDir,
    root: PathBuf,
    rt: AgentRuntime,
    host: MemHost,
    /// Messages from the runtime to the agent, in order.
    rx: Receiver<Value>,
    /// Every message the agent received so far.
    seen: Vec<Value>,
    /// The agent's output (dropping it closes the connection from the agent's side).
    out: Option<Box<dyn Write + Send>>,
    events: Vec<RuntimeEvent>,
    next_id: i64,
}

impl Wire {
    fn start(servers: &[&str]) -> Wire {
        Wire::start_with(servers, |_| {})
    }

    fn start_with(servers: &[&str], f: impl FnOnce(&mut RuntimeConfig)) -> Wire {
        let (t, (agent_in, agent_out)) = memory_pair().unwrap();
        let conn = AgentConnection::start(t, ConnectionConfig::default(), Arc::new(|| {})).unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for l in BufReader::new(agent_in).lines() {
                let Ok(l) = l else { break };
                if let Ok(v) = serde_json::from_str::<Value>(&l)
                    && tx.send(v).is_err()
                {
                    break;
                }
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let cfg = PolicyConfig { trusted: true, roots: vec![root.clone()], ..Default::default() };
        let mut rc = RuntimeConfig::new(AgentId(7), "Fake Agent");
        rc.mcp_servers = servers.iter().map(|s| s.to_string()).collect();
        f(&mut rc);
        let rt = AgentRuntime::new(conn, Policy::new(cfg), Box::new(StdFs), rc);
        let mut w = Wire { _dir: dir, root, rt, host: MemHost::default(), rx, seen: vec![], out: Some(agent_out), events: vec![], next_id: 1000 };
        let init = w.next_from_client("initialize");
        assert_eq!(init["method"], "initialize");
        w.send(json!({"jsonrpc": "2.0", "id": init["id"], "result": {"protocolVersion": 1, "agentCapabilities": {}}}));
        w.until("ready", |e| matches!(e, RuntimeEvent::Ready(_)));
        w
    }

    fn send(&mut self, v: Value) {
        let mut line = serde_json::to_vec(&v).unwrap();
        line.push(b'\n');
        let o = self.out.as_mut().expect("the agent's output is open");
        o.write_all(&line).unwrap();
        o.flush().unwrap();
    }

    fn drain(&mut self) {
        while let Ok(v) = self.rx.try_recv() {
            self.seen.push(v);
        }
    }

    /// The next message from the client that is not yet consumed and has `method`.
    fn next_from_client(&mut self, method: &str) -> Value {
        let end = Instant::now() + WAIT;
        loop {
            if let Some(i) = self.seen.iter().position(|v| v["method"] == method && v.get("_consumed").is_none()) {
                self.seen[i]["_consumed"] = json!(true);
                return self.seen[i].clone();
            }
            let left = end.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "no {method} from the client; seen {:?}", self.seen);
            let evs = self.rt.poll_blocking(&mut self.host, Duration::from_millis(20));
            self.events.extend(evs);
            if let Ok(v) = self.rx.recv_timeout(Duration::from_millis(20)) {
                self.seen.push(v);
            }
        }
    }

    /// The client's response to the agent's request `id` (polling the runtime meanwhile).
    fn response(&mut self, id: i64) -> Value {
        let end = Instant::now() + WAIT;
        loop {
            self.drain();
            if let Some(v) = self.seen.iter().find(|v| v["id"] == id && v.get("method").is_none() && (v.get("result").is_some() || v.get("error").is_some())) {
                return v.clone();
            }
            let left = end.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "no response to {id}; seen {:?}; events {:?}", self.seen, self.events);
            let evs = self.rt.poll_blocking(&mut self.host, Duration::from_millis(20));
            self.events.extend(evs);
            if let Ok(v) = self.rx.recv_timeout(Duration::from_millis(5)) {
                self.seen.push(v);
            }
        }
    }

    /// Has the client answered the agent's request `id` (so far)?
    fn answered(&mut self, id: i64) -> bool {
        self.drain();
        self.seen.iter().any(|v| v["id"] == id && v.get("method").is_none())
    }

    fn request(&mut self, method: &str, params: Value) -> i64 {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    /// Send a request and wait for its answer.
    fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.request(method, params);
        self.response(id)
    }

    /// Every agent request sent before this one has been handled by the runtime once this
    /// returns (the runtime handles them in order; this one is answered by it).
    fn barrier(&mut self) {
        let r = self.call("fs/read_text_file", json!({"sessionId": "no-such-session", "path": "/nowhere"}));
        assert_eq!(r["error"]["code"], codes::RESOURCE_NOT_FOUND, "{r}");
        self.events.extend(self.rt.take_events());
    }

    fn until(&mut self, what: &str, pred: impl Fn(&RuntimeEvent) -> bool) -> RuntimeEvent {
        let end = Instant::now() + WAIT;
        loop {
            self.events.extend(self.rt.take_events());
            if let Some(i) = self.events.iter().position(&pred) {
                return self.events.remove(i);
            }
            let left = end.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out waiting for {what}; events {:#?}", self.events);
            let evs = self.rt.poll_blocking(&mut self.host, left.min(Duration::from_millis(50)));
            self.events.extend(evs);
        }
    }

    fn session_with(&mut self, purpose: Purpose, sid: &str) -> Value {
        let root = self.root.clone();
        self.rt.new_session(&root, purpose).unwrap();
        let req = self.next_from_client("session/new");
        self.send(json!({"jsonrpc": "2.0", "id": req["id"], "result": {"sessionId": sid}}));
        let ready = self.until("session", |e| matches!(e, RuntimeEvent::SessionReady { .. } | RuntimeEvent::SessionFailed { .. }));
        assert_eq!(ready, RuntimeEvent::SessionReady { session: sid.into() });
        req["params"].clone()
    }

    fn session(&mut self) -> String {
        self.session_with(Purpose::Chat, "s1");
        "s1".into()
    }

    /// A chat session with a running turn.
    fn turn(&mut self) -> String {
        let s = self.session();
        self.rt.prompt(&s, "go").unwrap();
        self.next_from_client("session/prompt");
        s
    }

    fn mcp_params(sid: &str, server: &str, message: Value) -> Value {
        json!({"sessionId": sid, "server": server, "message": message})
    }

    /// Send a `tools/call` (JSON-RPC id `rpc`) over `_ferrum/mcp`; returns the ACP id.
    fn tool_call(&mut self, sid: &str, rpc: Value) -> i64 {
        self.request("_ferrum/mcp", Self::mcp_params(sid, "ferrum", tool_message(rpc)))
    }

    /// A `tools/call` that reaches the app: its [`McpReqId`] (and the ACP id).
    fn pending_call(&mut self, sid: &str, rpc: Value) -> (McpReqId, i64) {
        let acp = self.tool_call(sid, rpc.clone());
        let ev = self.until("McpRequest", |e| matches!(e, RuntimeEvent::McpRequest { message, .. } if message["id"] == rpc));
        let RuntimeEvent::McpRequest { req, .. } = ev else { unreachable!() };
        (req, acp)
    }

    fn mcp_events(&mut self) -> Vec<RuntimeEvent> {
        self.events.extend(self.rt.take_events());
        self.events
            .iter()
            .filter(|e| matches!(e, RuntimeEvent::McpRequest { .. } | RuntimeEvent::McpNotification { .. } | RuntimeEvent::McpCancelled { .. } | RuntimeEvent::ConnectionAnswered { .. }))
            .cloned()
            .collect()
    }

    /// Park `card` for `req`: the prompt shown.
    fn park(&mut self, req: McpReqId, card: ConnectionCard) -> PermissionPrompt {
        let pid = self.rt.park_connection(req, card).expect("parked");
        let ev = self.until("PermissionNeeded", |e| matches!(e, RuntimeEvent::PermissionNeeded(p) if p.id == pid));
        let RuntimeEvent::PermissionNeeded(p) = ev else { unreachable!() };
        p
    }

    fn live(&self, id: PromptId) -> bool {
        self.rt.pending_prompts().any(|p| p.id == id)
    }
}

fn tool_message(rpc: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": rpc, "method": "tools/call", "params": {"name": "fetch", "arguments": {"connection": "loremapi/catalog/stage", "method": "GET", "path": "/api/public/prompts"}}})
}

fn card(rpc_id: &str) -> ConnectionCard {
    ConnectionCard {
        reference: "loremapi/catalog/stage".into(),
        method: "GET".into(),
        url: "https://loremapi.example/api/public/prompts?page=1".into(),
        headers: vec![("accept".into(), "application/json".into())],
        body: vec![],
        body_sha256: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into(),
        body_bytes: 0,
        typed_env: None,
        protected: false,
        write: false,
        deletes: false,
        facts: vec!["Reads from stage".into()],
        reason: None,
        reads_grant_label: None,
        rpc_id: rpc_id.into(),
        limit: false,
    }
}

fn prod_write(rpc_id: &str) -> ConnectionCard {
    ConnectionCard {
        reference: "loremapi/catalog/prod".into(),
        method: "POST".into(),
        body: vec!["{\"name\": \"x\"}".into()],
        body_bytes: 13,
        typed_env: Some("prod".into()),
        protected: true,
        write: true,
        ..card(rpc_id)
    }
}

fn code(r: &Value) -> i64 {
    r["error"]["code"].as_i64().unwrap_or_else(|| panic!("not an error: {r}"))
}

/// The card prompt `p` showed (what `ConnectionAnswered` must carry).
fn shown(p: &PermissionPrompt) -> Box<ConnectionCard> {
    p.connection.clone().expect("a connection card")
}

impl Wire {
    /// Send one raw line (the agent's bytes as they are).
    fn send_raw(&mut self, line: &[u8]) {
        let o = self.out.as_mut().expect("the agent's output is open");
        o.write_all(line).unwrap();
        o.write_all(b"\n").unwrap();
        o.flush().unwrap();
    }

    /// End the running turn of `s` with the agent's answer `result` to its `session/prompt`.
    fn end_turn(&mut self, prompt: &Value, result: Value) {
        let mut m = json!({"jsonrpc": "2.0", "id": prompt["id"]});
        if result.get("code").is_some() {
            m["error"] = result;
        } else {
            m["result"] = result;
        }
        self.send(m);
        self.until("turn end", |e| matches!(e, RuntimeEvent::TurnEnded { .. }));
    }

    /// Every response the client sent to the agent's request `id` so far.
    fn responses(&mut self, id: i64) -> usize {
        self.drain();
        self.seen.iter().filter(|v| v["id"] == id && v.get("method").is_none()).count()
    }
}

#[test]
fn a_connection_without_the_hub_refuses_tool_messages() {
    // the default: no server named, every _ferrum/mcp refused
    assert!(RuntimeConfig::new(AgentId(1), "x").mcp_servers.is_empty());
    let mut w = Wire::start(&[]);
    let s = w.turn();
    let r = w.call("_ferrum/mcp", Wire::mcp_params(&s, "ferrum", tool_message(json!(1))));
    assert_eq!(code(&r), codes::METHOD_NOT_FOUND, "{r}");
    let r = w.call("_ferrum/mcp", Wire::mcp_params(&s, "ferrum", json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1}})));
    assert_eq!(code(&r), codes::METHOD_NOT_FOUND, "{r}");
    w.barrier();
    assert!(w.mcp_events().is_empty(), "{:?}", w.events);
    assert_eq!(w.rt.mcp_pending(&s), 0);

    // a server this connection was not given
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let r = w.call("_ferrum/mcp", Wire::mcp_params(&s, "github", tool_message(json!(1))));
    assert_eq!(code(&r), codes::METHOD_NOT_FOUND, "{r}");
    w.barrier();
    assert!(w.mcp_events().is_empty(), "{:?}", w.events);
    assert_eq!(w.rt.mcp_pending(&s), 0);
}

#[test]
fn a_tool_message_reaches_the_app_and_its_answer_the_agent() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let acp = w.tool_call(&s, json!(7));
    let ev = w.until("McpRequest", |e| matches!(e, RuntimeEvent::McpRequest { .. }));
    let RuntimeEvent::McpRequest { req, session, received: _, turn, server, tool_use: _, message } = ev else { unreachable!() }; // The event carries `received`
    assert_eq!(session, s);
    assert_eq!(Some(turn), w.rt.running_turn().map(|t| t.id));
    assert_eq!(server, "ferrum");
    assert_eq!(message, tool_message(json!(7)));
    assert_eq!(w.rt.mcp_pending(&s), 1);
    assert!(!w.answered(acp), "nothing is answered before the app answers");

    let result = json!({"jsonrpc": "2.0", "id": 7, "result": {"content": [{"type": "text", "text": "{}"}]}});
    assert!(w.rt.answer_mcp(req, result.clone()));
    let r = w.response(acp);
    assert_eq!(r["result"], json!({"message": result}));
    assert_eq!(w.rt.mcp_pending(&s), 0);
    // once
    assert!(!w.rt.answer_mcp(req, json!({"jsonrpc": "2.0", "id": 7, "result": {}})));
    assert!(!w.rt.answer_mcp(McpReqId(999), json!({})));
    w.barrier();
    assert_eq!(w.seen.iter().filter(|v| v["id"] == acp).count(), 1);
}

#[test]
fn only_tool_calls_and_cancels_are_accepted() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.session();
    let cancelled = json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 3, "reason": "x"}});
    // with no turn: acknowledged and passed on
    let r = w.call("_ferrum/mcp", Wire::mcp_params(&s, "ferrum", cancelled.clone()));
    assert_eq!(r["result"], json!({}), "{r}");
    let ev = w.until("McpNotification", |e| matches!(e, RuntimeEvent::McpNotification { .. }));
    assert_eq!(ev, RuntimeEvent::McpNotification { session: s.clone(), server: "ferrum".into(), message: cancelled.clone() });

    w.rt.prompt(&s, "go").unwrap();
    w.next_from_client("session/prompt");
    for m in [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "x", "version": "1"}}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "resources/list"}),
        json!({"jsonrpc": "2.0", "id": 5}),
    ] {
        let r = w.call("_ferrum/mcp", Wire::mcp_params(&s, "ferrum", m.clone()));
        assert_eq!(code(&r), codes::METHOD_NOT_FOUND, "{m}: {r}");
    }
    w.barrier();
    assert!(w.mcp_events().is_empty(), "{:?}", w.events);

    // while paused: acknowledged at once, not held
    w.rt.pause();
    let r = w.call("_ferrum/mcp", Wire::mcp_params(&s, "ferrum", cancelled.clone()));
    assert_eq!(r["result"], json!({}), "{r}");
    w.until("McpNotification", |e| matches!(e, RuntimeEvent::McpNotification { .. }));
}

#[test]
fn set_mcp_servers_closes_and_opens() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let (req, acp) = w.pending_call(&s, json!(1));
    let p = w.park(req, card("1"));
    w.rt.set_mcp_servers(vec![]);
    let r = w.response(acp);
    assert_eq!(code(&r), codes::REQUEST_CANCELLED, "{r}");
    w.until("McpCancelled", |e| *e == RuntimeEvent::McpCancelled { req, why: McpEnd::Stopped });
    w.until("PermissionResolved", |e| *e == RuntimeEvent::PermissionResolved { id: p.id });
    assert!(!w.rt.answer_connection(p.id, &Choice::AllowOnce, p.sig, ""));
    assert!(!w.rt.answer_mcp(req, json!({})));
    assert_eq!(w.rt.mcp_pending(&s), 0);
    let r = w.call("_ferrum/mcp", Wire::mcp_params(&s, "ferrum", tool_message(json!(2))));
    assert_eq!(code(&r), codes::METHOD_NOT_FOUND, "{r}");
    w.barrier();
    assert!(!w.mcp_events().iter().any(|e| matches!(e, RuntimeEvent::McpRequest { message, .. } if message["id"] == 2)));

    w.rt.set_mcp_servers(vec!["ferrum".into()]);
    let (_, acp3) = w.pending_call(&s, json!(3));
    assert!(!w.answered(acp3));
    assert_eq!(w.rt.mcp_pending(&s), 1);
    // a held call of a removed server is refused too
    w.rt.pause();
    let acp4 = w.tool_call(&s, json!(4));
    w.barrier();
    w.rt.set_mcp_servers(vec!["other".into()]);
    assert_eq!(code(&w.response(acp4)), codes::REQUEST_CANCELLED);
    assert_eq!(code(&w.response(acp3)), codes::REQUEST_CANCELLED);
    w.rt.resume(&mut w.host);
    w.barrier();
    assert!(!w.mcp_events().iter().any(|e| matches!(e, RuntimeEvent::McpRequest { message, .. } if message["id"] == 4)));
}

#[test]
fn an_inline_session_new_is_marked() {
    let mut w = Wire::start(&["ferrum"]);
    let inline = w.session_with(Purpose::InlineEdit, "inline-1");
    assert_eq!(inline["_meta"]["ferrum"]["purpose"], "inline", "{inline}");
    let chat = w.session_with(Purpose::Chat, "chat-1");
    assert!(chat.pointer("/_meta/ferrum/purpose").is_none(), "{chat}");
    // with the project-skills member: both kept
    let mut w = Wire::start_with(&["ferrum"], |rc| rc.project_skills = true);
    let inline = w.session_with(Purpose::InlineEdit, "inline-2");
    assert_eq!(inline.pointer("/_meta/ferrum/purpose"), Some(&json!("inline")), "{inline}");
    assert_eq!(inline.pointer("/_meta/ferrum/projectSkills"), Some(&json!(true)), "{inline}");
}

#[test]
fn a_tool_call_without_a_turn_is_cancelled() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.session();
    let acp = w.tool_call(&s, json!(1));
    let r = w.response(acp);
    assert_eq!(code(&r), codes::REQUEST_CANCELLED, "{r}");
    assert!(r["error"]["message"].as_str().unwrap().contains("no prompt turn is running"), "{r}");
    w.barrier();
    assert!(w.mcp_events().is_empty(), "{:?}", w.events);
    // a turn that ended: the same
    w.rt.prompt(&s, "go").unwrap();
    let p = w.next_from_client("session/prompt");
    w.send(json!({"jsonrpc": "2.0", "id": p["id"], "result": {"stopReason": "end_turn"}}));
    w.until("turn end", |e| matches!(e, RuntimeEvent::TurnEnded { .. }));
    let acp = w.tool_call(&s, json!(2));
    assert_eq!(code(&w.response(acp)), codes::REQUEST_CANCELLED);
    w.barrier();
    assert!(w.mcp_events().is_empty(), "{:?}", w.events);
}

#[test]
fn unknown_and_inline_sessions_are_refused() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let r = w.call("_ferrum/mcp", Wire::mcp_params("not-a-session", "ferrum", tool_message(json!(1))));
    assert_eq!(code(&r), codes::RESOURCE_NOT_FOUND, "{r}");
    w.session_with(Purpose::InlineEdit, "inline-1");
    w.rt.prompt("inline-1", "edit").unwrap();
    w.next_from_client("session/prompt");
    let r = w.call("_ferrum/mcp", Wire::mcp_params("inline-1", "ferrum", tool_message(json!(2))));
    assert!(r["error"]["message"].as_str().unwrap().contains("inline sessions have no tools"), "{r}");
    let r = w.call("_ferrum/mcp", Wire::mcp_params("inline-1", "ferrum", json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {}})));
    assert!(r.get("error").is_some(), "{r}");
    w.barrier();
    assert!(w.mcp_events().is_empty(), "{:?}", w.events);
    assert_eq!(w.rt.mcp_pending(&s), 0);
    assert_eq!(w.rt.mcp_pending("inline-1"), 0);
}

#[test]
fn oversized_and_malformed_params_are_refused() {
    // the parser itself
    let ok = |server: &str, message: Value| McpRequest::parse(&json!({"sessionId": "s", "server": server, "message": message}));
    assert!(ok("ferrum", json!({})).is_some());
    assert!(ok("a-b_c9", json!({})).is_some());
    assert!(ok(&"a".repeat(64), json!({})).is_some());
    for bad in ["", "../x", "Ferrum", "fer rum", "ferrum/", "f\u{e9}"] {
        assert!(ok(bad, json!({})).is_none(), "{bad:?}");
    }
    assert!(ok(&"a".repeat(65), json!({})).is_none());
    assert!(ok("ferrum", json!([])).is_none());
    assert!(ok("ferrum", json!("x")).is_none());
    assert!(McpRequest::parse(&json!({"server": "ferrum", "message": {}})).is_none());
    assert!(McpRequest::parse(&json!({"sessionId": 3, "server": "ferrum", "message": {}})).is_none());
    assert!(McpRequest::parse(&json!({"sessionId": "s", "message": {}})).is_none());
    assert!(McpRequest::parse(&json!("x")).is_none());
    // the size bound is the compact form, inclusive
    let sized = |n: usize| {
        let base = serde_json::to_vec(&json!({"pad": ""})).unwrap().len();
        json!({"pad": "x".repeat(n - base)})
    };
    assert_eq!(serde_json::to_vec(&sized(MAX_MCP_MESSAGE)).unwrap().len(), MAX_MCP_MESSAGE);
    assert!(ok("ferrum", sized(MAX_MCP_MESSAGE)).is_some());
    assert!(ok("ferrum", sized(MAX_MCP_MESSAGE + 1)).is_none());

    // over the wire
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let big = |n: usize| {
        let mut m = tool_message(json!(1));
        m["params"]["arguments"]["pad"] = json!("");
        let base = serde_json::to_vec(&m).unwrap().len();
        m["params"]["arguments"]["pad"] = json!("x".repeat(n - base));
        m
    };
    let server65 = "a".repeat(65);
    for p in [
        Wire::mcp_params(&s, "ferrum", big(MAX_MCP_MESSAGE + 1)),
        Wire::mcp_params(&s, "../x", tool_message(json!(1))),
        Wire::mcp_params(&s, &server65, tool_message(json!(1))),
        Wire::mcp_params(&s, "ferrum", json!([tool_message(json!(1))])),
        json!({"server": "ferrum", "message": tool_message(json!(1))}),
        json!([]),
    ] {
        let r = w.call("_ferrum/mcp", p);
        assert_eq!(code(&r), codes::INVALID_PARAMS, "{r}");
    }
    // a tools/call without an id is not a call
    let r = w.call("_ferrum/mcp", Wire::mcp_params(&s, "ferrum", json!({"jsonrpc": "2.0", "method": "tools/call", "params": {}})));
    assert_eq!(code(&r), codes::INVALID_PARAMS, "{r}");
    w.barrier();
    assert!(w.mcp_events().is_empty(), "{:?}", w.events);
    // exactly at the bound: carried
    let at = big(MAX_MCP_MESSAGE);
    w.request("_ferrum/mcp", Wire::mcp_params(&s, "ferrum", at.clone()));
    w.until("McpRequest", |e| matches!(e, RuntimeEvent::McpRequest { message, .. } if *message == at));
}

/// A call held by Pause carries the time it first reached the
/// runtime (the agent's wait began then), not the time it passed.
#[test]
fn a_held_call_carries_when_it_was_received() {
    let now = Arc::new(std::sync::atomic::AtomicU64::new(1_000));
    let clock = now.clone();
    let mut w = Wire::start_with(&["ferrum"], move |rc| rc.clock = Arc::new(move || clock.load(std::sync::atomic::Ordering::SeqCst)));
    let s = w.turn();
    w.rt.pause();
    w.tool_call(&s, json!(1));
    w.barrier();
    now.store(901_000, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(w.rt.now_ms(), 901_000);
    w.rt.resume(&mut w.host);
    let evs = w.mcp_events();
    assert!(matches!(&evs[0], RuntimeEvent::McpRequest { received: 1_000, .. }), "{evs:?}");
    // not held: received when it passes
    w.tool_call(&s, json!(2));
    let ev = w.until("McpRequest", |e| matches!(e, RuntimeEvent::McpRequest { message, .. } if message["id"] == 2));
    assert!(matches!(ev, RuntimeEvent::McpRequest { received: 901_000, .. }), "{ev:?}");
}

#[test]
fn pause_holds_tool_calls() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    w.rt.pause();
    let a = w.tool_call(&s, json!(1));
    let b = w.tool_call(&s, json!(2));
    w.barrier();
    assert!(w.mcp_events().is_empty(), "{:?}", w.events);
    assert!(!w.answered(a) && !w.answered(b));
    w.rt.step(&mut w.host);
    let evs = w.mcp_events();
    assert_eq!(evs.len(), 1, "{evs:?}");
    assert!(matches!(&evs[0], RuntimeEvent::McpRequest { message, .. } if message["id"] == 1));
    w.rt.resume(&mut w.host);
    let evs = w.mcp_events();
    assert_eq!(evs.len(), 2, "{evs:?}");
    assert!(matches!(&evs[1], RuntimeEvent::McpRequest { message, .. } if message["id"] == 2));
    assert_eq!(w.rt.mcp_pending(&s), 2);
    // a held call of a cancelled turn is answered cancelled
    w.rt.pause();
    let c = w.tool_call(&s, json!(3));
    w.barrier();
    w.rt.cancel(&s);
    assert_eq!(code(&w.response(c)), codes::REQUEST_CANCELLED);
}

#[test]
fn a_connection_card_has_deny_first_and_the_right_options() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let (req, _) = w.pending_call(&s, json!(1));
    let mut c = card("1");
    c.reads_grant_label = Some("Always Allow Reads of loremapi stage in This Folder".into());
    let p = w.park(req, c.clone());
    assert_eq!(p.title, "Send a request to loremapi/catalog/stage?");
    assert_eq!(p.session, s);
    assert_eq!(p.connection.as_deref(), Some(&c));
    assert_eq!(p.default_option, 0);
    assert!(p.dangerous);
    assert!(p.questions.is_empty());
    let opts: Vec<(&str, &Choice)> = p.options.iter().map(|o| (o.label.as_str(), &o.choice)).collect();
    assert_eq!(
        opts,
        vec![("Deny", &Choice::Deny), ("Allow Once", &Choice::AllowOnce), ("Always Allow Reads of loremapi stage in This Folder", &Choice::AllowReadsInFolder)]
    );
    assert!(Choice::AllowReadsInFolder.allows() && Choice::AllowReadsInFolder.needs_deliberate());
    // one card per call at a time
    assert!(w.rt.park_connection(req, card("1")).is_none());
    // the activity log records it as a permission
    assert!(w.rt.activity().entries().iter().any(|e| matches!(&e.kind, Kind::Permission { what, .. } if what == "Send a request to loremapi/catalog/stage?")));
    assert!(w.rt.answer_connection(p.id, &Choice::Deny, p.sig, ""));

    // without a grant label: no third option
    let (req2, _) = w.pending_call(&s, json!(2));
    let p = w.park(req2, card("2"));
    assert_eq!(p.options.iter().map(|o| o.choice.clone()).collect::<Vec<_>>(), vec![Choice::Deny, Choice::AllowOnce]);
    // the reads grant is never offered for a write or a protected environment
    let (req3, _) = w.pending_call(&s, json!(3));
    let mut c = prod_write("3");
    c.reads_grant_label = Some("Always Allow Reads".into());
    let p = w.park(req3, c);
    assert!(!p.options.iter().any(|o| o.choice == Choice::AllowReadsInFolder), "{:?}", p.options);
    let (req4, _) = w.pending_call(&s, json!(4));
    let mut c = card("4");
    c.protected = true;
    c.reads_grant_label = Some("Always Allow Reads".into());
    let p = w.park(req4, c);
    assert!(!p.options.iter().any(|o| o.choice == Choice::AllowReadsInFolder), "{:?}", p.options);

    // the limit card
    let (req5, _) = w.pending_call(&s, json!(5));
    let mut c = card("5");
    c.limit = true;
    let p = w.park(req5, c);
    assert_eq!(p.title, "Continue sending requests?");
    let opts: Vec<(&str, &Choice)> = p.options.iter().map(|o| (o.label.as_str(), &o.choice)).collect();
    assert_eq!(opts, vec![("Stop", &Choice::Deny), ("Allow 200 More", &Choice::AllowOnce)]);

    // no card for a call that does not exist, nor for a protected write without its name
    assert!(w.rt.park_connection(McpReqId(999), card("9")).is_none());
    let (req6, _) = w.pending_call(&s, json!(6));
    let mut c = prod_write("6");
    c.typed_env = None;
    assert!(w.rt.park_connection(req6, c).is_none());
    let mut c = prod_write("6");
    c.typed_env = Some(" ".into());
    assert!(w.rt.park_connection(req6, c).is_none());
}

#[test]
fn allow_only_through_answer_connection() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let (req, acp) = w.pending_call(&s, json!(1));
    let mut c = card("1");
    c.reads_grant_label = Some("Always Allow Reads".into());
    let p = w.park(req, c);
    let host = &mut w.host;
    assert!(!w.rt.answer(p.id, &Choice::AllowOnce, Some(p.sig), host));
    assert!(!w.rt.answer(p.id, &Choice::AllowOnce, None, host));
    assert!(!w.rt.answer(p.id, &Choice::AllowReadsInFolder, Some(p.sig), host));
    assert!(!w.rt.answer(p.id, &Choice::AllowSession, Some(p.sig), host));
    assert!(w.live(p.id));
    assert!(!w.mcp_events().iter().any(|e| matches!(e, RuntimeEvent::ConnectionAnswered { .. })));
    // a choice the card does not offer
    assert!(!w.rt.answer_connection(p.id, &Choice::AllowSession, p.sig, ""));
    assert!(w.rt.answer_connection(p.id, &Choice::AllowReadsInFolder, p.sig, ""));
    w.until("resolved", |e| *e == RuntimeEvent::PermissionResolved { id: p.id });
    w.until("answered", |e| *e == RuntimeEvent::ConnectionAnswered { prompt: p.id, card: shown(&p), req, choice: Choice::AllowReadsInFolder });
    assert!(!w.live(p.id));
    // the runtime does not answer the agent on a decision: the app does
    w.barrier();
    assert!(!w.answered(acp));
    assert_eq!(w.rt.mcp_pending(&s), 1);
    // twice: nothing
    assert!(!w.rt.answer_connection(p.id, &Choice::AllowOnce, p.sig, ""));
    assert!(w.rt.answer_mcp(req, json!({"jsonrpc": "2.0", "id": 1, "result": {}})));
    assert!(w.response(acp).get("result").is_some());

    // Deny through answer(): accepted, reported, the agent still not answered by the runtime
    let (req2, acp2) = w.pending_call(&s, json!(2));
    let p = w.park(req2, card("2"));
    assert!(w.rt.answer(p.id, &Choice::Deny, Some(p.sig.wrapping_add(1)), &mut w.host));
    w.until("answered", |e| *e == RuntimeEvent::ConnectionAnswered { prompt: p.id, card: shown(&p), req: req2, choice: Choice::Deny });
    w.barrier();
    assert!(!w.answered(acp2));
    assert!(w.rt.activity().entries().iter().any(|e| e.status == Status::Denied && matches!(&e.kind, Kind::Permission { allowed: Some(false), .. })));
    // deny_prompt too
    let (req3, _) = w.pending_call(&s, json!(3));
    let p = w.park(req3, card("3"));
    assert!(w.rt.deny_prompt(p.id, &mut w.host));
    w.until("answered", |e| *e == RuntimeEvent::ConnectionAnswered { prompt: p.id, card: shown(&p), req: req3, choice: Choice::Deny });
}

#[test]
fn a_protected_write_needs_the_typed_name() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let (req, _) = w.pending_call(&s, json!(1));
    let p = w.park(req, prod_write("1"));
    for typed in ["", "Prod", "prod ", " prod", "PROD", "pro", "prodd"] {
        assert!(!w.rt.answer_connection(p.id, &Choice::AllowOnce, p.sig, typed), "{typed:?}");
        assert!(w.live(p.id));
    }
    assert!(w.rt.answer_connection(p.id, &Choice::AllowOnce, p.sig, "prod"));
    w.until("answered", |e| *e == RuntimeEvent::ConnectionAnswered { prompt: p.id, card: shown(&p), req, choice: Choice::AllowOnce });
    // Deny needs no name
    let (req2, _) = w.pending_call(&s, json!(2));
    let p = w.park(req2, prod_write("2"));
    assert!(w.rt.answer_connection(p.id, &Choice::Deny, p.sig, ""));
}

#[test]
fn a_protected_read_needs_no_typed_name() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let (req, _) = w.pending_call(&s, json!(1));
    let mut c = card("1");
    c.protected = true;
    c.reference = "loremapi/catalog/prod".into();
    let p = w.park(req, c);
    assert!(w.rt.answer_connection(p.id, &Choice::AllowOnce, p.sig, ""));
    w.until("answered", |e| *e == RuntimeEvent::ConnectionAnswered { prompt: p.id, card: shown(&p), req, choice: Choice::AllowOnce });
}

#[test]
fn a_stale_signature_never_allows() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let (req, _) = w.pending_call(&s, json!(1));
    let p = w.park(req, prod_write("1"));
    assert!(!w.rt.answer_connection(p.id, &Choice::AllowOnce, p.sig.wrapping_add(1), "prod"));
    assert!(!w.rt.answer_connection(p.id, &Choice::AllowOnce, 0, "prod"));
    assert!(!w.rt.answer(p.id, &Choice::AllowOnce, Some(p.sig.wrapping_add(1)), &mut w.host));
    assert!(w.live(p.id));
    assert!(!w.mcp_events().iter().any(|e| matches!(e, RuntimeEvent::ConnectionAnswered { .. })));
    assert!(!w.rt.answer_connection(PromptId(p.id.0 + 100), &Choice::AllowOnce, p.sig, "prod"));
    assert!(w.rt.answer_connection(p.id, &Choice::AllowOnce, p.sig, "prod"));
}

#[test]
fn the_same_rpc_id_supersedes_and_others_do_not() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let (r1, a1) = w.pending_call(&s, json!(7));
    let (r2, a2) = w.pending_call(&s, json!(8));
    let p1 = w.park(r1, card("7"));
    let p2 = w.park(r2, card("8"));
    assert!(w.live(p1.id) && w.live(p2.id));
    assert!(!w.events.iter().any(|e| matches!(e, RuntimeEvent::PermissionSuperseded { .. })), "{:?}", w.events);
    assert!(!w.mcp_events().iter().any(|e| matches!(e, RuntimeEvent::McpCancelled { .. })));

    // another session's id 7 is another call
    w.session_with(Purpose::Chat, "s2");
    w.rt.prompt("s2", "go").unwrap();
    w.next_from_client("session/prompt");
    let (r9, _) = w.pending_call("s2", json!(7));
    let p9 = w.park(r9, card("7"));
    assert!(w.live(p1.id) && w.live(p9.id));

    // the agent sent id 7 again: the first card is superseded, its call ends
    let (r3, a3) = w.pending_call(&s, json!(7));
    let p3 = w.park(r3, card("7"));
    let ev = w.until("superseded", |e| matches!(e, RuntimeEvent::PermissionSuperseded { .. }));
    let RuntimeEvent::PermissionSuperseded { old, new, .. } = ev else { unreachable!() };
    assert_eq!((old, new), (p1.id, Some(p3.id)));
    w.until("McpCancelled", |e| *e == RuntimeEvent::McpCancelled { req: r1, why: McpEnd::Superseded });
    assert_eq!(code(&w.response(a1)), codes::REQUEST_CANCELLED);
    assert!(!w.live(p1.id));
    assert!(!w.rt.answer_connection(p1.id, &Choice::AllowOnce, p1.sig, ""));
    assert!(!w.rt.answer_mcp(r1, json!({})));
    assert!(w.live(p2.id) && w.live(p3.id) && w.live(p9.id));
    w.barrier();
    assert!(!w.answered(a2) && !w.answered(a3));
    assert_eq!(w.rt.mcp_pending(&s), 2);
    assert!(w.rt.answer_connection(p3.id, &Choice::AllowOnce, p3.sig, ""));
    assert!(w.rt.answer_connection(p2.id, &Choice::AllowOnce, p2.sig, ""));
}

#[test]
fn stop_exit_and_drop_answer_cancelled_and_end_the_cards() {
    // Stop
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let (ra, aa) = w.pending_call(&s, json!(1));
    let (rb, ab) = w.pending_call(&s, json!(2));
    let pa = w.park(ra, prod_write("1"));
    w.rt.cancel(&s);
    assert_eq!(code(&w.response(aa)), codes::REQUEST_CANCELLED);
    assert_eq!(code(&w.response(ab)), codes::REQUEST_CANCELLED);
    w.until("resolved", |e| *e == RuntimeEvent::PermissionResolved { id: pa.id });
    w.until("a", |e| *e == RuntimeEvent::McpCancelled { req: ra, why: McpEnd::Stopped });
    w.until("b", |e| *e == RuntimeEvent::McpCancelled { req: rb, why: McpEnd::Stopped });
    assert!(!w.rt.answer_connection(pa.id, &Choice::AllowOnce, pa.sig, "prod"));
    assert!(!w.rt.answer_mcp(ra, json!({})));
    assert!(!w.rt.answer_mcp(rb, json!({})));
    assert_eq!(w.rt.mcp_pending(&s), 0);
    w.barrier();
    assert_eq!(w.seen.iter().filter(|v| v["id"] == aa).count(), 1, "answered once");
    assert!(w.rt.activity().entries().iter().any(|e| e.status == Status::Cancelled && matches!(&e.kind, Kind::Permission { what, .. } if what.starts_with("Send a request"))));

    // the agent exits
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let (ra, _) = w.pending_call(&s, json!(1));
    let (rb, _) = w.pending_call(&s, json!(2));
    let pa = w.park(ra, card("1"));
    w.out = None;
    w.until("exited", |e| matches!(e, RuntimeEvent::AgentExited { .. }));
    let evs = w.mcp_events();
    assert!(evs.contains(&RuntimeEvent::McpCancelled { req: ra, why: McpEnd::Exited }), "{evs:?}");
    assert!(evs.contains(&RuntimeEvent::McpCancelled { req: rb, why: McpEnd::Exited }), "{evs:?}");
    assert_eq!(w.events.iter().filter(|e| **e == RuntimeEvent::PermissionResolved { id: pa.id }).count(), 1);
    assert!(!w.rt.answer_connection(pa.id, &Choice::AllowOnce, pa.sig, ""));
    assert!(!w.rt.answer_mcp(ra, json!({})));
    assert_eq!(w.rt.mcp_pending(&s), 0);

    // the connection is dropped (the chat's runtime goes away)
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let (ra, aa) = w.pending_call(&s, json!(1));
    let (_, ab) = w.pending_call(&s, json!(2));
    w.park(ra, card("1"));
    let Wire { rt, rx, out, .. } = w;
    drop(rt);
    let end = Instant::now() + WAIT;
    let mut got = vec![];
    while got.len() < 2 && Instant::now() < end {
        if let Ok(v) = rx.recv_timeout(Duration::from_millis(50))
            && (v["id"] == aa || v["id"] == ab)
        {
            got.push(v);
        }
    }
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got.iter().all(|v| v["error"]["code"] == codes::REQUEST_CANCELLED), "{got:?}");
    drop(out);
}

#[test]
fn the_agent_stopped_waiting_ends_the_card() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let (req, acp) = w.pending_call(&s, json!(1));
    let p = w.park(req, card("1"));
    w.send(json!({"jsonrpc": "2.0", "method": "$/cancel_request", "params": {"requestId": acp}}));
    w.until("McpCancelled", |e| *e == RuntimeEvent::McpCancelled { req, why: McpEnd::AgentStoppedWaiting });
    w.until("resolved", |e| *e == RuntimeEvent::PermissionResolved { id: p.id });
    assert!(!w.rt.answer_connection(p.id, &Choice::AllowOnce, p.sig, ""));
    assert!(!w.rt.answer_mcp(req, json!({})));
    assert_eq!(w.rt.mcp_pending(&s), 0);
    assert_eq!(McpEnd::AgentStoppedWaiting.text(), "The agent stopped waiting");
    assert!(w.rt.activity().entries().iter().any(|e| matches!(&e.kind, Kind::Permission { answer: Some(a), .. } if a == "The agent stopped waiting")));
    // the agent withdrew it: no answer is sent
    w.barrier();
    assert!(!w.answered(acp));
    // a call without a card, and a held one: the same, silently
    let (req2, acp2) = w.pending_call(&s, json!(2));
    w.send(json!({"jsonrpc": "2.0", "method": "$/cancel_request", "params": {"requestId": acp2}}));
    w.until("McpCancelled", |e| *e == RuntimeEvent::McpCancelled { req: req2, why: McpEnd::AgentStoppedWaiting });
    w.rt.pause();
    let acp3 = w.tool_call(&s, json!(3));
    w.send(json!({"jsonrpc": "2.0", "method": "$/cancel_request", "params": {"requestId": acp3}}));
    w.barrier();
    w.rt.resume(&mut w.host);
    w.barrier();
    assert!(!w.answered(acp2) && !w.answered(acp3));
    assert!(!w.mcp_events().iter().any(|e| matches!(e, RuntimeEvent::McpRequest { message, .. } if message["id"] == 3)));
}

#[test]
fn the_signature_covers_the_whole_request() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let (req, _) = w.pending_call(&s, json!(1));
    let mut base = card("1");
    base.reason = Some("check the prompts".into());
    base.reads_grant_label = Some("Always Allow Reads".into());
    let sig = |w: &mut Wire, c: ConnectionCard| {
        let p = w.park(req, c);
        assert!(w.rt.answer_connection(p.id, &Choice::Deny, p.sig, ""));
        p.sig
    };
    let first = sig(&mut w, base.clone());
    assert_eq!(sig(&mut w, base.clone()), first, "the same content, the same signature");
    type Change = fn(&mut ConnectionCard);
    let changes: Vec<(&str, Change)> = vec![
        ("method", |c| c.method = "HEAD".into()),
        ("url", |c| c.url.push_str("&page=2")),
        ("url host", |c| c.url = c.url.replace("loremapi.example", "loremapi.example.evil")),
        ("header value", |c| c.headers[0].1 = "text/html".into()),
        ("header name", |c| c.headers[0].0 = "accept-language".into()),
        ("header added", |c| c.headers.push(("x-a".into(), "1".into()))),
        ("body", |c| c.body = vec!["{}".into()]),
        ("body sha", |c| c.body_sha256 = "0".repeat(64)),
        ("body bytes", |c| c.body_bytes = 1),
        ("protected", |c| c.protected = true),
        ("write", |c| c.write = true),
        ("deletes", |c| c.deletes = true),
        ("fact", |c| c.facts.push("Writes".into())),
        ("reason", |c| c.reason = Some("other".into())),
        ("rpc id", |c| c.rpc_id = "2".into()),
        ("instance", |c| c.reference = "loremapi/catalog/tst".into()),
    ];
    for (what, change) in changes {
        let mut c = base.clone();
        change(&mut c);
        assert_ne!(sig(&mut w, c), first, "{what} is not covered by the signature");
    }
    // the typed name (a protected write)
    let a = sig(&mut w, prod_write("1"));
    let mut c = prod_write("1");
    c.typed_env = Some("production".into());
    assert_ne!(sig(&mut w, c), a);
}


/// A pending call and a parked card of a turn end with the turn (normal end and error):
/// one cancelled response each, the card closed, a late allow does nothing.
#[test]
fn a_turn_end_ends_its_calls_and_cards() {
    for result in [json!({"stopReason": "end_turn"}), json!({"code": -32603, "message": "boom"})] {
        let mut w = Wire::start(&["ferrum"]);
        let s = w.session();
        w.rt.prompt(&s, "go").unwrap();
        let prompt = w.next_from_client("session/prompt");
        let (ra, aa) = w.pending_call(&s, json!(1));
        let (rb, ab) = w.pending_call(&s, json!(2));
        let pb = w.park(rb, prod_write("2"));
        w.end_turn(&prompt, result.clone());
        assert_eq!(code(&w.response(aa)), codes::REQUEST_CANCELLED, "{result}");
        assert_eq!(code(&w.response(ab)), codes::REQUEST_CANCELLED, "{result}");
        w.until("a", |e| *e == RuntimeEvent::McpCancelled { req: ra, why: McpEnd::TurnEnded });
        w.until("b", |e| *e == RuntimeEvent::McpCancelled { req: rb, why: McpEnd::TurnEnded });
        w.until("resolved", |e| *e == RuntimeEvent::PermissionResolved { id: pb.id });
        assert!(!w.live(pb.id));
        assert_eq!(w.rt.mcp_pending(&s), 0);
        // the late allow, with no turn and in the next turn
        assert!(!w.rt.answer_connection(pb.id, &Choice::AllowOnce, pb.sig, "prod"));
        w.rt.prompt(&s, "again").unwrap();
        w.next_from_client("session/prompt");
        assert!(!w.rt.answer_connection(pb.id, &Choice::AllowOnce, pb.sig, "prod"));
        assert!(!w.rt.answer_mcp(ra, json!({})));
        assert!(!w.rt.answer_mcp(rb, json!({})));
        w.barrier();
        assert!(!w.mcp_events().iter().any(|e| matches!(e, RuntimeEvent::ConnectionAnswered { .. })), "{:?}", w.events);
        assert_eq!((w.responses(aa), w.responses(ab)), (1, 1), "answered once each");
        assert_eq!(McpEnd::TurnEnded.text(), "The turn ended");
    }
}

/// Stop with no running turn: what the turn end already answered is not answered again;
/// a call still held (paused) is answered once.
#[test]
fn stop_with_no_running_turn_answers_each_call_once() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.session();
    w.rt.prompt(&s, "go").unwrap();
    let prompt = w.next_from_client("session/prompt");
    let (ra, aa) = w.pending_call(&s, json!(1));
    let pa = w.park(ra, card("1"));
    w.rt.pause();
    let held = w.tool_call(&s, json!(2));
    w.barrier();
    w.end_turn(&prompt, json!({"stopReason": "end_turn"}));
    assert!(w.rt.running_turn().is_none());
    w.rt.cancel(&s);
    assert_eq!(code(&w.response(held)), codes::REQUEST_CANCELLED);
    w.rt.resume(&mut w.host);
    w.barrier();
    assert_eq!((w.responses(aa), w.responses(held)), (1, 1), "answered once each");
    let cancelled = w.mcp_events().iter().filter(|e| matches!(e, RuntimeEvent::McpCancelled { .. })).count();
    assert_eq!(cancelled, 1, "{:?}", w.events);
    assert!(!w.mcp_events().iter().any(|e| matches!(e, RuntimeEvent::McpRequest { message, .. } if message["id"] == 2)));
    assert!(!w.rt.answer_connection(pa.id, &Choice::AllowOnce, pa.sig, ""));
    assert_eq!(w.rt.mcp_pending(&s), 0);
}

/// A call held by Pause in turn 1 and released in turn 2 is ended, never passed.
#[test]
fn a_held_call_does_not_cross_into_the_next_turn() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.session();
    w.rt.prompt(&s, "go").unwrap();
    let prompt = w.next_from_client("session/prompt");
    w.rt.pause();
    let held = w.tool_call(&s, json!(1));
    w.barrier();
    w.end_turn(&prompt, json!({"stopReason": "end_turn"}));
    w.rt.prompt(&s, "again").unwrap();
    w.next_from_client("session/prompt");
    assert!(w.rt.running_turn().is_some());
    w.rt.resume(&mut w.host);
    assert_eq!(code(&w.response(held)), codes::REQUEST_CANCELLED);
    w.barrier();
    assert!(w.mcp_events().is_empty(), "{:?}", w.events);
    assert_eq!(w.rt.mcp_pending(&s), 0);
    assert_eq!(w.responses(held), 1);
    // a call of the new turn still passes
    w.pending_call(&s, json!(2));
}

/// The supersede key is the JSON-RPC id with its type, taken from the message: 7 and "7"
/// are two calls, and the card's own `rpc_id` text decides nothing.
#[test]
fn seven_and_string_seven_never_supersede() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let (r1, a1) = w.pending_call(&s, json!(7));
    let (r2, a2) = w.pending_call(&s, json!("7"));
    let p1 = w.park(r1, card("7"));
    let p2 = w.park(r2, card("7"));
    assert!(w.live(p1.id) && w.live(p2.id));
    // a card whose rpc_id text claims 7 for another call supersedes nothing
    let (r3, _) = w.pending_call(&s, json!(9));
    let p3 = w.park(r3, card("7"));
    assert!(w.live(p1.id) && w.live(p2.id) && w.live(p3.id));
    assert!(!w.events.iter().any(|e| matches!(e, RuntimeEvent::PermissionSuperseded { .. })), "{:?}", w.events);
    assert!(!w.mcp_events().iter().any(|e| matches!(e, RuntimeEvent::McpCancelled { .. })));
    w.barrier();
    assert!(!w.answered(a1) && !w.answered(a2));
    // the integer 7 sent again supersedes the integer 7 only, whatever its card's text
    let (r4, _) = w.pending_call(&s, json!(7));
    let p4 = w.park(r4, card("something else"));
    w.until("McpCancelled", |e| *e == RuntimeEvent::McpCancelled { req: r1, why: McpEnd::Superseded });
    assert!(!w.live(p1.id) && w.live(p2.id) && w.live(p3.id) && w.live(p4.id));
    // and the string "7" again supersedes the string "7"
    let (r5, _) = w.pending_call(&s, json!("7"));
    w.park(r5, card("7"));
    w.until("McpCancelled", |e| *e == RuntimeEvent::McpCancelled { req: r2, why: McpEnd::Superseded });
    assert!(w.live(p3.id) && w.live(p4.id));
}

/// Pending calls of one chat are capped: over the cap the call is refused, nothing emitted.
#[test]
fn pending_calls_are_capped_per_session() {
    use ferrum_agent::runtime::MAX_MCP_PENDING;
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    for i in 0..MAX_MCP_PENDING {
        w.pending_call(&s, json!(i));
    }
    assert_eq!(w.rt.mcp_pending(&s), MAX_MCP_PENDING);
    let over = w.tool_call(&s, json!("over"));
    let r = w.response(over);
    assert_eq!(code(&r), codes::DENIED_BY_EDITOR, "{r}");
    w.barrier();
    assert!(!w.mcp_events().iter().any(|e| matches!(e, RuntimeEvent::McpRequest { message, .. } if message["id"] == "over")));
    assert_eq!(w.rt.mcp_pending(&s), MAX_MCP_PENDING);
    // another chat is not affected
    w.session_with(Purpose::Chat, "s2");
    w.rt.prompt("s2", "go").unwrap();
    w.next_from_client("session/prompt");
    w.pending_call("s2", json!(1));
}

/// A `_ferrum/mcp` line above the MCP bound plus the envelope is refused from its raw size,
/// before it is parsed: whitespace padding, an escaped member name, and nesting no parser
/// would take all get the error answer with the request's id.
#[test]
fn an_oversized_raw_mcp_line_is_refused_before_parsing() {
    use ferrum_agent::protocol::MAX_MCP_LINE;
    const _: () = assert!(MAX_MCP_LINE > MAX_MCP_MESSAGE && MAX_MCP_LINE <= MAX_MCP_MESSAGE + (64 << 10));
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let msg = serde_json::to_string(&tool_message(json!(1))).unwrap();
    let pad = " ".repeat(MAX_MCP_LINE);
    let lines = [
        (5001, format!(r#"{{"jsonrpc":"2.0","id":5001,"method":"_ferrum/mcp","params":{{"sessionId":"{s}","server":"ferrum","message":{msg}{pad}}}}}"#)),
        (5002, format!(r#"{{"jsonrpc":"2.0","id":5002,"method":"_ferrum\/mcp","params":{{"sessionId":"{s}","server":"ferrum","message":{msg},"x":"{pad}"}}}}"#)),
        (5003, format!(r#"{{"params":{{"sessionId":"{s}","server":"ferrum","message":{msg},"deep":{}{}}},"jsonrpc":"2.0","method":"_ferrum/mcp","id":5003}}"#, "[".repeat(MAX_MCP_LINE / 2 + 1), "]".repeat(MAX_MCP_LINE / 2 + 1))),
    ];
    for (id, line) in &lines {
        assert!(line.len() > MAX_MCP_LINE);
        w.send_raw(line.as_bytes());
        let r = w.response(*id);
        assert_eq!(code(&r), codes::INVALID_PARAMS, "{id}: {}", r["error"]);
        assert!(r["error"]["message"].as_str().unwrap().contains("too large"), "{id}: {}", r["error"]);
    }
    w.barrier();
    assert!(w.mcp_events().is_empty(), "{:?}", w.events);
    // a large line of another method is not touched by this bound
    let id = w.request("x/big", json!({"pad": "x".repeat(MAX_MCP_LINE)}));
    let r = w.response(id);
    assert_eq!(code(&r), codes::METHOD_NOT_FOUND, "{}", r["error"]);
}

/// Tool calls held while paused are bounded in number and in bytes: over the bound the
/// call is refused at once.
#[test]
fn held_tool_calls_are_bounded() {
    use ferrum_agent::runtime::{MAX_MCP_HELD, MAX_MCP_HELD_BYTES};
    // the number
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    w.rt.pause();
    let held: Vec<i64> = (0..MAX_MCP_HELD).map(|i| w.tool_call(&s, json!(i))).collect();
    let over = w.tool_call(&s, json!("over"));
    let r = w.response(over);
    assert_eq!(code(&r), codes::DENIED_BY_EDITOR, "{r}");
    w.barrier();
    assert!(held.iter().all(|a| !w.answered(*a)), "the held calls wait");
    assert!(w.mcp_events().is_empty(), "{:?}", w.events);

    // the bytes
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    w.rt.pause();
    let big = |rpc: i64| {
        let mut m = tool_message(json!(rpc));
        m["params"]["arguments"]["pad"] = json!("x".repeat(MAX_MCP_MESSAGE - 4096));
        m
    };
    let fit = MAX_MCP_HELD_BYTES / MAX_MCP_MESSAGE;
    assert!(fit < MAX_MCP_HELD, "the byte bound is the one reached here");
    let held: Vec<i64> = (0..fit as i64).map(|i| w.request("_ferrum/mcp", Wire::mcp_params(&s, "ferrum", big(i)))).collect();
    let over = w.request("_ferrum/mcp", Wire::mcp_params(&s, "ferrum", big(99)));
    let r = w.response(over);
    assert_eq!(code(&r), codes::DENIED_BY_EDITOR, "{r}");
    // a small one still fits
    let small = w.tool_call(&s, json!(100));
    w.barrier();
    assert!(held.iter().all(|a| !w.answered(*a)) && !w.answered(small), "the held calls wait");
    w.rt.resume(&mut w.host);
    assert_eq!(w.mcp_events().iter().filter(|e| matches!(e, RuntimeEvent::McpRequest { .. })).count(), fit + 1);
}

/// `McpReqId`s come from one process-wide counter: a late answer meant for one runtime's
/// call can never name another runtime's call.
#[test]
fn request_ids_are_unique_across_runtimes() {
    let mut a = Wire::start(&["ferrum"]);
    let mut b = Wire::start(&["ferrum"]);
    let sa = a.turn();
    let sb = b.turn();
    let (ra, _) = a.pending_call(&sa, json!(1));
    let (rb, _) = b.pending_call(&sb, json!(1));
    assert_ne!(ra, rb);
    assert!(!a.rt.answer_mcp(rb, json!({})));
    assert!(!b.rt.answer_mcp(ra, json!({})));
    assert_eq!((a.rt.mcp_pending(&sa), b.rt.mcp_pending(&sb)), (1, 1));
}

/// The second lock on a card that outlived its turn: whatever ends (or fails to end) the
/// turn's calls, an allow is refused unless the call's turn is the session's running turn.
#[test]
fn a_late_allow_after_the_turn_does_nothing() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.session();
    w.rt.prompt(&s, "go").unwrap();
    let prompt = w.next_from_client("session/prompt");
    let (req, _) = w.pending_call(&s, json!(1));
    let p = w.park(req, card("1"));
    w.end_turn(&prompt, json!({"stopReason": "end_turn"}));
    assert!(!w.rt.answer_connection(p.id, &Choice::AllowOnce, p.sig, ""));
    w.rt.prompt(&s, "again").unwrap();
    w.next_from_client("session/prompt");
    assert!(!w.rt.answer_connection(p.id, &Choice::AllowOnce, p.sig, ""));
    w.barrier();
    assert!(!w.mcp_events().iter().any(|e| matches!(e, RuntimeEvent::ConnectionAnswered { .. })), "{:?}", w.events);
}


/// The agent answers a second `session/new` with the id of a session already open: the
/// new session is refused, the open one (its turn, its card) is untouched.
#[test]
fn a_reused_session_id_is_refused_and_the_open_session_untouched() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let turn = w.rt.running_turn().map(|t| t.id);
    let (req, acp) = w.pending_call(&s, json!(1));
    let p = w.park(req, prod_write("1"));
    let root = w.root.clone();
    w.rt.new_session(&root, Purpose::Chat).unwrap();
    let new = w.next_from_client("session/new");
    w.send(json!({"jsonrpc": "2.0", "id": new["id"], "result": {"sessionId": s}}));
    w.until("refused", |e| matches!(e, RuntimeEvent::SessionFailed { .. }));
    w.barrier();
    assert!(!w.events.iter().any(|e| matches!(e, RuntimeEvent::SessionReady { .. })), "{:?}", w.events);
    assert_eq!(w.rt.running_turn().map(|t| t.id), turn);
    assert!(w.live(p.id));
    assert_eq!(w.rt.mcp_pending(&s), 1);
    assert!(!w.answered(acp));
    // the card follows the normal rules
    assert!(!w.rt.answer_connection(p.id, &Choice::AllowOnce, p.sig, "Prod"));
    assert!(w.rt.answer_connection(p.id, &Choice::AllowOnce, p.sig, "prod"));
    w.until("answered", |e| *e == RuntimeEvent::ConnectionAnswered { prompt: p.id, card: shown(&p), req, choice: Choice::AllowOnce });
}

/// A live agent answering `session/prompt` with the "agent exited" code did not exit: its
/// calls end as `TurnEnded`. Only the transport's own answer on an exit means `Exited`.
#[test]
fn an_agent_sent_exit_code_is_a_turn_end() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.session();
    w.rt.prompt(&s, "go").unwrap();
    let prompt = w.next_from_client("session/prompt");
    let (req, acp) = w.pending_call(&s, json!(1));
    w.end_turn(&prompt, json!({"code": codes::AGENT_EXITED, "message": "the agent exited"}));
    assert_eq!(code(&w.response(acp)), codes::REQUEST_CANCELLED);
    w.until("McpCancelled", |e| *e == RuntimeEvent::McpCancelled { req, why: McpEnd::TurnEnded });
    assert!(!w.events.iter().any(|e| matches!(e, RuntimeEvent::AgentExited { .. })));
}

/// `PromptId`s come from one process-wide counter: a stale answer meant for a card of one
/// runtime can never name a card of another.
#[test]
fn prompt_ids_are_unique_across_runtimes() {
    let mut a = Wire::start(&["ferrum"]);
    let mut b = Wire::start(&["ferrum"]);
    let sa = a.turn();
    let sb = b.turn();
    let (ra, _) = a.pending_call(&sa, json!(1));
    let (rb, _) = b.pending_call(&sb, json!(1));
    let pa = a.park(ra, card("1"));
    let pb = b.park(rb, card("1"));
    assert_ne!(pa.id, pb.id);
    assert!(!a.rt.answer_connection(pb.id, &Choice::AllowOnce, pb.sig, ""));
    assert!(!b.rt.answer_connection(pa.id, &Choice::AllowOnce, pa.sig, ""));
    assert!(a.live(pa.id) && b.live(pb.id));
}

/// The activity log records a connection card's answer as
/// the user's decision in its own words (never a button's words, never "sent": what happened
/// to the request is the app's to tell), and a limit card's as what it did to the chat.
#[test]
fn the_activity_log_records_the_decision_not_the_button() {
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let answer_of = |w: &Wire| match &w.rt.activity().entries().last().expect("an entry").kind {
        Kind::Permission { answer, .. } => answer.clone(),
        other => panic!("not a permission entry: {other:?}"),
    };
    let mut grant = card("1");
    grant.reads_grant_label = Some("Always Allow Reads of loremapi stage in This Folder".into());
    let limit = ConnectionCard { limit: true, ..card("4") };
    let limit2 = ConnectionCard { limit: true, ..card("5") };
    let cases = [(card("1"), Choice::Deny, "Denied"), (card("2"), Choice::AllowOnce, "Allowed once"), (grant, Choice::AllowReadsInFolder, "Asked to allow reads in this folder"), (limit, Choice::Deny, "Stopped"), (limit2, Choice::AllowOnce, "Allowed 200 more calls")];
    for (n, (c, choice, want)) in cases.into_iter().enumerate() {
        let (req, _) = w.pending_call(&s, json!(10 + n));
        let p = w.park(req, c);
        assert!(w.rt.answer_connection(p.id, &choice, p.sig, ""), "case {n}");
        let got = answer_of(&w);
        assert_eq!(got.as_deref(), Some(want), "case {n}");
        let got = got.unwrap_or_default();
        assert!(!got.contains("Allow Once") && !got.contains("sent") && !got.contains("loremapi"), "case {n}: {got}");
    }
}

/// The bridge's `toolUseId` (its pairing of the call with the CLI's
/// `tool_use`) reaches the app on `RuntimeEvent::McpRequest`; a call without one has none. The
/// member is optional: params without it parse as before (an older bridge), unknown members are
/// ignored (a newer one), and a malformed one refuses the params (never cut).
#[test]
fn an_mcp_request_carries_its_tool_use_id() {
    // the parser
    let parse = |extra: Value| {
        let mut p = json!({"sessionId": "s", "server": "ferrum", "message": {}});
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        McpRequest::parse(&p)
    };
    assert_eq!(parse(json!({})).unwrap().tool_use, None);
    assert_eq!(parse(json!({"toolUseId": "toolu_1"})).unwrap().tool_use.as_deref(), Some("toolu_1"));
    assert_eq!(parse(json!({"toolUseId": "toolu_1", "later": {"x": 1}})).unwrap().tool_use.as_deref(), Some("toolu_1"));
    let long = "t".repeat(4096);
    assert_eq!(parse(json!({"toolUseId": long})).unwrap().tool_use.as_deref(), Some(long.as_str()));
    for bad in [json!(""), json!("t".repeat(4097)), json!(7), json!(null), json!(["toolu_1"]), json!({"id": "toolu_1"})] {
        assert!(parse(json!({"toolUseId": bad})).is_none(), "{bad}");
    }
    // through the runtime
    let mut w = Wire::start(&["ferrum"]);
    let s = w.turn();
    let mut p = Wire::mcp_params(&s, "ferrum", tool_message(json!(1)));
    p["toolUseId"] = json!("toolu_1");
    w.request("_ferrum/mcp", p);
    let ev = w.until("McpRequest", |e| matches!(e, RuntimeEvent::McpRequest { message, .. } if message["id"] == 1));
    let RuntimeEvent::McpRequest { tool_use, message, .. } = ev else { unreachable!() };
    assert_eq!(tool_use.as_deref(), Some("toolu_1"));
    assert_eq!(message, tool_message(json!(1)));
    w.tool_call(&s, json!(2));
    let ev = w.until("McpRequest", |e| matches!(e, RuntimeEvent::McpRequest { message, .. } if message["id"] == 2));
    let RuntimeEvent::McpRequest { tool_use, .. } = ev else { unreachable!() };
    assert_eq!(tool_use, None);
    // a malformed one: refused, nothing reaches the app
    let mut p = Wire::mcp_params(&s, "ferrum", tool_message(json!(3)));
    p["toolUseId"] = json!(3);
    let r = w.call("_ferrum/mcp", p);
    assert_eq!(code(&r), codes::INVALID_PARAMS, "{r}");
    w.barrier();
    assert!(!w.mcp_events().iter().any(|e| matches!(e, RuntimeEvent::McpRequest { message, .. } if message["id"] == 3)));
}
