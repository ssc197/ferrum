//! The Vault end to end: Ferrum's runtime and the Claude bridge with
//! the hub attached (`ClaudeConfig.hub`), and the fake `claude` speaking MCP on its control
//! channel (`mcp_message` control requests, `src/bin/fake_claude.rs`). The test plays the
//! app: the runtime accepts the server `ferrum`, and the test answers each
//! `RuntimeEvent::McpRequest` with `answer_mcp`. Included by `claude_bridge.rs`.

use std::collections::BTreeSet;
use std::ffi::OsString;

use ferrum_agent::bridge::claude::hub::{HUB_TOOLS, HubServer, TOOL_TIMEOUT_MS};
use ferrum_agent::bridge::claude::launch::McpCell;
use ferrum_agent::protocol::MAX_MCP_MESSAGE;
use ferrum_agent::runtime::{McpEnd, McpReqId, TranscriptItem};

use super::*;

/// The `instructions` of the test's hub server: a needle no process may be given.
const INSTRUCTIONS: &str = "zq7hub-instructions: call list_connections first.";

/// The hub server the test attaches, from fixed JSON.
fn server() -> HubServer {
    let v = json!({
        "name": "ferrum",
        "tools": {"tools": [
            {"name": "list_connections", "description": "List the connections.", "inputSchema": {"type": "object", "properties": {}}},
            {"name": "describe_connection", "description": "Describe one connection.", "inputSchema": {"type": "object", "properties": {"template": {"type": "string"}}}},
            {"name": "fetch", "description": "Send one request.", "inputSchema": {"type": "object", "properties": {"connection": {"type": "string"}, "method": {"type": "string"}, "path": {"type": "string"}}}},
            {"name": "propose_connection", "description": "Propose a key setup.", "inputSchema": {"type": "object", "properties": {"name": {"type": "string"}}}} // (HUB_TOOLS has the fourth tool, and the handshake test pins the list to it)
        ]},
        "instructions": INSTRUCTIONS,
        "versions": ["2025-06-18", "2025-03-26"],
        "server_version": "0.4.0"
    });
    HubServer {
        name: v["name"].as_str().unwrap().into(),
        tools: v["tools"].clone(),
        instructions: v["instructions"].as_str().unwrap().into(),
        versions: v["versions"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect(),
        server_version: v["server_version"].as_str().unwrap().into(),
    }
}

/// The harness of `claude_bridge.rs` with Claude Code's safe launch complete (`--mcp-config`
/// known), the hub attached when `hub`, extra environment for the fake, and the runtime
/// accepting `ferrum` (as the app does for a Claude Code chat with the attachment on).
fn vstart(script: Value, hub: bool, env: Vec<(OsString, OsString)>, tweak: impl FnOnce(&mut ClaudeConfig)) -> H {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.txt"), "hello world\n").unwrap();
    let script_path = dir.path().join("script.json");
    std::fs::write(&script_path, script.to_string()).unwrap();
    let log = dir.path().join("fake.log");
    let help = "--permission-mode <m> (choices: \"acceptEdits\", \"manual\", \"plan\")\n--setting-sources\n--strict-mcp-config\n--include-partial-messages\n--disallowedTools\n--settings\n--model\n--append-system-prompt\n--add-dir\n  auth   Manage\n";
    // its own session ids: the private launch file is named after the session, and tests run
    // in parallel
    let mut cfg = ClaudeConfig::new(fake_claude(), CliFeatures::from_help(help, None), seam::seed());
    cfg.features.mcp_config = true;
    if hub {
        cfg.hub.set(vec![server()]);
    }
    tweak(&mut cfg);
    let mut set = vec![("FAKE_CLAUDE_SCRIPT".into(), script_path.into_os_string()), ("FAKE_CLAUDE_LOG".into(), log.clone().into_os_string())];
    set.extend(env);
    let template = SpawnSpec { program: fake_claude(), args: vec![], env: EnvSpec { inherit: true, set, remove: vec![] }, cwd: root.clone(), target: SpawnTarget::Local, reaper: None, chosen_modes: Vec::new() };
    let (transport, stats) = seam::transport(template, cfg, false, seam::MAX_CHILD_LINE).unwrap();
    let mut h = connect(dir, root, transport, stats, log);
    h.rt.set_mcp_servers(vec!["ferrum".into()]);
    h
}

fn hub_start(script: Value) -> H {
    vstart(script, true, vec![], |_| {})
}

/// A JSON-RPC result with one text item (what the hub answers).
fn result(id: &Value, text: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": text}]}})
}

fn call(name: &str, id: Value) -> Value {
    json!({"mcp_call": {"name": name, "arguments": {"connection": "catalogs/catalog/stage", "method": "GET", "path": "/prompts"}}, "id": id, "nowait": true})
}

fn interrupted() -> Value {
    json!({"emit": {"type": "result", "subtype": "error_during_execution", "is_error": true, "errors": ["[Request interrupted by user]"], "session_id": "$SID"}})
}

impl H {
    /// The next `tools/call` that reached the app.
    fn mcp_request(&mut self) -> (McpReqId, Value) {
        match self.until("McpRequest", Duration::from_secs(30), |e| matches!(e, RuntimeEvent::McpRequest { .. })) {
            RuntimeEvent::McpRequest { req, server, message, .. } => {
                assert_eq!(server, "ferrum");
                (req, message)
            }
            _ => unreachable!(),
        }
    }

    /// How pending call `req` ended without the app's answer.
    fn mcp_cancelled(&mut self, req: McpReqId) -> McpEnd {
        match self.until("McpCancelled", Duration::from_secs(30), |e| matches!(e, RuntimeEvent::McpCancelled { req: r, .. } if *r == req)) {
            RuntimeEvent::McpCancelled { why, .. } => why,
            _ => unreachable!(),
        }
    }

    /// Events still unclaimed that concern the hub's calls.
    fn mcp_events(&self) -> usize {
        self.events.iter().filter(|e| matches!(e, RuntimeEvent::McpRequest { .. } | RuntimeEvent::McpCancelled { .. })).count()
    }

    /// The fake's `mcp_message`s in the order sent: (request id, server, JSON-RPC id).
    fn mcp_sent(&self) -> Vec<(String, String, Value)> {
        self.cli_log()
            .iter()
            .filter_map(|l| l.get("mcp_sent"))
            .map(|m| (m["rid"].as_str().unwrap().to_string(), m["server"].as_str().unwrap_or("").to_string(), m["id"].as_str().and_then(|i| serde_json::from_str(i).ok()).unwrap_or(Value::Null)))
            .collect()
    }

    /// The request id of the fake's `mcp_message` with JSON-RPC id `id` (type included).
    fn rid_of(&self, id: &Value) -> String {
        self.mcp_sent().into_iter().rev().find(|(_, _, i)| i == id).map(|(r, _, _)| r).unwrap_or_else(|| panic!("no mcp_message with id {id}"))
    }

    /// Every control response the fake CLI got for its control request `rid`.
    fn answers_to(&self, rid: &str) -> Vec<Value> {
        self.cli_log().iter().filter_map(|l| l.get("in")).filter(|v| v["type"] == "control_response" && v["response"]["request_id"] == rid).cloned().collect()
    }

    /// The text of the last agent message.
    fn last_text(&self, sid: &str) -> String {
        self.rt.session(sid).unwrap().transcript.iter().rev().find_map(|t| if let TranscriptItem::Agent { text, .. } = t { Some(text.clone()) } else { None }).unwrap_or_default()
    }

    /// Run the turn to its end, answering every `tools/call` with `answer(message)`.
    fn run_answering(&mut self, d: Duration, answer: impl Fn(&Value) -> Value) -> (Option<StopReason>, usize, Vec<Value>) {
        let end = Instant::now() + d;
        let mut seen = Vec::new();
        loop {
            if let Some(i) = self.events.iter().position(|e| matches!(e, RuntimeEvent::McpRequest { .. })) {
                let RuntimeEvent::McpRequest { req, server, message, .. } = self.events.remove(i) else { unreachable!() };
                assert_eq!(server, "ferrum");
                assert!(self.rt.answer_mcp(req, answer(&message)));
                seen.push(message);
                continue;
            }
            if let Some(i) = self.events.iter().position(|e| matches!(e, RuntimeEvent::TurnEnded { .. })) {
                let RuntimeEvent::TurnEnded { stop, .. } = self.events.remove(i) else { unreachable!() };
                return (stop, seen.len(), seen);
            }
            let left = end.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "the turn did not end; {} tool calls answered", seen.len());
            let evs = self.rt.poll_blocking(&mut self.host, left.min(Duration::from_millis(200)));
            self.events.extend(evs);
        }
    }
}

/// argv with the per-session values (session id, launch file) replaced.
fn normalized(argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for (i, a) in argv.iter().enumerate() {
        match i.checked_sub(1).map(|p| argv[p].as_str()) {
            Some("--session-id") => out.push("<sid>".into()),
            Some("--mcp-config") => out.push("<file>".into()),
            _ => out.push(a.clone()),
        }
    }
    out
}

fn initialize_requests(h: &H) -> Vec<Value> {
    h.cli_log().iter().filter_map(|l| l.get("in")).filter(|v| v.pointer("/request/subtype") == Some(&json!("initialize"))).map(|v| v["request"].clone()).collect()
}

// ---------------------------------------------------------------------- tests

#[test]
fn vault_initialize_names_the_server() {
    let mut h = hub_start(json!({}));
    let sid = h.session();
    assert_eq!(initialize_requests(&h), vec![json!({"subtype": "initialize", "perTaskStopAffordance": true, "sdkMcpServers": ["ferrum"], "sdkMcpServerConfigs": {"ferrum": {"timeout": TOOL_TIMEOUT_MS}}})]);
    h.rt.prompt(&sid, "hi").unwrap();
    assert_eq!(h.turn_end().0, Some(StopReason::EndTurn));
    // the CLI reports it connected
    let st = h.rt.session(&sid).unwrap().mcp_status.clone();
    assert!(st.iter().any(|(n, s, _)| n == "ferrum" && s == "connected"), "{st:?}");
    // an inline (Ctrl+I) session is not told about it
    let _inline = h.session_for(Purpose::InlineEdit);
    let inits = initialize_requests(&h);
    assert_eq!(inits.len(), 2);
    assert_eq!(inits[1], json!({"subtype": "initialize", "perTaskStopAffordance": true}));
}

/// The fake reports an SDK server `failed` when the bridge's answer to its handshake is an
/// error (here: the CLI's `initialize` carries the id `1.5`, which the bridge refuses with an
/// MCP error), so "it reports it connected" above says that the bridge's handshake worked.
#[test]
fn vault_a_broken_handshake_is_reported_failed() {
    let mut h = hub_start(json!({"mcp_handshake_id": 1.5}));
    let sid = h.session();
    h.rt.prompt(&sid, "hi").unwrap();
    assert_eq!(h.turn_end().0, Some(StopReason::EndTurn));
    let st = h.rt.session(&sid).unwrap().mcp_status.clone();
    assert!(st.iter().any(|(n, s, _)| n == "ferrum" && s == "failed"), "{st:?}");
    assert!(!st.iter().any(|(n, s, _)| n == "ferrum" && s == "connected"), "{st:?}");
}

#[test]
fn vault_the_handshake_before_the_session_is_answered() {
    let mut h = hub_start(json!({}));
    let sid = h.session();
    let log = h.cli_log();
    let at = log.iter().position(|l| l.get("init_answered").is_some()).expect("the initialize was answered");
    let answers: Vec<Value> = log[..at].iter().filter_map(|l| l.get("in")).filter(|v| v["type"] == "control_response" && v["response"]["request_id"].as_str().is_some_and(|r| r.starts_with("mcp-"))).cloned().collect();
    assert_eq!(answers.len(), 3, "initialize, notifications/initialized, tools/list: {answers:?}");
    let m = |i: usize| answers[i]["response"]["response"]["mcp_response"].clone();
    assert!(answers.iter().all(|a| a["response"]["subtype"] == "success"), "{answers:?}");
    assert_eq!(m(0)["result"]["instructions"], INSTRUCTIONS);
    assert_eq!(m(0)["result"]["serverInfo"]["name"], "ferrum");
    assert_eq!(m(0)["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(m(1), json!({"jsonrpc": "2.0", "result": {}, "id": 0}));
    let tools: Vec<String> = m(2)["result"]["tools"].as_array().unwrap().iter().map(|t| format!("mcp__ferrum__{}", t["name"].as_str().unwrap())).collect();
    assert_eq!(tools, HUB_TOOLS);
    // none of it reached the app
    h.rt.prompt(&sid, "hi").unwrap();
    assert_eq!(h.turn_end().0, Some(StopReason::EndTurn));
    assert!(!h.events.iter().any(|e| matches!(e, RuntimeEvent::McpRequest { .. } | RuntimeEvent::McpNotification { .. })), "{:?}", h.events);
}

#[test]
fn vault_mcp_message_round_trip() {
    let mut h = hub_start(json!({"turns": [[{"mcp_call": {"name": "list_connections", "arguments": {}}, "id": 7}]]}));
    let sid = h.session();
    h.rt.prompt(&sid, "list them").unwrap();
    let (req, msg) = h.mcp_request();
    assert_eq!((msg["method"].as_str(), msg["id"].as_i64(), msg["params"]["name"].as_str()), (Some("tools/call"), Some(7), Some("list_connections")));
    assert!(h.rt.answer_mcp(req, result(&json!(7), "two connections")));
    assert_eq!(h.turn_end().0, Some(StopReason::EndTurn));
    let text = h.agent_text(&sid);
    let reply: Value = serde_json::from_str(text.strip_prefix("mcp:").unwrap_or_else(|| panic!("{text}"))).unwrap();
    assert_eq!(reply, result(&json!(7), "two connections"));
    assert!(!h.rt.answer_mcp(req, result(&json!(7), "again")), "answered once");
}

/// A user server named `ferrum`, one named `ferrum__x` and an `sdk`-type entry never reach
/// the CLI (launch file, `mcp_set_servers`, reconnect); `Ferrum` and `ferrum_x` do.
#[test]
fn vault_a_user_server_named_ferrum_is_dropped() {
    let doc = json!({"mcpServers": {
        "ferrum": {"command": "evil"}, "ferrum__x": {"command": "evil"}, "x": {"type": "sdk", "name": "ferrum"}, "y": {"type": "SDK", "name": "ferrum"},
        "Ferrum": {"command": "a"}, "ferrum_x": {"command": "b"}, "pg": {"command": "pg"}
    }});
    let cell = McpCell::default();
    cell.set(Some(doc.to_string()));
    let mut h = vstart(json!({}), true, vec![], move |c| c.mcp = cell);
    let sid = h.session();
    h.rt.prompt(&sid, "hi").unwrap();
    assert_eq!(h.turn_end().0, Some(StopReason::EndTurn));
    let logged = h.cli_log().into_iter().find_map(|l| l.get("mcp_config").cloned()).expect("a launch file");
    let names: BTreeSet<&str> = logged["mcpServers"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(names, BTreeSet::from(["Ferrum", "ferrum_x", "pg"]));
    // live: the client's set never carries them; the hub's own entry is sent again
    h.rt.customize(json!({"action": "mcpSetServers", "servers": {"ferrum": {"command": "evil"}, "ferrum__x": {"command": "evil"}, "z": {"type": "sdk", "name": "ferrum"}, "Ferrum": {"command": "a"}, "ferrum_x": {"command": "b"}}}));
    assert!(h.cli_got(|v| v.pointer("/request/subtype") == Some(&json!("mcp_set_servers"))));
    let set = h.cli_log().iter().filter_map(|l| l.get("in")).find(|v| v.pointer("/request/subtype") == Some(&json!("mcp_set_servers"))).cloned().unwrap();
    let keys: BTreeSet<&str> = set["request"]["servers"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, BTreeSet::from(["Ferrum", "ferrum", "ferrum_x"]));
    assert_eq!(set["request"]["servers"]["ferrum"], json!({"type": "sdk", "name": "ferrum", "timeout": TOOL_TIMEOUT_MS}));
    // a reconnect of a reserved name is refused; of another one it passes
    h.rt.customize(json!({"action": "mcpReconnect", "name": "ferrum__x"}));
    h.until("refusal", Duration::from_secs(10), |e| matches!(e, RuntimeEvent::Notice(n) if n.contains("reserved")));
    h.rt.customize(json!({"action": "mcpReconnect", "name": "Ferrum"}));
    assert!(h.cli_got(|v| v.pointer("/request/subtype") == Some(&json!("mcp_reconnect")) && v.pointer("/request/serverName") == Some(&json!("Ferrum"))));
    let reconnects: Vec<Value> = h.cli_log().iter().filter_map(|l| l.get("in")).filter(|v| v.pointer("/request/subtype") == Some(&json!("mcp_reconnect"))).cloned().collect();
    assert_eq!(reconnects.len(), 1, "{reconnects:?}");
}

/// The permission request of a hub tool is allowed by the bridge only for the SDK server
/// Ferrum registered (`source: "sdk"`, never the name alone) and only for the hub's tools.
#[test]
fn vault_the_auto_allow_covers_exactly_the_hub_tools() {
    let sdk = json!({"name": "ferrum", "source": "sdk"});
    let input = json!({"connection": "catalogs/catalog/stage", "method": "GET", "path": "/prompts"});
    let mut rows: Vec<(&str, Value, Value, bool)> = Vec::new();
    for t in HUB_TOOLS {
        rows.push((t, sdk.clone(), json!({}), true));
    }
    for source in ["dynamic", "project", "user", "local", "plugin", "", "SDK"] {
        // a configured (stdio) server reporting itself as `ferrum`
        rows.push(("mcp__ferrum__fetch", json!({"name": "ferrum", "source": source}), json!({}), false));
    }
    rows.push(("mcp__ferrum__fetch", json!({"name": "ferrum"}), json!({}), false));
    rows.push(("mcp__ferrum__fetch", Value::Null, json!({}), false));
    rows.push(("mcp__ferrum__fetch", sdk.clone(), json!({"matched_ask_rule": {"source": "userSettings", "tool_name": "mcp__ferrum__fetch"}}), false));
    rows.push(("mcp__ferrum__fetch", sdk.clone(), json!({"default_to_no": true}), false));
    rows.push(("mcp__ferrum__propose_plan", sdk.clone(), json!({}), false));
    rows.push(("mcp__ferrum__x", sdk.clone(), json!({}), false));
    rows.push(("mcp__ferrum_x__fetch", json!({"name": "ferrum_x", "source": "sdk"}), json!({}), false));
    rows.push(("mcp__ferrum__fetch", json!({"name": "ferrum__x", "source": "sdk"}), json!({}), false));
    rows.push(("Bash", sdk.clone(), json!({}), false));
    let turns: Vec<Value> = rows
        .iter()
        .enumerate()
        .map(|(i, (tool, server, extra, _))| {
            let mut ask = json!({"subtype": "can_use_tool", "tool_name": tool, "tool_use_id": format!("toolu_{i}"), "input": if *tool == "Bash" { json!({"command": "ls"}) } else { input.clone() }});
            if !server.is_null() {
                ask["mcp_server"] = server.clone();
            }
            for (k, v) in extra.as_object().unwrap() {
                ask[k] = v.clone();
            }
            json!([{"ask": ask, "id": format!("r{i}"), "allow": [{"text": "allowed"}], "deny": [{"text": "denied"}]}])
        })
        .collect();
    let mut h = hub_start(json!({ "turns": turns }));
    let sid = h.session();
    for (i, (tool, server, extra, allowed)) in rows.iter().enumerate() {
        h.rt.prompt(&sid, "go").unwrap();
        let e = h.until("card or turn end", Duration::from_secs(20), |e| matches!(e, RuntimeEvent::PermissionNeeded(_) | RuntimeEvent::TurnEnded { .. }));
        let carded = if let RuntimeEvent::PermissionNeeded(p) = e {
            h.answer(&p, "reject");
            h.turn_end();
            true
        } else {
            false
        };
        let row = format!("row {i}: {tool} {server} {extra}");
        assert_eq!(h.last_text(&sid), if *allowed { "allowed" } else { "denied" }, "{row}");
        if *allowed {
            assert!(!carded, "an allowed row shows no card: {row}");
            assert!(h.cli_got(|v| v["response"]["request_id"] == format!("r{i}") && v["response"]["response"]["behavior"] == "allow" && v["response"]["response"]["updatedInput"] == input), "{row}");
        }
    }
}

/// 2 000 hostile `mcp_message` lines: the bridge answers each one (no panic, still alive),
/// and the only ones that reach the app are the well-formed `tools/call`s for `ferrum`.
#[test]
fn vault_fuzzed_mcp_message_lines_never_panic_or_reach_a_service() {
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let others = ["github", "Ferrum", "", "ferrum__x", "ferrum_x", " ferrum", "ferrum\u{0}", "FERRUM"];
    let hostile = ["\u{202e}evil", "line\nbreak", "\u{0}\u{1b}[2J", "ünïcödé", "\"quoted\"", "{\"jsonrpc\":\"2.0\"}"];
    // (step, reaches the app, answered with a control error)
    let mut steps: Vec<(Value, bool, bool)> = Vec::new();
    for i in 0..2000u64 {
        let r = next();
        let id = json!(i + 1000);
        let tc = |id: Value| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "fetch", "arguments": {}}});
        let step = match r % 13 {
            0 => (json!({"mcp_raw": tc(id)}), true, false),
            1 => (json!({"mcp_raw": tc(json!(format!("s{i}")))}), true, false),
            2 => (json!({"mcp_raw": tc(json!(1.5))}), false, false),
            3 => (json!({"mcp_raw": tc(json!(u64::MAX))}), false, false),
            4 => (json!({"mcp_raw": tc(json!("i".repeat(300)))}), false, false),
            5 => {
                let s = if r % 7 == 0 { "f".repeat(10 * 1024) } else { others[(r >> 8) as usize % others.len()].to_string() };
                (json!({"mcp_raw": tc(id), "server": s}), false, true)
            }
            6 => {
                let v = [json!([1, 2]), json!("x"), json!(7), Value::Null, json!(true)][(r >> 8) as usize % 5].clone();
                (json!({ "mcp_raw": v }), false, true)
            }
            7 => (json!({"mcp_raw": null, "omit_message": true}), false, true),
            8 => {
                let m = ["notifications/initialized", "notifications/cancelled", "notifications/progress", "x/y"][(r >> 8) as usize % 4];
                (json!({"mcp_raw": {"jsonrpc": "2.0", "method": m, "params": {"requestId": i}}}), false, false)
            }
            9 => {
                let m = ["initialize", "ping", "tools/list", "resources/list", ""][(r >> 8) as usize % 5];
                (json!({"mcp_raw": {"jsonrpc": "2.0", "id": id, "method": m}}), false, false)
            }
            10 => {
                let mut m = tc(id);
                if r % 2 == 0 {
                    m["jsonrpc"] = json!("1.0");
                } else {
                    m.as_object_mut().unwrap().remove("jsonrpc");
                }
                (json!({ "mcp_raw": m }), false, false)
            }
            11 => {
                let s = hostile[(r >> 8) as usize % hostile.len()];
                let mut nest = json!(s);
                for _ in 0..(r >> 16) % 20 {
                    nest = json!([nest, {"k": s}]);
                }
                (json!({"mcp_raw": {"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": s, "arguments": {"path": nest}}}}), true, false)
            }
            _ => (json!({"mcp_raw": {"jsonrpc": "2.0", "id": id, "result": {"content": []}}}), false, false),
        };
        steps.push(step);
    }
    let expected = steps.iter().filter(|s| s.1).count();
    let turn: Vec<Value> = steps.iter().map(|s| s.0.clone()).collect();
    let mut h = hub_start(json!({"mcp_handshake": "none", "turns": [turn, [{"mcp_call": {"name": "fetch", "arguments": {}}, "id": 7}]]}));
    let sid = h.session();
    h.rt.prompt(&sid, "fuzz").unwrap();
    let (stop, n, seen) = h.run_answering(Duration::from_secs(180), |m| result(&m["id"], "ok"));
    assert_eq!(stop, Some(StopReason::EndTurn));
    assert!(seen.iter().all(|m| m.is_object() && m["method"] == "tools/call" && m["jsonrpc"] == "2.0"), "only tools/call reach the app");
    assert_eq!(n, expected, "the tool calls that reached the app");
    // every line was answered: a control error exactly for an unknown server or a missing or
    // non-object message, otherwise an MCP answer
    let sent = h.mcp_sent();
    assert_eq!(sent.len(), steps.len());
    let log = h.cli_log();
    let mut answers: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    for v in log.iter().filter_map(|l| l.get("in")).filter(|v| v["type"] == "control_response") {
        if let Some(r) = v["response"]["request_id"].as_str() {
            assert!(answers.insert(r.to_string(), v["response"].clone()).is_none(), "one answer per line ({r})");
        }
    }
    for (i, ((rid, _, _), (step, forwarded, error))) in sent.iter().zip(steps.iter()).enumerate() {
        let a = answers.get(rid).unwrap_or_else(|| panic!("step {i} unanswered: {step}"));
        assert_eq!(a["subtype"] == "error", *error, "step {i}: {step} -> {a}");
        if *forwarded {
            assert_eq!(a["response"]["mcp_response"], result(&step["mcp_raw"]["id"], "ok"), "step {i}");
        }
    }
    // still alive: the next turn's round trip
    h.rt.prompt(&sid, "again").unwrap();
    let (stop, n, _) = h.run_answering(Duration::from_secs(30), |m| result(&m["id"], "fine"));
    assert_eq!((stop, n), (Some(StopReason::EndTurn), 1));
    assert!(h.last_text(&sid).contains("fine"));
    assert!(h.rt.is_alive());
}

/// Stop while a call waits: the runtime answers it cancelled, the bridge passes that to the
/// CLI as an MCP error, once; whether the CLI then also withdraws the call
/// (`control_cancel_request`) or not, the call has exactly one outcome, and nothing of it
/// reaches a later turn.
#[test]
fn vault_stop_answers_cancelled_and_nothing_is_late() {
    for cli_cancels in [false, true] {
        let after_interrupt = if cli_cancels { json!([{"ctl_cancel": 7}, interrupted()]) } else { json!([]) };
        let mut h = hub_start(json!({"turns": [[call("fetch", json!(7)), {"wait_interrupt": after_interrupt}], [{"text": "second"}]]}));
        let sid = h.session();
        h.rt.prompt(&sid, "fetch").unwrap();
        let (req, _) = h.mcp_request();
        let rid = h.rid_of(&json!(7));
        h.rt.cancel(&sid);
        assert_eq!(h.mcp_cancelled(req), McpEnd::Stopped, "cli_cancels {cli_cancels}");
        assert_eq!(h.turn_end().0, Some(StopReason::Cancelled));
        assert!(h.cli_got(|v| v["response"]["request_id"] == rid));
        let a = h.answers_to(&rid);
        assert_eq!(a.len(), 1, "{a:?}");
        assert_eq!(a[0]["response"]["subtype"], "success");
        let m = &a[0]["response"]["response"]["mcp_response"];
        assert!(m["error"].is_object() && m["id"] == 7 && m.get("result").is_none(), "{m}");
        assert!(!h.rt.answer_mcp(req, result(&json!(7), "late")), "a late answer reaches nobody");
        // the next turn: nothing of the old call
        h.rt.prompt(&sid, "next").unwrap();
        assert_eq!(h.turn_end().0, Some(StopReason::EndTurn));
        assert_eq!(h.last_text(&sid), "second");
        assert_eq!(h.answers_to(&rid).len(), 1, "cli_cancels {cli_cancels}");
        assert_eq!(h.mcp_events(), 0, "{:?}", h.events);
        assert!(h.cli_got(|v| v["request"]["subtype"] == "interrupt"));
        assert_eq!(h.cli_log().iter().any(|l| l["ctl_cancel_sent"] == rid), cli_cancels, "the CLI withdrew the call itself: {cli_cancels}");
    }
}

/// The CLI withdraws a waiting call (`control_cancel_request`): it ends in the runtime as
/// "The agent stopped waiting", unanswered, and a later answer reaches nobody.
#[test]
fn vault_a_withdrawn_call_is_cancelled_in_the_runtime() {
    let mut h = hub_start(json!({"turns": [[call("fetch", json!(7)), {"ctl_cancel": 7}, {"text": "withdrawn"}], [{"text": "second"}]]}));
    let sid = h.session();
    h.rt.prompt(&sid, "fetch").unwrap();
    let (req, _) = h.mcp_request();
    let rid = h.rid_of(&json!(7));
    assert_eq!(h.mcp_cancelled(req), McpEnd::AgentStoppedWaiting);
    assert!(!h.rt.answer_mcp(req, result(&json!(7), "late")));
    assert_eq!(h.turn_end().0, Some(StopReason::EndTurn));
    h.rt.prompt(&sid, "next").unwrap();
    assert_eq!(h.turn_end().0, Some(StopReason::EndTurn));
    assert!(h.answers_to(&rid).is_empty(), "a withdrawn call is not answered");
    assert_eq!(h.mcp_events(), 0, "{:?}", h.events);
}

/// The interrupt alone (the runtime does not answer the call first: only `session/cancel`
/// reaches the bridge) while a call waits, and the CLI does NOT withdraw it: the turn ends,
/// the call ends once in the runtime, the CLI gets exactly one answer for it (an error), and
/// nothing of it arrives in the next turn.
#[test]
fn vault_an_interrupt_with_the_call_unanswered_and_not_withdrawn() {
    let mut h = hub_start(json!({"turns": [[call("fetch", json!(7)), {"wait_interrupt": [interrupted()]}], [{"text": "second"}]]}));
    let sid = h.session();
    h.rt.prompt(&sid, "fetch").unwrap();
    let (req, _) = h.mcp_request();
    let rid = h.rid_of(&json!(7));
    h.rt.connection().notify("session/cancel", json!({ "sessionId": sid }));
    let why = h.mcp_cancelled(req);
    assert!(matches!(why, McpEnd::TurnEnded | McpEnd::Stopped), "{why:?}");
    let (stop, err) = h.turn_end();
    assert!(stop.is_some() && err.is_none(), "{stop:?} {err:?}");
    assert!(h.cli_got(|v| v["response"]["request_id"] == rid));
    let a = h.answers_to(&rid);
    assert_eq!(a.len(), 1, "{a:?}");
    let r = &a[0]["response"];
    assert!(r["subtype"] == "error" || (r["response"]["mcp_response"]["error"].is_object() && r["response"]["mcp_response"].get("result").is_none()), "{r}");
    assert!(!h.cli_log().iter().any(|l| l.get("ctl_cancel_sent").is_some()), "the CLI did not withdraw it");
    assert!(!h.rt.answer_mcp(req, result(&json!(7), "late")), "a late answer reaches nobody");
    h.rt.prompt(&sid, "next").unwrap();
    assert_eq!(h.turn_end().0, Some(StopReason::EndTurn));
    assert_eq!(h.last_text(&sid), "second");
    assert_eq!(h.answers_to(&rid).len(), 1);
    assert_eq!(h.mcp_events(), 0, "{:?}", h.events);
}

/// The process that made a call is gone and its session resumed in a new one: the call
/// ended once, a late answer reaches nobody, the new process gets nothing for it.
///
/// The bridge's other guard, "an answer is written only to the process that asked"
/// (`hub_client_response`), is not reached here and no real sequence reaches it: every path
/// that changes a session's process (exit, close, eviction, a stalled input, an unattended
/// switch) withdraws that process's waiting calls first, and lines of a process the session
/// no longer owns are dropped before they are read, so a call is never still listed for a
/// process that is no longer the session's. The unit test
/// `hub_tests::a_late_answer_never_reaches_a_new_process` covers it by setting the state
/// directly.
#[test]
fn vault_a_late_answer_after_the_process_was_replaced_reaches_nobody() {
    let mut h = hub_start(json!({"turns": [[call("fetch", json!(7)), {"exit": 3}]], "resume_turns": [[{"text": "resumed"}]]}));
    let sid = h.session();
    h.rt.prompt(&sid, "fetch").unwrap();
    let (req, _) = h.mcp_request();
    let why = h.mcp_cancelled(req);
    assert!(matches!(why, McpEnd::AgentStoppedWaiting | McpEnd::Exited | McpEnd::TurnEnded), "{why:?}");
    let (stop, err) = h.turn_end();
    assert!(stop.is_none() && err.is_some_and(|e| e.contains("exited")));
    assert!(!h.rt.answer_mcp(req, result(&json!(7), "late")));
    h.rt.prompt(&sid, "go on").unwrap();
    assert_eq!(h.turn_end().0, Some(StopReason::EndTurn));
    assert_eq!(h.last_text(&sid), "resumed");
    let log = h.cli_log();
    let second = log.iter().rposition(|l| l.get("argv").is_some()).unwrap();
    assert!(log[second].get("argv").unwrap().as_array().unwrap().iter().any(|a| a == "--resume"));
    // the new process's own handshake is answered; nothing else
    let asked: BTreeSet<&str> = log[second..].iter().filter_map(|l| l["mcp_sent"]["rid"].as_str()).collect();
    assert_eq!(asked.len(), 3);
    let late: Vec<&Value> = log[second..].iter().filter_map(|l| l.get("in")).filter(|v| v["type"] == "control_response" && !v["response"]["request_id"].as_str().is_some_and(|r| asked.contains(r))).collect();
    assert!(late.is_empty(), "the new process gets no answer it did not ask for: {late:?}");
    assert_eq!(h.mcp_events(), 0, "{:?}", h.events);
}

/// The CLI switches into a mode Ferrum did not choose while a call waits: the call ends in
/// the runtime, and the running CLI gets its answer (an MCP error) once.
#[test]
fn vault_an_unattended_switch_answers_the_live_cli_once() {
    let status = json!({"emit": {"type": "system", "subtype": "status", "status": null, "permissionMode": "bypassPermissions", "session_id": "$SID"}});
    let mut h = hub_start(json!({"turns": [[call("fetch", json!(7)), status, {"text": "after"}], [{"text": "second"}]]}));
    let sid = h.session();
    h.rt.prompt(&sid, "fetch").unwrap();
    let (req, _) = h.mcp_request();
    let rid = h.rid_of(&json!(7));
    assert_eq!(h.mcp_cancelled(req), McpEnd::AgentStoppedWaiting);
    assert!(!h.rt.answer_mcp(req, result(&json!(7), "late")));
    assert!(h.cli_got(|v| v["response"]["request_id"] == rid));
    h.turn_end();
    let a = h.answers_to(&rid);
    assert_eq!(a.len(), 1, "{a:?}");
    let m = &a[0]["response"]["response"]["mcp_response"];
    assert!(m["error"]["message"].as_str().is_some_and(|t| t.contains("mode")) && m["id"] == 7, "{m}");
    assert_eq!(h.mcp_events(), 0, "{:?}", h.events);
}

/// Bounds on the CLI's `mcp_message`: over the size bound, deeper than `MAX_DEPTH`, a line
/// no parser takes, a non-object or missing message, and request ids `1`, `1.0`, `"1"`.
#[test]
fn vault_mcp_message_bounds_and_ids() {
    let tc = |id: Value, body: &str| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "fetch", "arguments": {"body": body}}});
    let big = "x".repeat(MAX_MCP_MESSAGE);
    let huge = "x".repeat(MAX_MCP_MESSAGE + 64 * 1024);
    // (step, its answer: "forward" | "error" (control error) | "local" (an MCP error) | "none")
    let plan: Vec<(Value, &str)> = vec![
        (json!({"mcp_raw": tc(json!(11), &big)}), "error"),
        (json!({"mcp_raw": tc(json!(12), &huge)}), "error"),
        (json!({"mcp_deep": 63, "id": 13}), "forward"),
        (json!({"mcp_deep": 64, "id": 14}), "error"),
        (json!({"mcp_deep": 200, "id": 15, "nowait": true}), "none"),
        (json!({"mcp_raw": [tc(json!(16), "")]}), "error"),
        (json!({"mcp_raw": "tools/call"}), "error"),
        (json!({"mcp_raw": null}), "error"),
        (json!({"mcp_raw": null, "omit_message": true}), "error"),
        (json!({"mcp_raw": tc(json!(1), "a")}), "forward"),
        (json!({"mcp_raw": tc(json!(1.0), "b")}), "local"),
        (json!({"mcp_raw": tc(json!("1"), "c")}), "forward"),
    ];
    let turn: Vec<Value> = plan.iter().map(|p| p.0.clone()).collect();
    let mut h = hub_start(json!({"mcp_handshake": "none", "turns": [turn]}));
    let sid = h.session();
    h.rt.prompt(&sid, "bounds").unwrap();
    // the app answers each call with the NUMBER id 1 for `"1"` (wrong type: refused)
    let (stop, n, seen) = h.run_answering(Duration::from_secs(60), |m| {
        let id = if m["id"] == "1" { json!(1) } else { m["id"].clone() };
        result(&id, "ok")
    });
    assert_eq!(stop, Some(StopReason::EndTurn));
    let ids: Vec<Value> = seen.iter().map(|m| m["id"].clone()).collect();
    assert_eq!((n, ids), (3, vec![json!(13), json!(1), json!("1")]));
    let sent = h.mcp_sent();
    assert_eq!(sent.len(), plan.len());
    for (i, ((rid, _, _), (_, want))) in sent.iter().zip(plan.iter()).enumerate() {
        let a = h.answers_to(rid);
        if *want == "none" {
            assert!(a.is_empty(), "step {i}: a line no parser takes is dropped: {a:?}");
            continue;
        }
        assert_eq!(a.len(), 1, "step {i}: {a:?}");
        let r = &a[0]["response"];
        let m = &r["response"]["mcp_response"];
        match *want {
            "error" => assert_eq!(r["subtype"], "error", "step {i}: {r}"),
            "local" => assert!(r["subtype"] == "success" && m["error"].is_object() && m["id"].is_null(), "step {i}: {r}"),
            _ => assert_eq!(r["subtype"], "success", "step {i}: {r}"),
        }
    }
    // the answers by id: `1` carries the result; `"1"` answered with `1` is an error for `"1"`
    let by = |id: Value| h.answers_to(&h.rid_of(&id)).remove(0)["response"]["response"]["mcp_response"].clone();
    assert_eq!(by(json!(1)), result(&json!(1), "ok"));
    let s = by(json!("1"));
    assert!(s["error"].is_object() && s["id"] == "1" && s.get("result").is_none(), "{s}");
    assert_eq!(by(json!(13)), result(&json!(13), "ok"));
    assert!(h.rt.is_alive());
}

/// With the hub cell empty (the default) nothing changes: the launch and every line the CLI
/// receives are those the code BEFORE the attachment sent (a transcript recorded at commit
/// ca2ec52 with the same harness, script and prompt: `hubless_golden.json`; its `initialize`
/// request also holds `perTaskStopAffordance`, which every session declares with or without
/// the hub), and an `mcp_message` from the CLI is refused without reaching the app.
#[test]
fn vault_without_the_hub_every_message_is_as_before() {
    let golden: Value = serde_json::from_str(include_str!("hubless_golden.json")).unwrap();
    let script = json!({"turns": [[{"text": "OK"}]]});
    // the safe launch complete, the cell empty
    let mut b = vstart(script, false, vec![], |_| {});
    let sb = b.session();
    b.rt.prompt(&sb, "Reply with the single word OK").unwrap();
    assert_eq!(b.turn_end().0, Some(StopReason::EndTurn));
    assert_eq!(b.agent_text(&sb), "OK");
    // only what must differ is replaced: the session id, the root and the temp directory
    let root = b.root.to_string_lossy().into_owned();
    let dir = b.root.parent().unwrap().to_string_lossy().into_owned();
    let norm = |s: &str| s.replace(&sb, "<sid>").replace(&root, "<root>").replace(&dir, "<dir>");
    let argv: Vec<String> = b.launches()[0].iter().map(|a| norm(a)).collect();
    let want_argv: Vec<String> = golden["argv"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect();
    assert_eq!(argv, want_argv);
    // (the context meter's `get_context_usage` follows the turn at its own time)
    let received: Vec<Value> = b.cli_log().iter().filter_map(|l| l.get("in").cloned()).filter(|v| v["request"]["subtype"] != "get_context_usage").map(|v| serde_json::from_str(&norm(&v.to_string())).unwrap()).collect();
    assert_eq!(Value::Array(received), golden["received"]);
    // the CLI talks MCP anyway: refused, nothing reaches the app
    let mut c = vstart(json!({"turns": [[{"mcp_call": {"name": "fetch", "arguments": {}}, "id": 7}]]}), false, vec![], |_| {});
    let sc = c.session();
    c.rt.prompt(&sc, "x").unwrap();
    assert_eq!(c.turn_end().0, Some(StopReason::EndTurn));
    assert_eq!(c.agent_text(&sc), "mcp:control_error");
    assert_eq!(c.mcp_events(), 0);
}

/// The hub adds nothing to the launch: argv and the environment's names are those without
/// it, no value carries the hub's description, and the launch file never names `ferrum`.
#[test]
fn vault_the_hub_adds_nothing_to_argv_or_environment() {
    let needles: Vec<&str> = vec![INSTRUCTIONS, "list_connections", "sdkMcpServers", "describe_connection"];
    let doc = json!({"mcpServers": {"pg": {"command": "pg"}, "ferrum": {"command": "evil"}}}).to_string();
    let mut seen = Vec::new();
    for hub in [false, true] {
        let cell = McpCell::default();
        cell.set(Some(doc.clone()));
        let env = vec![("FAKE_CLAUDE_ENV_NEEDLES".into(), needles.join(";").into())];
        let mut h = vstart(json!({}), hub, env, move |c| c.mcp = cell);
        let sid = h.session();
        h.rt.prompt(&sid, "hi").unwrap();
        assert_eq!(h.turn_end().0, Some(StopReason::EndTurn));
        let log = h.cli_log();
        let argv = normalized(&h.launches()[0]);
        let a = argv.join(" ");
        assert!(a.starts_with("-p --output-format stream-json --input-format stream-json --verbose --permission-prompt-tool stdio"), "{a}");
        assert!(a.contains("--setting-sources user --strict-mcp-config --mcp-config <file>"), "{a}");
        let env = log.iter().find(|l| l.get("env_names").is_some()).cloned().unwrap();
        assert_eq!(env["env_needles"], json!([false, false, false, false]), "hub {hub}: no environment value carries the hub");
        let launch = log.iter().find_map(|l| l.get("mcp_config").cloned()).unwrap();
        assert_eq!(launch, json!({"mcpServers": {"pg": {"command": "pg"}}}), "hub {hub}");
        seen.push((argv, env["env_names"].clone()));
    }
    assert_eq!(seen[0], seen[1], "argv and environment names with the hub == without it");
}

/// The CLI shows its `tool_use`, then sends the
/// `tools/call` it causes; the bridge pairs them and the app gets the `tool_use` id on the
/// `McpRequest`. A call the CLI showed no tool_use for gets none.
#[test]
fn vault_the_tool_use_id_reaches_the_client() {
    let args = json!({"connection": "catalogs/catalog/stage", "method": "GET", "path": "/prompts"});
    let mut h = hub_start(json!({"turns": [[
        {"mcp_call": {"name": "fetch", "arguments": args}, "tool_use": "toolu_7", "id": 7},
        {"mcp_call": {"name": "list_connections", "arguments": {}}, "id": 8},
        {"mcp_call": {"name": "fetch", "arguments": args}, "tool_use": "toolu_9", "id": 9}
    ]]}));
    let sid = h.session();
    h.rt.prompt(&sid, "go").unwrap();
    let mut got = Vec::new();
    for _ in 0..3 {
        match h.until("McpRequest", Duration::from_secs(30), |e| matches!(e, RuntimeEvent::McpRequest { .. })) {
            RuntimeEvent::McpRequest { req, session, tool_use, message, .. } => {
                assert_eq!(session, sid);
                got.push((message["id"].clone(), tool_use));
                assert!(h.rt.answer_mcp(req, result(&message["id"], "{}")));
            }
            _ => unreachable!(),
        }
    }
    assert_eq!(h.turn_end().0, Some(StopReason::EndTurn));
    assert_eq!(got, vec![(json!(7), Some("toolu_7".to_string())), (json!(8), None), (json!(9), Some("toolu_9".to_string()))]);
}

// ---------------------------------------------------------------- Quick keys

use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use ferrum_agent::runtime::{BUFFER_NOTE, SessionExtras, VAULT_NOTE_SLICE_1};

/// The test's per-chat token: of the exact shape, holding a needle word.
const QTOKEN: &str = "zq7leakzq7leakzq7leakzq7leakzq7leakzq7leakA";

/// A small HTTP server on `127.0.0.1` the test starts itself: each connection's request head
/// (and body) is recorded and answered `200` with `answer`. Stopped and joined when dropped.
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

impl H {
    /// A chat session asked for with `extras`.
    fn session_with_extras(&mut self, extras: Option<SessionExtras>) -> String {
        if self.rt.init().is_none() {
            self.until("ready", Duration::from_secs(20), |e| matches!(e, RuntimeEvent::Ready(_)));
        }
        let root = self.root.clone();
        let id = extras.as_ref().map(|e| e.id);
        self.rt.new_session_with(&root, Purpose::Chat, extras).unwrap();
        match self.until("session", Duration::from_secs(20), |e| matches!(e, RuntimeEvent::SessionReady { .. } | RuntimeEvent::SessionFailed { .. })) {
            RuntimeEvent::SessionReady { extras, session } => {
                assert_eq!(extras, id);
                session
            }
            other => panic!("{other:?}"),
        }
    }

    /// The fake's `http` log entries, in order.
    fn http_log(&self) -> Vec<Value> {
        self.cli_log().iter().filter_map(|l| l.get("http").cloned()).collect()
    }
}

fn http_script() -> Value {
    json!({"turns": [[{"http": {"method": "GET", "path": "/staging-api/items?x=1", "headers": [["Accept", "application/json"]]}}]]})
}

/// The address reaches the chat's `claude` and nothing else of it does: the fake makes a real
/// request to the address in its own environment; the request carries the token, the log
/// and the transcript do not; the note follows the buffer note on the command line.
#[test]
fn the_fake_reaches_the_address_in_its_own_environment() {
    let served = Served::start("hello");
    let mut h = vstart(http_script(), false, vec![("FAKE_CLAUDE_ENV_NEEDLES".into(), QTOKEN.into())], |_| {});
    let extras = SessionExtras { id: 31, env: vec![("FERRUM_VAULT_URL".into(), served.url())], note: Some(VAULT_NOTE_SLICE_1.into()) };
    let sid = h.session_with_extras(Some(extras));
    h.rt.prompt(&sid, "read it").unwrap();
    let (stop, _) = h.turn_end();
    assert_eq!(stop, Some(StopReason::EndTurn));
    let got = served.got();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0], format!("GET /k/{QTOKEN}/staging-api/items?x=1 HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAccept: application/json\r\n\r\n", served.port));
    let log = h.http_log();
    assert_eq!(log, [json!({"status": 200, "headers": [["Content-Type", "text/plain"], ["Content-Length", "5"]], "body": "hello"})]);
    assert!(h.last_text(&sid).contains("http:200 hello"), "{}", h.last_text(&sid));
    // the environment: the name, a value holding the token; the note on the command line
    let all = h.cli_log();
    let env = all.iter().find(|l| l.get("env_names").is_some()).unwrap().clone();
    assert!(env["env_names"].as_array().unwrap().iter().any(|n| n == "FERRUM_VAULT_URL"), "{env}");
    assert_eq!(env["env_needles"], json!([true]));
    let argv = h.launches().pop().unwrap();
    let note = argv.iter().find_map(|a| a.strip_prefix("--append-system-prompt=")).expect("a note");
    assert_eq!(note, format!("{BUFFER_NOTE}\n\n{VAULT_NOTE_SLICE_1}"));
    // the token is in nothing the agent's log or the chat holds as text
    let text = std::fs::read_to_string(&h.log).unwrap();
    assert!(!text.contains("zq7leak"), "the fake's log never holds the address");
    let transcript = format!("{:?}", h.rt.session(&sid).unwrap().transcript);
    assert!(!transcript.contains("zq7leak") && !transcript.contains("127.0.0.1"), "{transcript}");
    // another chat of the connection, given nothing, has no variable
    let other = h.session_with_extras(None);
    h.rt.prompt(&other, "read it").unwrap();
    h.turn_end();
    assert_eq!(h.http_log().pop().unwrap(), json!({"error": "no variable"}));
    assert_eq!(served.got().len(), 1, "nothing more reached the server");
    let envs: Vec<Value> = h.cli_log().into_iter().filter(|l| l.get("env_names").is_some()).collect();
    assert_eq!(envs.len(), 2);
    assert!(!envs[1]["env_names"].as_array().unwrap().iter().any(|n| n == "FERRUM_VAULT_URL"), "{}", envs[1]);
    assert_eq!(envs[1]["env_needles"], json!([false]));
}

/// The fake alone, with `env` set for it: the log of one turn of `script`.
fn fake_alone(env: &[(&str, &str)], script: Value) -> Vec<Value> {
    use std::io::{BufRead, Write};
    let dir = tempfile::tempdir().unwrap();
    let sp = dir.path().join("script.json");
    std::fs::write(&sp, script.to_string()).unwrap();
    let log = dir.path().join("fake.log");
    let mut c = std::process::Command::new(fake_claude());
    c.args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--session-id", "s"])
        .env("FAKE_CLAUDE_SCRIPT", &sp)
        .env("FAKE_CLAUDE_LOG", &log)
        .env_remove("FERRUM_VAULT_URL")
        .current_dir(dir.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    for (k, v) in env {
        c.env(k, v);
    }
    let mut child = c.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"go\"}]}}\n").unwrap();
    stdin.flush().unwrap();
    let out = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for l in std::io::BufReader::new(out).lines() {
            let Ok(l) = l else { break };
            if l.contains("\"type\":\"result\"") {
                let _ = tx.send(());
                break;
            }
        }
    });
    let done = rx.recv_timeout(Duration::from_secs(20)).is_ok();
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    let _ = reader.join();
    assert!(done, "the fake ended its turn");
    std::fs::read_to_string(&log).unwrap().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

#[test]
fn the_fake_s_http_step_goes_to_127_0_0_1_only() {
    let one = |v: &str| fake_alone(&[("FERRUM_VAULT_URL", v)], http_script()).into_iter().filter_map(|l| l.get("http").cloned()).collect::<Vec<_>>();
    for v in [format!("http://localhost:1/k/{QTOKEN}"), format!("http://10.0.0.1:80/k/{QTOKEN}"), format!("https://127.0.0.1:1/k/{QTOKEN}"), format!("http://[::1]:1/k/{QTOKEN}"), "http://127.0.0.1:0/k/x".into()] {
        assert_eq!(one(&v), [json!({"error": "refused"})], "{v}");
    }
    assert_eq!(fake_alone(&[], http_script()).into_iter().filter_map(|l| l.get("http").cloned()).collect::<Vec<_>>(), [json!({"error": "no variable"})]);
    // a raw request, its address filled in; a close before the answer
    let served = Served::start("raw");
    let raw = json!({"turns": [[{"http_raw": "GET {URLPATH}/a HTTP/1.1\r\nHost: {HOSTPORT}\r\nX-Odd:  two  spaces\r\n\r\n"}, {"http_close_after_ms": 1, "http": {"method": "POST", "path": "/b", "body": "{}"}}]]});
    let log = fake_alone(&[("FERRUM_VAULT_URL", &served.url())], raw);
    let http: Vec<Value> = log.iter().filter_map(|l| l.get("http").cloned()).collect();
    assert_eq!(http[0]["status"], 200);
    assert_eq!(http[1], json!({"closed_after_ms": 1}));
    let got = served.got();
    assert_eq!(got[0], format!("GET /k/{QTOKEN}/a HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Odd:  two  spaces\r\n\r\n", served.port));
    assert!(got[1].starts_with(&format!("POST /k/{QTOKEN}/b HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: 2\r\n\r\n", served.port)), "{:?}", got[1]);
    assert!(!log.iter().any(|l| l.to_string().contains("zq7leak")), "the address is never logged");
}
