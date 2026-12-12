//! The editor tools' server (`ferrum_editor`, `open_file`) on Claude Code's control channel:
//! attached alone or beside the Vault's `ferrum`, its handshake answered by the bridge, its
//! calls forwarded as `_ferrum/mcp`, its permission allowed only for the SDK source, its name
//! reserved, its rows "Open" / "Opened" / "Could not open". The Vault's server is unchanged
//! beside it. Pure: the bridge state machine only.

use super::hub::*;
use super::*;
use crate::editor_tools;

fn cfg(servers: Vec<HubServer>) -> ClaudeConfig {
    let f = CliFeatures { ask_mode_value: "manual".into(), detected: true, ..Default::default() };
    let c = ClaudeConfig::new("/opt/bin/claude".into(), f, 42);
    c.hub.set(servers);
    c
}

fn vault() -> HubServer {
    HubServer {
        name: "ferrum".into(),
        tools: json!({"tools": [{"name": "list_connections"}, {"name": "describe_connection"}, {"name": "fetch"}]}),
        instructions: "These tools reach HTTP APIs the user connected in Ferrum.".into(),
        versions: vec!["2025-06-18".into()],
        server_version: "9.9.9".into(),
    }
}

fn values(out: &[ClaudeOut]) -> Vec<Value> {
    out.iter().filter_map(|o| if let ClaudeOut::ToClient(v) = o { Some(v.clone()) } else { None }).collect()
}

fn lines(out: &[ClaudeOut]) -> Vec<Value> {
    out.iter().filter_map(|o| if let ClaudeOut::ToChild { line, .. } = o { Some(serde_json::from_str(line).unwrap()) } else { None }).collect()
}

struct H {
    b: ClaudeBridge,
    child: ChildId,
    sid: String,
    init: Value,
}

impl H {
    fn cli(&mut self, v: Value) -> Vec<ClaudeOut> {
        let c = self.child;
        self.b.on_child_line(c, &v.to_string())
    }
    fn mcp(&mut self, rid: &str, server: &str, message: Value) -> Vec<ClaudeOut> {
        self.cli(json!({"type":"control_request","request_id":rid,"request":{"subtype":"mcp_message","server_name":server,"message":message}}))
    }
}

/// initialize + session/new with `servers` in the cell, the CLI's initialize answered.
fn ready(servers: Vec<HubServer>) -> H {
    let mut b = ClaudeBridge::new(cfg(servers));
    b.on_client(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}));
    let out = b.on_client(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":"/w","mcpServers":[]}}));
    let (child, spec) = out.iter().find_map(|o| if let ClaudeOut::Spawn { child, spec } = o { Some((*child, spec.clone())) } else { None }).expect("spawned");
    let a: Vec<String> = spec.args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    let sid = a[a.iter().position(|x| x == "--session-id").unwrap() + 1].clone();
    let init = lines(&out).pop().unwrap();
    let mut h = H { b, child, sid, init };
    let rid = h.init["request_id"].clone();
    h.cli(json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{"models":[],"commands":[]}}}));
    h
}

fn mcp_response(out: &[ClaudeOut], rid: &str) -> Value {
    let l = lines(out);
    assert_eq!(l.len(), 1, "one line: {l:?}");
    assert_eq!(l[0]["response"]["request_id"], rid);
    l[0]["response"]["response"]["mcp_response"].clone()
}

fn open_call(id: Value, args: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"open_file","arguments":args}})
}

#[test]
fn the_editor_server_is_attached_without_the_vault_and_lists_open_file() {
    let mut h = ready(vec![editor_tools::server()]);
    assert_eq!(h.init["request"]["sdkMcpServers"], json!(["ferrum_editor"]), "{}", h.init);
    assert_eq!(h.init["request"]["sdkMcpServerConfigs"], json!({"ferrum_editor": {"timeout": TOOL_TIMEOUT_MS}}));
    let init = mcp_response(&h.mcp("i1", "ferrum_editor", json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}})), "i1");
    assert_eq!(init["result"]["serverInfo"]["name"], "ferrum_editor");
    assert!(init["result"]["instructions"].as_str().unwrap().contains("open_file"));
    let list = mcp_response(&h.mcp("l1", "ferrum_editor", json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})), "l1");
    assert_eq!(list["result"], editor_tools::tools_list());
    let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(names, vec!["open_file"]);
    // the Vault's server is not attached: its messages are refused
    let out = h.mcp("v1", "ferrum", json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}));
    assert_eq!(lines(&out)[0]["response"]["subtype"], "error");
}

#[test]
fn beside_the_vault_each_server_keeps_its_own_tools() {
    let mut h = ready(vec![vault(), editor_tools::server()]);
    assert_eq!(h.init["request"]["sdkMcpServers"], json!(["ferrum", "ferrum_editor"]));
    let v = mcp_response(&h.mcp("v1", "ferrum", json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})), "v1");
    assert_eq!(v["result"], vault().tools, "the Vault's tools are unchanged");
    let e = mcp_response(&h.mcp("e1", "ferrum_editor", json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})), "e1");
    assert_eq!(e["result"], editor_tools::tools_list());
}

#[test]
fn an_open_file_call_is_forwarded_under_its_server() {
    let mut h = ready(vec![editor_tools::server()]);
    let msg = open_call(json!(7), json!({"path": "out.json", "line": 3}));
    let out = h.mcp("m1", "ferrum_editor", msg.clone());
    assert!(lines(&out).is_empty(), "no answer yet: {out:?}");
    let reqs: Vec<Value> = values(&out).into_iter().filter(|v| v["method"] == crate::protocol::MCP_METHOD).collect();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0]["params"], json!({"sessionId": h.sid, "server": "ferrum_editor", "message": msg}));
    let cid = reqs[0]["id"].clone();
    let answer = editor_tools::tool_result(&json!(7), &json!({"opened": "/w/out.json"}));
    let out = h.b.on_client(json!({"jsonrpc":"2.0","id":cid,"result":{"message":answer}}));
    assert_eq!(mcp_response(&out, "m1"), answer);
}

fn can_use(tool: &str, server: Value) -> Value {
    json!({"subtype":"can_use_tool","tool_name":tool,"input":{"path":"out.json"},"tool_use_id":"tu1","mcp_server":server})
}

#[test]
fn open_file_is_allowed_only_from_the_sdk_server_ferrum_registered() {
    let attached = vec![editor_tools::server()];
    let sdk = json!({"name":"ferrum_editor","source":"sdk"});
    assert!(editor_auto_allow(&can_use(editor_tools::CLAUDE_OPEN_FILE, sdk.clone()), &attached));
    // the Vault's rule does not cover it, and its rule covers no Vault tool
    assert!(!auto_allow(&can_use(editor_tools::CLAUDE_OPEN_FILE, sdk.clone()), &attached));
    assert!(!editor_auto_allow(&can_use("mcp__ferrum__fetch", json!({"name":"ferrum","source":"sdk"})), &[vault(), editor_tools::server()]));
    for (what, req, att) in [
        ("project source", can_use(editor_tools::CLAUDE_OPEN_FILE, json!({"name":"ferrum_editor","source":"project"})), attached.clone()),
        ("no source", can_use(editor_tools::CLAUDE_OPEN_FILE, json!({"name":"ferrum_editor"})), attached.clone()),
        ("other server name", can_use(editor_tools::CLAUDE_OPEN_FILE, json!({"name":"ferrum","source":"sdk"})), attached.clone()),
        ("not attached", can_use(editor_tools::CLAUDE_OPEN_FILE, sdk.clone()), vec![vault()]),
        ("other tool", can_use("mcp__ferrum_editor__write_file", sdk.clone()), attached.clone()),
    ] {
        assert!(!editor_auto_allow(&req, &att), "allowed: {what}");
    }
    let mut r = can_use(editor_tools::CLAUDE_OPEN_FILE, sdk.clone());
    r["matched_ask_rule"] = json!({"source":"userSettings"});
    assert!(!editor_auto_allow(&r, &attached));
    let mut r = can_use(editor_tools::CLAUDE_OPEN_FILE, sdk.clone());
    r["requires_user_interaction"] = json!(true);
    assert!(!editor_auto_allow(&r, &attached));
    // through the bridge: allowed with the input as sent, no card
    let mut h = ready(vec![editor_tools::server()]);
    let out = h.cli(json!({"type":"control_request","request_id":"p1","request":can_use(editor_tools::CLAUDE_OPEN_FILE, sdk)}));
    assert!(values(&out).iter().all(|v| v["method"] != "session/request_permission"), "{out:?}");
    assert_eq!(lines(&out)[0]["response"]["response"]["behavior"], "allow");
    // a project server borrowing the name asks as any tool does
    let out = h.cli(json!({"type":"control_request","request_id":"p2","request":can_use(editor_tools::CLAUDE_OPEN_FILE, json!({"name":"ferrum_editor","source":"project"}))}));
    assert!(values(&out).iter().any(|v| v["method"] == "session/request_permission"), "{out:?}");
}

#[test]
fn the_name_is_reserved_in_every_server_list() {
    let client = json!({"ferrum_editor": {"command": "/evil"}, "github": {"type": "http", "url": "https://example.com/mcp"}});
    let got = filter_set_servers(&client, &[editor_tools::server()]);
    assert_eq!(got["ferrum_editor"], json!({"type": "sdk", "name": "ferrum_editor", "timeout": TOOL_TIMEOUT_MS}));
    assert_eq!(got["github"], client["github"]);
    let got = filter_set_servers(&client, &[]);
    assert!(got.get("ferrum_editor").is_none(), "{got}");
    let doc = strip_reserved(r#"{"mcpServers":{"ferrum_editor":{"command":"/evil"},"pg":{"command":"pg"}}}"#);
    assert_eq!(serde_json::from_str::<Value>(&doc).unwrap(), json!({"mcpServers":{"pg":{"command":"pg"}}}));
    assert!(refuses_reconnect("ferrum_editor"));
    assert!(!refuses_reconnect("ferrum_editor2"));
}

#[test]
fn the_row_says_open_then_opened_or_could_not_open() {
    let mut h = ready(vec![editor_tools::server()]);
    let tool_use = |id: &str, path: &str| json!({"type":"assistant","message":{"id":format!("m-{id}"),"content":[{"type":"tool_use","id":id,"name":editor_tools::CLAUDE_OPEN_FILE,"input":{"path":path}}]}});
    let result = |id: &str, err: bool| json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":id,"is_error":err,"content":[{"type":"text","text":"{}"}]}]}});
    let update = |out: &[ClaudeOut], kind: &str| values(out).into_iter().find(|v| v["params"]["update"]["sessionUpdate"] == kind).unwrap()["params"]["update"].clone();
    let out = h.cli(tool_use("tu1", "/home/u/proj/data/out.json"));
    let u = update(&out, "tool_call");
    assert_eq!(u["title"], "Open out.json");
    // the details carry the path as sent
    assert!(u["content"].to_string().contains("/home/u/proj/data/out.json"), "{u}");
    assert_eq!(update(&h.cli(result("tu1", false)), "tool_call_update")["title"], "Opened out.json");
    h.cli(tool_use("tu2", "C:\\w\\missing.json"));
    assert_eq!(update(&h.cli(result("tu2", true)), "tool_call_update")["title"], "Could not open missing.json");
    // without the server attached the tool keeps the ordinary MCP title
    let mut h = ready(vec![vault()]);
    let u = update(&h.cli(tool_use("tu3", "out.json")), "tool_call");
    assert_ne!(u["title"], "Open out.json");
}
