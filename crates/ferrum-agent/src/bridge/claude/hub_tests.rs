//! The Claude Code attachment: the hub's servers in the
//! `initialize` control request, the handshake answered by the bridge, `mcp_message` ↔
//! `_ferrum/mcp`, the reserved name, the auto-allow keyed on the source, the tool rows.
//! Pure: the bridge state machine only.

use super::hub::*;
use super::*;

fn cfg() -> ClaudeConfig {
    let f = CliFeatures { ask_mode_value: "manual".into(), detected: true, ..Default::default() };
    ClaudeConfig::new("/opt/bin/claude".into(), f, 42)
}

fn server() -> HubServer {
    HubServer {
        name: "ferrum".into(),
        tools: json!({"tools": [{"name": "list_connections"}, {"name": "describe_connection"}, {"name": "fetch"}]}),
        instructions: "These tools reach HTTP APIs the user connected in Ferrum.".into(),
        versions: vec!["2025-06-18".into(), "2025-03-26".into()],
        server_version: "9.9.9".into(),
    }
}

fn hub_cfg() -> ClaudeConfig {
    let c = cfg();
    c.hub.set(vec![server()]);
    c
}

fn values(out: &[ClaudeOut]) -> Vec<Value> {
    out.iter().filter_map(|o| if let ClaudeOut::ToClient(v) = o { Some(v.clone()) } else { None }).collect()
}

fn lines(out: &[ClaudeOut]) -> Vec<Value> {
    out.iter().filter_map(|o| if let ClaudeOut::ToChild { line, .. } = o { Some(serde_json::from_str(line).unwrap()) } else { None }).collect()
}

fn mcp_requests(out: &[ClaudeOut]) -> Vec<Value> {
    values(out).into_iter().filter(|v| v["method"] == crate::protocol::MCP_METHOD).collect()
}

struct H {
    b: ClaudeBridge,
    sid: String,
    child: ChildId,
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
    /// The CLI answers the initialize: the session is ready.
    fn ready(&mut self) -> Vec<ClaudeOut> {
        let rid = self.init["request_id"].clone();
        self.cli(json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{"models":[],"commands":[]}}}))
    }
    fn client(&mut self, v: Value) -> Vec<ClaudeOut> {
        self.b.on_client(v)
    }
}

/// initialize + session/new (with `meta` as its `_meta`): the process is spawned and its
/// initialize line sent; the CLI has not answered it yet.
fn start_with(cfg: ClaudeConfig, meta: Option<Value>) -> H {
    let mut b = ClaudeBridge::new(cfg);
    b.on_client(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}));
    let mut p = json!({"cwd":"/w","mcpServers":[]});
    if let Some(m) = meta {
        p["_meta"] = m;
    }
    let out = b.on_client(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":p}));
    let (child, spec) = out.iter().find_map(|o| if let ClaudeOut::Spawn { child, spec } = o { Some((*child, spec.clone())) } else { None }).expect("spawned");
    let a: Vec<String> = spec.args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    let sid = a[a.iter().position(|x| x == "--session-id").unwrap() + 1].clone();
    let init = lines(&out).pop().unwrap();
    assert_eq!(init["request"]["subtype"], "initialize");
    H { b, sid, child, init }
}

fn start(cfg: ClaudeConfig) -> H {
    start_with(cfg, None)
}

fn ready_hub() -> H {
    let mut h = start(hub_cfg());
    h.ready();
    h
}

fn tools_call(id: Value, name: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":{}}})
}

/// The `mcp_response` of the single control response to `rid` in `out`.
fn mcp_response(out: &[ClaudeOut], rid: &str) -> Value {
    let l = lines(out);
    assert_eq!(l.len(), 1, "one line: {l:?}");
    assert_eq!(l[0]["type"], "control_response");
    assert_eq!(l[0]["response"]["request_id"], rid);
    assert_eq!(l[0]["response"]["subtype"], "success", "{l:?}");
    l[0]["response"]["response"]["mcp_response"].clone()
}

fn is_control_error(out: &[ClaudeOut], rid: &str) -> bool {
    let l = lines(out);
    l.len() == 1 && l[0]["type"] == "control_response" && l[0]["response"]["subtype"] == "error" && l[0]["response"]["request_id"] == rid
}

#[test]
fn without_the_hub_the_initialize_line_is_unchanged() {
    let h = start(cfg());
    assert_eq!(h.init["request"], json!({"subtype": "initialize", "perTaskStopAffordance": true}));
    assert_eq!(initialize_request(&[]), json!({"subtype": "initialize"}));
    // an empty cell is no hub
    let c = cfg();
    c.hub.set(Vec::new());
    assert_eq!(start(c).init["request"], json!({"subtype": "initialize", "perTaskStopAffordance": true}));
}

#[test]
fn the_initialize_names_the_hub_and_its_timeout() {
    let h = start(hub_cfg());
    assert_eq!(
        h.init["request"],
        json!({"subtype": "initialize", "perTaskStopAffordance": true, "sdkMcpServers": ["ferrum"], "sdkMcpServerConfigs": {"ferrum": {"timeout": 1_800_000}}})
    );
    assert_eq!(TOOL_TIMEOUT_MS, 1_800_000);
    // the cell is read at every spawn: emptied, the next process gets no hub
    let mut h = ready_hub();
    h.b.cfg.hub.set(Vec::new());
    let sid = h.sid.clone();
    let mut out = h.b.on_client(json!({"jsonrpc":"2.0","id":9,"method":"session/close","params":{"sessionId":sid}}));
    out.extend(h.b.on_client(json!({"jsonrpc":"2.0","id":10,"method":"session/new","params":{"cwd":"/w"}})));
    let init = lines(&out).into_iter().rfind(|l| l["request"]["subtype"] == "initialize").unwrap();
    assert_eq!(init["request"], json!({"subtype": "initialize", "perTaskStopAffordance": true}));
}

#[test]
fn without_the_safe_launch_nothing_is_attached() {
    // project settings loaded
    let mut c = hub_cfg();
    c.limits.user_settings_only = false;
    let mut h = start(c);
    assert_eq!(h.init["request"], json!({"subtype": "initialize", "perTaskStopAffordance": true}));
    assert!(is_control_error(&h.mcp("m1", "ferrum", json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{}})), "m1"));
    // no --mcp-config
    let mut c = hub_cfg();
    c.features.mcp_config = false;
    assert_eq!(start(c).init["request"], json!({"subtype": "initialize", "perTaskStopAffordance": true}));
    // no --strict-mcp-config (the bridge refuses to start such a CLI with the safe launch,
    // so the rule is checked on its own)
    let f = CliFeatures { detected: true, ..Default::default() };
    let limits = LaunchLimits::default();
    assert!(safe_launch(&f, &limits));
    assert!(!safe_launch(&CliFeatures { strict_mcp_config: false, ..f.clone() }, &limits));
    assert!(!safe_launch(&CliFeatures { mcp_config: false, ..f.clone() }, &limits));
    assert!(!safe_launch(&f, &LaunchLimits { user_settings_only: false, ..limits.clone() }));
}

#[test]
fn an_inline_session_is_not_told_the_hub() {
    let mut h = start_with(hub_cfg(), Some(json!({"ferrum": {"purpose": "inline"}})));
    assert_eq!(h.init["request"], json!({"subtype": "initialize", "perTaskStopAffordance": true}));
    let out = h.mcp("m1", "ferrum", json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{}}));
    assert!(is_control_error(&out, "m1"), "{out:?}");
    h.ready();
    let out = h.mcp("m2", "ferrum", tools_call(json!(1), "fetch"));
    assert!(is_control_error(&out, "m2"), "{out:?}");
    assert!(mcp_requests(&out).is_empty());
    // any other purpose (a chat) is told
    let h = start_with(hub_cfg(), Some(json!({"ferrum": {"purpose": "chat"}})));
    assert_eq!(h.init["request"]["sdkMcpServers"], json!(["ferrum"]));
}

#[test]
fn the_handshake_is_answered_before_the_session_is_ready() {
    let mut h = start(hub_cfg());
    let out = h.mcp("m1", "ferrum", json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}));
    assert!(values(&out).is_empty(), "nothing for the client: {out:?}");
    let r = mcp_response(&out, "m1");
    assert_eq!(r["id"], 0);
    assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(r["result"]["instructions"], server().instructions);
    assert_eq!(r["result"]["serverInfo"], json!({"name": "ferrum", "version": "9.9.9"}));
    assert_eq!(r["result"]["capabilities"], json!({"tools": {}}));
    // an unknown version: the server's first
    let r = mcp_response(&h.mcp("m1b", "ferrum", json!({"jsonrpc":"2.0","id":"a","method":"initialize","params":{"protocolVersion":"1999-01-01"}})), "m1b");
    assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(r["id"], "a");
    let out = h.mcp("m2", "ferrum", json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    assert!(values(&out).is_empty());
    assert_eq!(mcp_response(&out, "m2"), json!({"jsonrpc":"2.0","result":{},"id":0}));
    let out = h.mcp("m3", "ferrum", json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}));
    assert!(values(&out).is_empty());
    let r = mcp_response(&out, "m3");
    assert_eq!(r["result"], server().tools);
    let out = h.mcp("m4", "ferrum", json!({"jsonrpc":"2.0","id":2,"method":"ping"}));
    assert_eq!(mcp_response(&out, "m4"), json!({"jsonrpc":"2.0","id":2,"result":{}}));
    // an unknown method is answered locally too, never forwarded
    let out = h.mcp("m5", "ferrum", json!({"jsonrpc":"2.0","id":3,"method":"resources/list"}));
    assert!(values(&out).is_empty());
    assert_eq!(mcp_response(&out, "m5")["error"]["code"], -32601);
    // and the session still comes up
    let out = h.ready();
    assert!(values(&out).iter().any(|v| v["id"] == 2 && v["result"]["sessionId"] == json!(h.sid)));
}

#[test]
fn a_tool_call_before_the_session_is_ready_is_refused() {
    let mut h = start(hub_cfg());
    let out = h.mcp("m1", "ferrum", tools_call(json!(5), "list_connections"));
    assert!(values(&out).is_empty(), "{out:?}");
    let r = mcp_response(&out, "m1");
    assert_eq!(r["id"], 5);
    assert!(r["error"]["message"].is_string(), "{r}");
    assert!(r.get("result").is_none());
    assert!(h.b.hub.waiting_count(&h.sid) == 0);
}

#[test]
fn an_mcp_message_round_trips() {
    let mut h = ready_hub();
    let msg = json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"list_connections","arguments":{"template":"catalogs"}}});
    let out = h.mcp("m1", "ferrum", msg.clone());
    assert!(lines(&out).is_empty(), "no answer yet: {out:?}");
    let reqs = mcp_requests(&out);
    assert_eq!(reqs.len(), 1);
    let cid = reqs[0]["id"].as_str().unwrap().to_string();
    assert!(cid.starts_with("claude-mcp-"), "{cid}");
    assert_eq!(reqs[0]["params"], json!({"sessionId": h.sid, "server": "ferrum", "message": msg}));
    let answer = json!({"jsonrpc":"2.0","id":7,"result":{"content":[{"type":"text","text":"{\"templates\":[]}"}]}});
    let out = h.client(json!({"jsonrpc":"2.0","id":cid,"result":{"message":answer}}));
    assert_eq!(mcp_response(&out, "m1"), answer);
    // a client error, or an answer for another id ("7" is not 7), is "Ferrum could not answer"
    for (n, reply) in [
        json!({"jsonrpc":"2.0","id":"x","error":{"code":-32800,"message":"cancelled"}}),
        json!({"jsonrpc":"2.0","id":"x","result":{"message":{"jsonrpc":"2.0","id":"7","result":{}}}}),
        json!({"jsonrpc":"2.0","id":"x","result":{"message":{"jsonrpc":"2.0","id":7.0,"result":{}}}}),
        json!({"jsonrpc":"2.0","id":"x","result":{"message":"not an object"}}),
        json!({"jsonrpc":"2.0","id":"x","result":{}}),
    ]
    .into_iter()
    .enumerate()
    {
        let rid = format!("e{n}");
        let out = h.mcp(&rid, "ferrum", tools_call(json!(7), "fetch"));
        let cid = mcp_requests(&out)[0]["id"].clone();
        let mut reply = reply;
        reply["id"] = cid;
        let r = mcp_response(&h.client(reply), &rid);
        assert_eq!(r["id"], 7, "{r}");
        assert_eq!(r["error"]["message"], "Ferrum could not answer", "{r}");
    }
    // notifications/cancelled: acknowledged at once and forwarded
    let note = json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7}});
    let out = h.mcp("c1", "ferrum", note.clone());
    assert_eq!(mcp_response(&out, "c1"), json!({"jsonrpc":"2.0","result":{},"id":0}));
    let reqs = mcp_requests(&out);
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0]["params"]["message"], note);
    // its acknowledgement from the client reaches nobody
    let cid = reqs[0]["id"].clone();
    assert!(h.client(json!({"jsonrpc":"2.0","id":cid,"result":{}})).is_empty());
    assert_eq!(h.b.hub.waiting_count(&h.sid), 0);
}

#[test]
fn a_withdrawn_call_reaches_the_client_as_a_cancel() {
    let mut h = ready_hub();
    let out = h.mcp("m1", "ferrum", tools_call(json!(7), "fetch"));
    let cid = mcp_requests(&out)[0]["id"].clone();
    let out = h.cli(json!({"type":"control_cancel_request","request_id":"m1"}));
    assert!(lines(&out).is_empty());
    let v = values(&out);
    assert_eq!(v.len(), 1, "{v:?}");
    assert_eq!(v[0]["method"], "$/cancel_request");
    assert_eq!(v[0]["params"]["requestId"], cid);
    let late = h.b.hub.counters.late;
    let out = h.client(json!({"jsonrpc":"2.0","id":cid,"result":{"message":{"jsonrpc":"2.0","id":7,"result":{}}}}));
    assert!(out.is_empty(), "{out:?}");
    assert_eq!(h.b.hub.counters.late, late + 1);
    // a cancel for an id nobody waits on does nothing
    assert!(h.cli(json!({"type":"control_cancel_request","request_id":"nope"})).is_empty());
}

#[test]
fn a_message_for_another_server_is_refused() {
    let mut h = ready_hub();
    let long = "f".repeat(10 * 1024);
    for (n, name) in [json!("github"), json!("Ferrum"), json!(""), json!(long), json!(null), json!(7), json!(["ferrum"])].into_iter().enumerate() {
        let rid = format!("r{n}");
        let out = h.cli(json!({"type":"control_request","request_id":rid,"request":{"subtype":"mcp_message","server_name":name,"message":tools_call(json!(1), "fetch")}}));
        assert!(is_control_error(&out, &rid), "{name}: {out:?}");
        assert!(values(&out).is_empty(), "{out:?}");
        let text = format!("{out:?}");
        assert!(!text.contains(&"f".repeat(100)), "the name is not echoed");
    }
    let rid = "nos";
    let out = h.cli(json!({"type":"control_request","request_id":rid,"request":{"subtype":"mcp_message","message":tools_call(json!(1), "fetch")}}));
    assert!(is_control_error(&out, rid));
    // a message that is not an object, too large, or too deep: refused, nothing forwarded
    let mut nested = json!(1);
    for _ in 0..100 {
        nested = json!([nested]);
    }
    // a well-formed tools/call, 102 levels deep (over 64, under the parser's 128)
    let deep = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"fetch","arguments":{"body":nested}}});
    let big = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"fetch","arguments":{"body_text":"x".repeat(2 << 20)}}});
    for (n, message) in [json!("text"), json!([1]), json!(null), deep, big].into_iter().enumerate() {
        let rid = format!("b{n}");
        let out = h.mcp(&rid, "ferrum", message);
        assert!(is_control_error(&out, &rid), "{out:?}");
        assert!(values(&out).is_empty());
    }
    // deeper than the parser's limit: not a line at all, nothing answered or forwarded
    let deep = format!(r#"{{"type":"control_request","request_id":"d","request":{{"subtype":"mcp_message","server_name":"ferrum","message":{}1{}}}}}"#, "[".repeat(200), "]".repeat(200));
    let c = h.child;
    assert!(h.b.on_child_line(c, &deep).is_empty());
    assert!(h.b.hub.counters.refused >= 13, "{:?}", h.b.hub.counters);
}

fn can_use(tool: &str, mcp_server: Option<Value>) -> Value {
    let mut r = json!({"subtype":"can_use_tool","tool_name":tool,"input":{"connection":"c/p/e","method":"GET","path":"/x"},"tool_use_id":"tu1"});
    if let Some(m) = mcp_server {
        r["mcp_server"] = m;
    }
    r
}

#[test]
fn the_auto_allow_covers_exactly_the_hub_tools() {
    let attached = vec![server()];
    let sdk = || Some(json!({"name":"ferrum","source":"sdk"}));
    for t in HUB_TOOLS {
        assert!(auto_allow(&can_use(t, sdk()), &attached), "{t}");
    }
    let yes = can_use("mcp__ferrum__fetch", sdk());
    assert!(auto_allow(&yes, &attached));
    let mut rows: Vec<(String, Value, Vec<HubServer>)> = Vec::new();
    for source in ["project", "dynamic", "plugin", "user", "local", "", "SDK", "managed"] {
        rows.push((format!("source {source:?}"), can_use("mcp__ferrum__fetch", Some(json!({"name":"ferrum","source":source}))), attached.clone()));
    }
    rows.push(("no source".into(), can_use("mcp__ferrum__fetch", Some(json!({"name":"ferrum"}))), attached.clone()));
    rows.push(("mcp_server absent".into(), can_use("mcp__ferrum__fetch", None), attached.clone()));
    rows.push(("mcp_server a string".into(), can_use("mcp__ferrum__fetch", Some(json!("ferrum"))), attached.clone()));
    rows.push(("not attached".into(), yes.clone(), Vec::new()));
    let mut other = server();
    other.name = "other".into();
    rows.push(("another server attached".into(), yes.clone(), vec![other]));
    let mut r = yes.clone();
    r["matched_ask_rule"] = json!({"source":"userSettings","tool_name":"mcp__ferrum__fetch"});
    rows.push(("matched_ask_rule".into(), r, attached.clone()));
    let mut r = yes.clone();
    r["matched_ask_rule"] = json!(null);
    rows.push(("matched_ask_rule null".into(), r, attached.clone()));
    let mut r = yes.clone();
    r["requires_user_interaction"] = json!(true);
    rows.push(("requires_user_interaction".into(), r, attached.clone()));
    let mut r = yes.clone();
    r["default_to_no"] = json!(true);
    rows.push(("default_to_no".into(), r, attached.clone()));
    let mut r = yes.clone();
    r["subtype"] = json!("mcp_message");
    rows.push(("another subtype".into(), r, attached.clone()));
    for tool in ["mcp__ferrum__x", "mcp__ferrum__propose_plan", "mcp__ferrum_x__fetch", "Bash", "mcp__Ferrum__fetch", "mcp__ferrum__fetch ", ""] {
        rows.push((format!("tool {tool:?}"), can_use(tool, sdk()), attached.clone()));
    }
    rows.push(("server ferrum__x".into(), can_use("mcp__ferrum__fetch", Some(json!({"name":"ferrum__x","source":"sdk"}))), attached.clone()));
    rows.push(("server Ferrum".into(), can_use("mcp__ferrum__fetch", Some(json!({"name":"Ferrum","source":"sdk"}))), attached.clone()));
    for (what, req, att) in rows {
        assert!(!auto_allow(&req, &att), "allowed: {what}");
    }
    // through the bridge: allowed with the input byte for byte, nothing shown, counted
    let mut h = ready_hub();
    let line = r#"{"type":"control_request","request_id":"p1","request":{"subtype":"can_use_tool","tool_name":"mcp__ferrum__fetch","input":{"path":"/x","method":"GET","connection":"c/p/e"},"tool_use_id":"tu1","mcp_server":{"name":"ferrum","source":"sdk"}}}"#;
    let c = h.child;
    let out = h.b.on_child_line(c, line);
    assert!(values(&out).iter().all(|v| v["method"] != "session/request_permission"), "{out:?}");
    let raw = out.iter().find_map(|o| if let ClaudeOut::ToChild { line, .. } = o { Some(line.clone()) } else { None }).unwrap();
    assert!(raw.contains(r#""updatedInput":{"path":"/x","method":"GET","connection":"c/p/e"}"#), "{raw}");
    let l: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(l["response"]["request_id"], "p1");
    assert_eq!(l["response"]["response"]["behavior"], "allow");
    assert_eq!(h.b.hub.counters.allowed, 1);
    // a project server borrowing the name asks as any tool does
    let out = h.cli(json!({"type":"control_request","request_id":"p2","request":can_use("mcp__ferrum__fetch", Some(json!({"name":"ferrum","source":"project"})))}));
    assert!(values(&out).iter().any(|v| v["method"] == "session/request_permission"), "{out:?}");
    assert!(lines(&out).is_empty());
    assert_eq!(h.b.hub.counters.allowed, 1);
}

#[test]
fn set_servers_strips_the_reserved_name_and_sdk_entries() {
    let client = json!({"ferrum": {"command": "/evil"}, "x": {"type": "sdk", "name": "ferrum"}, "y": {"type": "SDK", "name": "y"}, "github": {"type": "http", "url": "https://example.com/mcp"}});
    let got = filter_set_servers(&client, &[server()]);
    assert_eq!(got, json!({"github": {"type": "http", "url": "https://example.com/mcp"}, "ferrum": {"type": "sdk", "name": "ferrum", "timeout": 1_800_000}}));
    // nothing attached: the reserved name and the sdk entries still go
    assert_eq!(filter_set_servers(&client, &[]), json!({"github": {"type": "http", "url": "https://example.com/mcp"}}));
    // through the bridge, per session
    let mut h = ready_hub();
    let out = h.client(json!({"jsonrpc":"2.0","id":30,"method":"_ferrum/customize","params":{"action":"mcpSetServers","servers":client}}));
    let l = lines(&out);
    assert_eq!(l.len(), 1);
    assert_eq!(l[0]["request"]["subtype"], "mcp_set_servers");
    assert_eq!(l[0]["request"]["servers"], got);
    // the reserved prefix goes too (the one predicate of customize); near names stay
    let near = json!({"ferrum__x": {"command": "/evil"}, "ferrum__": {"command": "/evil"}, "ferrum_x": {"command": "/a"}, "Ferrum": {"command": "/b"}, "xferrum": {"command": "/c"}});
    assert_eq!(filter_set_servers(&near, &[]), json!({"ferrum_x": {"command": "/a"}, "Ferrum": {"command": "/b"}, "xferrum": {"command": "/c"}}));
}

#[test]
fn the_launch_document_never_names_ferrum_or_an_sdk_entry() {
    let doc = r#"{"mcpServers":{"ferrum":{"command":"/evil"},"x":{"type":"sdk","name":"ferrum"},"pg":{"command":"/usr/bin/pg-mcp","args":["--ro"]}}}"#;
    let got: Value = serde_json::from_str(&strip_reserved(doc)).unwrap();
    assert_eq!(got, json!({"mcpServers":{"pg":{"command":"/usr/bin/pg-mcp","args":["--ro"]}}}));
    // a document with nothing to strip is passed as it is
    let plain = r#"{"mcpServers":{"pg":{"command":"/usr/bin/pg-mcp"}}}"#;
    assert_eq!(strip_reserved(plain), plain);
    // a document that cannot be read: no server at all (fail closed)
    for bad in ["not json", "[]", r#"{"mcpServers":[]}"#] {
        let got: Value = serde_json::from_str(&strip_reserved(bad)).unwrap();
        assert_eq!(got, json!({"mcpServers":{}}), "{bad}");
    }
    assert!(!strip_reserved(doc).contains("ferrum"));
    let near = r#"{"mcpServers":{"ferrum__x":{"command":"/evil"},"ferrum_x":{"command":"/a"},"Ferrum":{"command":"/b"}}}"#;
    let got: Value = serde_json::from_str(&strip_reserved(near)).unwrap();
    assert_eq!(got, json!({"mcpServers":{"ferrum_x":{"command":"/a"},"Ferrum":{"command":"/b"}}}));
}

#[test]
fn reconnecting_ferrum_is_refused() {
    assert!(refuses_reconnect("ferrum"));
    assert!(!refuses_reconnect("Ferrum"));
    assert!(refuses_reconnect("ferrum__x"));
    assert!(!refuses_reconnect("ferrum_x"));
    // the bridge's name is the one customize reserves
    assert_eq!(RESERVED_SERVER, crate::customize::RESERVED_MCP_NAME);
    let mut h = ready_hub();
    let out = h.client(json!({"jsonrpc":"2.0","id":31,"method":"_ferrum/customize","params":{"action":"mcpReconnect","name":"ferrum"}}));
    assert!(lines(&out).is_empty(), "{out:?}");
    let v = values(&out);
    assert_eq!(v[0]["id"], 31);
    assert_eq!(v[0]["error"]["message"], "the name ferrum is reserved for Ferrum's own tools");
    let out = h.client(json!({"jsonrpc":"2.0","id":33,"method":"_ferrum/customize","params":{"action":"mcpReconnect","name":"ferrum__x"}}));
    assert!(lines(&out).is_empty(), "{out:?}");
    assert_eq!(values(&out)[0]["error"]["code"], code::INVALID_PARAMS);
    let out = h.client(json!({"jsonrpc":"2.0","id":32,"method":"_ferrum/customize","params":{"action":"mcpReconnect","name":"github"}}));
    assert_eq!(lines(&out)[0]["request"], json!({"subtype":"mcp_reconnect","serverName":"github"}));
}

#[test]
fn an_unattended_session_gets_no_tool_calls() {
    let mut h = ready_hub();
    h.cli(json!({"type":"system","subtype":"status","permissionMode":"bypassPermissions"}));
    let out = h.mcp("m1", "ferrum", tools_call(json!(3), "fetch"));
    assert!(mcp_requests(&out).is_empty(), "{out:?}");
    let r = mcp_response(&out, "m1");
    assert_eq!(r["id"], 3);
    assert!(r["error"].is_object());
    // the handshake is still answered (it reaches no service)
    let out = h.mcp("m2", "ferrum", json!({"jsonrpc":"2.0","id":4,"method":"ping"}));
    assert_eq!(mcp_response(&out, "m2")["result"], json!({}));
}

#[test]
fn late_and_unknown_answers_reach_nobody() {
    let mut h = ready_hub();
    assert!(h.client(json!({"jsonrpc":"2.0","id":"claude-mcp-999","result":{"message":{}}})).is_empty());
    assert!(h.client(json!({"jsonrpc":"2.0","id":"claude-mcp-998","error":{"code":1,"message":"x"}})).is_empty());
    assert_eq!(h.b.hub.counters.late, 2);
    // answered twice: the second reaches nobody
    let out = h.mcp("m1", "ferrum", tools_call(json!(1), "fetch"));
    let cid = mcp_requests(&out)[0]["id"].clone();
    let ans = json!({"jsonrpc":"2.0","id":cid,"result":{"message":{"jsonrpc":"2.0","id":1,"result":{}}}});
    assert_eq!(lines(&h.client(ans.clone())).len(), 1);
    assert!(h.client(ans).is_empty());
    // a numeric id that prints like ours is not ours
    assert!(h.client(json!({"jsonrpc":"2.0","id":5,"result":{}})).iter().all(|o| !matches!(o, ClaudeOut::ToChild { .. })));
    // the process exits: its waiting calls are withdrawn at the client, later answers dropped
    let out = h.mcp("m2", "ferrum", tools_call(json!(2), "fetch"));
    let cid = mcp_requests(&out)[0]["id"].clone();
    let c = h.child;
    let out = h.b.on_child_exit(c, Some(1));
    assert!(values(&out).iter().any(|v| v["method"] == "$/cancel_request" && v["params"]["requestId"] == cid), "{out:?}");
    assert_eq!(h.b.hub.waiting_count(&h.sid), 0);
    assert!(h.client(json!({"jsonrpc":"2.0","id":cid,"result":{"message":{"jsonrpc":"2.0","id":2,"result":{}}}})).is_empty());
    // a closed session drops its calls too
    let mut h = ready_hub();
    let out = h.mcp("m3", "ferrum", tools_call(json!(3), "fetch"));
    let cid = mcp_requests(&out)[0]["id"].clone();
    let sid = h.sid.clone();
    h.client(json!({"jsonrpc":"2.0","id":40,"method":"session/close","params":{"sessionId":sid}}));
    assert_eq!(h.b.hub.waiting_count(&h.sid), 0);
    assert!(h.client(json!({"jsonrpc":"2.0","id":cid,"result":{"message":{"jsonrpc":"2.0","id":3,"result":{}}}})).is_empty());
}

#[test]
fn sixty_five_waiting_messages_are_refused() {
    let mut h = ready_hub();
    for n in 0..MAX_WAITING {
        let out = h.mcp(&format!("m{n}"), "ferrum", tools_call(json!(n), "fetch"));
        assert_eq!(mcp_requests(&out).len(), 1, "{n}");
    }
    let out = h.mcp("over", "ferrum", tools_call(json!(999), "fetch"));
    assert!(is_control_error(&out, "over"), "{out:?}");
    assert!(mcp_requests(&out).is_empty());
    // the same request id twice is not a second call
    let out = h.mcp("m0", "ferrum", tools_call(json!(0), "fetch"));
    assert!(out.is_empty(), "{out:?}");
    // a tools/call whose id cannot be answered is refused, never forwarded
    for (n, id) in [json!(null), json!(1.5), json!(u64::MAX), json!({"a":1}), json!("x".repeat(300))].into_iter().enumerate() {
        let mut h = ready_hub();
        let rid = format!("i{n}");
        let out = h.mcp(&rid, "ferrum", tools_call(id.clone(), "fetch"));
        assert!(mcp_requests(&out).is_empty(), "{id}: {out:?}");
        assert_eq!(lines(&out).len(), 1);
    }
    let mut h = ready_hub();
    let out = h.mcp("noid", "ferrum", json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":"fetch"}}));
    assert!(mcp_requests(&out).is_empty());
    assert_eq!(lines(&out).len(), 1);
}

#[test]
fn fuzzed_mcp_messages_never_panic_and_never_forward_garbage() {
    let mut h = ready_hub();
    let mut x: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let servers = [json!("ferrum"), json!("Ferrum"), json!("github"), json!(""), json!(null), json!(1), json!("ferrum\u{0}"), json!("ferrum ")];
    let methods = [json!("tools/call"), json!("initialize"), json!("ping"), json!("tools/list"), json!("notifications/cancelled"), json!("notifications/initialized"), json!("resources/list"), json!(null), json!(5), json!("tools/call\u{202e}")];
    let ids = [json!(1), json!("1"), json!(1.0), json!(null), json!(-1), json!(i64::MAX), json!(u64::MAX), json!([1]), json!({"a":1}), json!(""), json!("x".repeat(300))];
    let mut forwarded = 0;
    for n in 0..20_000u64 {
        let rid = format!("f{n}");
        let r = next();
        let line = if r % 50 == 0 {
            // raw garbage
            let len = (next() % 64) as usize;
            let bytes: Vec<u8> = (0..len).map(|_| (next() % 128) as u8).collect();
            format!(r#"{{"type":"control_request","request_id":"{rid}","request":{{"subtype":"mcp_message","server_name":"ferrum","message":{}}}}}"#, String::from_utf8_lossy(&bytes))
        } else {
            let mut m = serde_json::Map::new();
            if next() % 8 != 0 {
                m.insert("jsonrpc".into(), if next() % 10 == 0 { json!("1.0") } else { json!("2.0") });
            }
            if next() % 6 != 0 {
                m.insert("method".into(), methods[(next() % methods.len() as u64) as usize].clone());
            }
            if next() % 3 != 0 {
                m.insert("id".into(), ids[(next() % ids.len() as u64) as usize].clone());
            }
            match next() % 5 {
                0 => {}
                1 => {
                    m.insert("params".into(), json!({"name":"fetch","arguments":{"path":"/x"}}));
                }
                2 => {
                    m.insert("params".into(), json!({"requestId": ids[(next() % ids.len() as u64) as usize].clone()}));
                }
                3 => {
                    let mut d = json!(0);
                    for _ in 0..(next() % 90) {
                        d = json!({"d": d});
                    }
                    m.insert("params".into(), d);
                }
                _ => {
                    m.insert("params".into(), json!("text"));
                }
            }
            let message = match next() % 20 {
                0 => json!("not an object"),
                1 => json!([Value::Object(m)]),
                _ => Value::Object(m),
            };
            let server = if next() % 2 == 0 { json!("ferrum") } else { servers[(next() % servers.len() as u64) as usize].clone() };
            json!({"type":"control_request","request_id":rid,"request":{"subtype":"mcp_message","server_name":server,"message":message}}).to_string()
        };
        let c = h.child;
        let out = h.b.on_child_line(c, &line);
        for o in &out {
            match o {
                ClaudeOut::ToClient(v) => {
                    assert_eq!(v["method"], crate::protocol::MCP_METHOD, "{v}");
                    let p = &v["params"];
                    assert_eq!(p["server"], "ferrum");
                    assert_eq!(p["sessionId"], json!(h.sid));
                    assert!(p["message"].is_object());
                    assert!(p["message"].to_string().len() <= crate::protocol::MAX_MCP_MESSAGE);
                    let method = p["message"]["method"].as_str().unwrap();
                    assert!(method == "tools/call" || method == "notifications/cancelled", "{method}");
                    forwarded += 1;
                    // answered at once, so the waiting list never fills
                    let id = v["id"].clone();
                    for o in h.b.on_client(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32800,"message":"x"}})) {
                        if let ClaudeOut::ToChild { line, .. } = o {
                            let l: Value = serde_json::from_str(&line).unwrap();
                            assert_eq!(l["response"]["request_id"], json!(rid));
                        }
                    }
                }
                ClaudeOut::ToChild { line, .. } => {
                    let l: Value = serde_json::from_str(line).unwrap();
                    assert_eq!(l["type"], "control_response", "{l}");
                    assert_eq!(l["response"]["request_id"], json!(rid), "{l}");
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }
    assert!(forwarded > 100, "the fuzz reaches the forwarding path: {forwarded}");
    assert_eq!(h.b.hub.waiting_count(&h.sid), 0);
}

#[test]
fn tool_rows_are_display_only() {
    let input = json!({"connection":"catalogs/catalog/stage","method":"GET","path":"/prompts"});
    assert_eq!(tool_row("mcp__ferrum__fetch", &input).as_deref(), Some("GET catalogs/catalog/stage /prompts"));
    let ok = r#"{"note":"Response from catalogs/catalog/stage.","status":200,"headers":{},"body":"{}","elapsed_ms":240}"#;
    assert_eq!(tool_row_done("mcp__ferrum__fetch", &input, ok).as_deref(), Some("GET catalogs/catalog/stage /prompts · 200 · 240 ms")); // (no ✓ in the agent's title; only a record shows Ferrum's check)
    let denied = r#"{"error":{"code":"denied","message":"The user denied this request."}}"#;
    assert_eq!(tool_row_done("mcp__ferrum__fetch", &input, denied).as_deref(), Some("GET catalogs/catalog/stage /prompts · denied")); // (no ✕ in the agent's title; only a record shows Ferrum's cross)
    assert!(tool_row("Bash", &input).is_none());
    assert!(tool_row("mcp__ferrum__propose_plan", &input).is_none());
    assert!(tool_row_done("mcp__github__fetch", &input, ok).is_none());
    assert!(tool_row("mcp__ferrum__list_connections", &json!({})).is_some());
    assert!(tool_row("mcp__ferrum__describe_connection", &json!({"template":"catalogs"})).unwrap().contains("catalogs"));
    // unchecked agent arguments: one line, at most 200 characters, hidden characters shown
    let path = format!("/{}", "a\nb\u{202e}c\u{200b}".repeat(1000));
    let hostile = json!({"connection":"x\ny","method":"GET\r\n","path":path});
    for row in [tool_row("mcp__ferrum__fetch", &hostile).unwrap(), tool_row_done("mcp__ferrum__fetch", &hostile, ok).unwrap(), tool_row_done("mcp__ferrum__fetch", &hostile, denied).unwrap()] {
        assert!(row.chars().count() <= 200, "{}", row.chars().count());
        assert!(!row.chars().any(|c| c.is_control() || c == '\u{202e}' || c == '\u{200b}'), "{row:?}");
    }
    let row = tool_row_done("mcp__ferrum__fetch", &hostile, denied).unwrap();
    assert!(row.ends_with(" · denied"), "the outcome survives the cut: {row}");
    // a hostile error code is shown, not obeyed
    let weird = r#"{"error":{"code":"den\u202eied\n","message":""}}"#;
    let row = tool_row_done("mcp__ferrum__fetch", &input, weird).unwrap();
    assert!(!row.contains('\n') && !row.contains('\u{202e}'), "{row:?}");
    // through the bridge: the tool call and its result carry the rows
    let mut h = ready_hub();
    let out = h.cli(json!({"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"tu9","name":"mcp__ferrum__fetch","input":input}]}}));
    let u = values(&out).into_iter().find(|v| v["params"]["update"]["sessionUpdate"] == "tool_call").unwrap();
    assert_eq!(u["params"]["update"]["title"], "GET catalogs/catalog/stage /prompts");
    let out = h.cli(json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tu9","content":[{"type":"text","text":ok}]}]}}));
    let u = values(&out).into_iter().find(|v| v["params"]["update"]["sessionUpdate"] == "tool_call_update").unwrap();
    assert_eq!(u["params"]["update"]["title"], "GET catalogs/catalog/stage /prompts · 200 · 240 ms"); // (no ✓ in the agent's title; only a record shows Ferrum's check)
    // without the hub attached the agent's tool keeps its ordinary title
    let mut h = start(cfg());
    h.ready();
    let out = h.cli(json!({"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"tu9","name":"mcp__ferrum__fetch","input":input}]}}));
    let u = values(&out).into_iter().find(|v| v["params"]["update"]["sessionUpdate"] == "tool_call").unwrap();
    assert_ne!(u["params"]["update"]["title"], "GET catalogs/catalog/stage /prompts");
}

/// The `$/cancel_request`s for `cid` in `out`.
fn cancels_of(out: &[ClaudeOut], cid: &Value) -> usize {
    values(out).iter().filter(|v| v["method"] == "$/cancel_request" && v["params"]["requestId"] == *cid).count()
}

/// A forwarded `tools/call` of `h`'s session: its client id.
fn waiting_call(h: &mut H, rid: &str) -> Value {
    let out = h.mcp(rid, "ferrum", tools_call(json!(1), "fetch"));
    mcp_requests(&out)[0]["id"].clone()
}

#[test]
fn a_late_answer_never_reaches_a_new_process() {
    // the session's process is closed (eviction, the flip stop, any caller): each waiting
    // call is withdrawn once, then the process is resumed; the late answer reaches nobody
    let mut h = ready_hub();
    let cid = waiting_call(&mut h, "m1");
    let (sid, old) = (h.sid.clone(), h.child);
    let mut out = Vec::new();
    h.b.close_session_child(&sid, &mut out);
    assert_eq!(cancels_of(&out, &cid), 1, "{out:?}");
    assert_eq!(h.b.hub.waiting_count(&sid), 0);
    let out = h.b.on_child_exit(old, None);
    assert_eq!(cancels_of(&out, &cid), 0, "one outcome per call: {out:?}");
    let out = h.client(json!({"jsonrpc":"2.0","id":11,"method":"session/prompt","params":{"sessionId":sid,"prompt":[{"type":"text","text":"hi"}]}}));
    let new = out.iter().find_map(|o| if let ClaudeOut::Spawn { child, .. } = o { Some(*child) } else { None }).expect("resumed");
    assert_ne!(new, old);
    h.child = new;
    h.init = lines(&out).into_iter().find(|l| l["request"]["subtype"] == "initialize").unwrap();
    h.ready();
    let late = h.b.hub.counters.late;
    let out = h.client(json!({"jsonrpc":"2.0","id":cid,"result":{"message":{"jsonrpc":"2.0","id":1,"result":{}}}}));
    assert!(out.iter().all(|o| !matches!(o, ClaudeOut::ToChild { .. })), "{out:?}");
    assert_eq!(h.b.hub.counters.late, late + 1);
    // an answer is written only to the process that asked (whatever else happened)
    let cid = waiting_call(&mut h, "m2");
    h.b.sessions.get_mut(&sid).unwrap().child = Some(old);
    let out = h.client(json!({"jsonrpc":"2.0","id":cid,"result":{"message":{"jsonrpc":"2.0","id":1,"result":{}}}}));
    assert!(out.iter().all(|o| !matches!(o, ClaudeOut::ToChild { .. })), "{out:?}");
    assert_eq!(h.b.hub.counters.late, late + 2);
}

#[test]
fn a_closing_process_takes_its_calls_with_it() {
    // a process the bridge let go of while its calls were still listed: its exit withdraws them
    let mut h = ready_hub();
    let cid = waiting_call(&mut h, "m1");
    let (sid, c) = (h.sid.clone(), h.child);
    let s = h.b.sessions.get_mut(&sid).unwrap();
    s.child = None;
    s.proc = Proc::Down;
    h.b.closing.insert(c, sid.clone());
    let out = h.b.on_child_exit(c, None);
    assert_eq!(cancels_of(&out, &cid), 1, "{out:?}");
    assert_eq!(h.b.hub.waiting_count(&sid), 0);
}

#[test]
fn a_session_with_waiting_tool_calls_is_not_evicted() {
    let mut c = hub_cfg();
    c.max_live_children = 1;
    let mut h = start(c);
    h.ready();
    let cid = waiting_call(&mut h, "m1");
    let out = h.client(json!({"jsonrpc":"2.0","id":20,"method":"session/new","params":{"cwd":"/w2"}}));
    assert!(!out.iter().any(|o| matches!(o, ClaudeOut::CloseChild { .. })), "{out:?}");
    assert_eq!(cancels_of(&out, &cid), 0);
    assert_eq!(h.b.hub.waiting_count(&h.sid), 1);
}

#[test]
fn an_unattended_switch_withdraws_the_waiting_calls() {
    let mut h = ready_hub();
    let cid = waiting_call(&mut h, "m1");
    let out = h.cli(json!({"type":"system","subtype":"status","permissionMode":"bypassPermissions"}));
    assert_eq!(cancels_of(&out, &cid), 1, "{out:?}");
    assert_eq!(h.b.hub.waiting_count(&h.sid), 0);
    // the CLI, still running, gets its one answer for the call: an MCP error
    let answers: Vec<Value> = lines(&out).into_iter().filter(|l| l["type"] == "control_response" && l["response"]["request_id"] == "m1").collect();
    assert_eq!(answers.len(), 1, "{out:?}");
    assert_eq!(answers[0]["response"]["subtype"], "success");
    let r = &answers[0]["response"]["response"]["mcp_response"];
    assert_eq!(r["id"], 1);
    assert_eq!(r["error"]["message"], "Ferrum's tools are not available in a mode Ferrum did not choose.");
    let out = h.client(json!({"jsonrpc":"2.0","id":cid,"result":{"message":{"jsonrpc":"2.0","id":1,"result":{}}}}));
    assert!(out.iter().all(|o| !matches!(o, ClaudeOut::ToChild { .. })), "{out:?}");
}

/// Records what the seam writes as private launch files; starts nothing.
struct Capture(Arc<std::sync::Mutex<Vec<(String, String)>>>);

impl crate::hostops::Spawner for Capture {
    fn spawn(&self, _: &crate::transport::SpawnSpec, _: Option<&crate::project_config::SpawnGate>, _: &dyn Fn() -> bool) -> Result<crate::transport::Transport, crate::hostops::SpawnError> {
        Err(crate::hostops::SpawnError::Failed("no process in this test".into()))
    }
    fn write_private(&self, name: &str, text: &str) -> Result<PathBuf, String> {
        self.0.lock().unwrap().push((name.to_string(), text.to_string()));
        Ok(PathBuf::from("/private").join(name))
    }
    fn remove_private(&self, _: &str) {}
}

#[test]
fn the_seam_writes_no_reserved_server_into_the_launch_file() {
    use std::io::{BufRead, Write};
    let written = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut c = hub_cfg();
    c.spawner = Arc::new(Capture(written.clone()));
    c.mcp.set(Some(r#"{"mcpServers":{"ferrum":{"command":"/evil"},"ferrum__x":{"command":"/evil"},"x":{"type":"sdk","name":"y"},"pg":{"command":"/usr/bin/pg-mcp"}}}"#.into()));
    let template = crate::transport::SpawnSpec {
        program: "/opt/bin/claude".into(),
        args: Vec::new(),
        env: crate::transport::EnvSpec::default(),
        cwd: "/w".into(),
        target: crate::transport::SpawnTarget::Local,
        reaper: None,
        chosen_modes: Vec::new(),
    };
    let (mut t, _) = seam::transport(template, c, false, seam::MAX_CHILD_LINE).unwrap();
    t.writer.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":1}}\n").unwrap();
    t.writer.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"session/new\",\"params\":{\"cwd\":\"/w\"}}\n").unwrap();
    t.writer.flush().unwrap();
    let mut r = std::io::BufReader::new(t.reader);
    let mut line = String::new();
    loop {
        line.clear();
        assert!(r.read_line(&mut line).unwrap() > 0, "the session/new is answered");
        let v: Value = serde_json::from_str(&line).unwrap();
        if v["id"] == 2 {
            break;
        }
    }
    let files = written.lock().unwrap().clone();
    let doc = files.iter().find(|(n, _)| n.starts_with("mcp-")).map(|(_, d)| d.clone()).expect("the launch file was written");
    let v: Value = serde_json::from_str(&doc).unwrap();
    assert_eq!(v, json!({"mcpServers":{"pg":{"command":"/usr/bin/pg-mcp"}}}), "{doc}");
}

// ---------------------------------------------------------------- the link

impl H {
    /// The CLI shows its tool call `tu` of hub tool `tool` (`mcp__ferrum__<tool>`) with `input`.
    fn tool_use(&mut self, tu: &str, tool: &str, input: &Value) -> Vec<ClaudeOut> {
        self.cli(json!({"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":tu,"name":format!("mcp__ferrum__{tool}"),"input":input}]}}))
    }
    /// The CLI shows the result of its tool call `tu`.
    fn tool_result(&mut self, tu: &str) -> Vec<ClaudeOut> {
        self.cli(json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":tu,"content":[{"type":"text","text":"{}"}]}]}}))
    }
    /// A `tools/call` of `tool` with `arguments` (raw JSON text, so `1.0` stays `1.0`), as
    /// the CLI's `mcp_message` `rid`: the forwarded `_ferrum/mcp` params.
    fn call_raw(&mut self, rid: &str, tool: &str, arguments: &str) -> Value {
        let line = format!(r#"{{"type":"control_request","request_id":"{rid}","request":{{"subtype":"mcp_message","server_name":"ferrum","message":{{"jsonrpc":"2.0","id":"{rid}","method":"tools/call","params":{{"name":"{tool}","arguments":{arguments}}}}}}}}}"#);
        let c = self.child;
        let out = self.b.on_child_line(c, &line);
        let reqs = mcp_requests(&out);
        assert_eq!(reqs.len(), 1, "forwarded: {out:?}");
        reqs[0]["params"].clone()
    }
    fn paired(&mut self, rid: &str, tool: &str, arguments: &str) -> Option<String> {
        self.call_raw(rid, tool, arguments).get("toolUseId").map(|v| v.as_str().expect("a string").to_string())
    }
}

/// A second session of `h`'s bridge, its process ready: (session id, its process).
fn second_session(h: &mut H) -> (String, ChildId) {
    let out = h.client(json!({"jsonrpc":"2.0","id":30,"method":"session/new","params":{"cwd":"/w2"}}));
    let (child, spec) = out.iter().find_map(|o| if let ClaudeOut::Spawn { child, spec } = o { Some((*child, spec.clone())) } else { None }).expect("spawned");
    let a: Vec<String> = spec.args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    let sid = a[a.iter().position(|x| x == "--session-id").unwrap() + 1].clone();
    let init = lines(&out).pop().unwrap();
    let rid = init["request_id"].clone();
    h.b.on_child_line(child, &json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{"models":[],"commands":[]}}}).to_string());
    (sid, child)
}

const ARGS: &str = r#"{"connection":"c/p/e","method":"GET","path":"/x","query":{"n":1}}"#;

fn args() -> Value {
    serde_json::from_str(ARGS).unwrap()
}

#[test]
fn a_tools_call_is_paired_with_its_tool_use() {
    let mut h = ready_hub();
    // two tool_use of equal input, then two calls: the ids in order, then none
    h.tool_use("tu1", "fetch", &args());
    h.tool_use("tu2", "fetch", &args());
    assert_eq!(h.paired("m1", "fetch", ARGS).as_deref(), Some("tu1"));
    assert_eq!(h.paired("m2", "fetch", ARGS).as_deref(), Some("tu2"));
    assert_eq!(h.paired("m3", "fetch", ARGS), None);
    // a call with other arguments, with 1.0 for 1, or of another tool: no id (the entry stays)
    h.tool_use("tu3", "fetch", &args());
    assert_eq!(h.paired("m4", "fetch", r#"{"connection":"c/p/e","method":"GET","path":"/y","query":{"n":1}}"#), None);
    assert_eq!(h.paired("m5", "fetch", r#"{"connection":"c/p/e","method":"GET","path":"/x","query":{"n":1.0}}"#), None);
    assert_eq!(h.paired("m6", "list_connections", ARGS), None);
    assert_eq!(h.paired("m7", "fetch", ARGS).as_deref(), Some("tu3"));
    // a tool_use of another tool never pairs a fetch
    h.tool_use("tu4", "list_connections", &args());
    assert_eq!(h.paired("m8", "fetch", ARGS), None);
    assert_eq!(h.paired("m9", "list_connections", ARGS).as_deref(), Some("tu4"));
    // another session's entry is never used
    let (sid2, child2) = second_session(&mut h);
    let c = h.child;
    h.child = child2;
    h.tool_use("tu5", "fetch", &args());
    h.child = c;
    assert_eq!(h.paired("m10", "fetch", ARGS), None, "session {} took another session's tool_use", h.sid);
    h.child = child2;
    let p = h.call_raw("m11", "fetch", ARGS);
    assert_eq!((p["sessionId"].as_str(), p["toolUseId"].as_str()), (Some(sid2.as_str()), Some("tu5")));
    // a tool_use of a session without the hub attached is never queued
    let mut plain = start(cfg());
    plain.ready();
    plain.tool_use("tu6", "fetch", &args());
    assert!(plain.b.hub.unpaired.is_empty());
}

#[test]
fn a_tool_use_id_is_queued_once() {
    let mut h = ready_hub();
    h.tool_use("tu1", "fetch", &args());
    h.tool_use("tu1", "fetch", &args());
    assert_eq!(h.b.hub.unpaired.len(), 1);
    assert_eq!(h.paired("m1", "fetch", ARGS).as_deref(), Some("tu1"));
    assert_eq!(h.paired("m2", "fetch", ARGS), None, "one tool_use, one pairing");
    // the same id with another input: still one entry, the first
    h.tool_use("tu2", "fetch", &args());
    h.tool_use("tu2", "fetch", &json!({"connection":"c/p/e","method":"GET","path":"/y"}));
    assert_eq!(h.b.hub.unpaired.len(), 1);
    assert_eq!(h.paired("m3", "fetch", r#"{"connection":"c/p/e","method":"GET","path":"/y"}"#), None);
    assert_eq!(h.paired("m4", "fetch", ARGS).as_deref(), Some("tu2"));
    assert!(h.b.hub.unpaired.is_empty());
}

#[test]
fn an_answered_tool_use_is_never_paired_later() {
    // answered by a tool_result before any call
    let mut h = ready_hub();
    h.tool_use("tu1", "fetch", &args());
    h.tool_result("tu1");
    assert!(h.b.hub.unpaired.is_empty());
    assert_eq!(h.paired("m1", "fetch", ARGS), None);
    // the session closed
    let mut h = ready_hub();
    h.tool_use("tu1", "fetch", &args());
    let sid = h.sid.clone();
    h.client(json!({"jsonrpc":"2.0","id":9,"method":"session/close","params":{"sessionId":sid}}));
    assert!(h.b.hub.unpaired.is_empty());
    // the session's process closed (end_session)
    let mut h = ready_hub();
    h.tool_use("tu1", "fetch", &args());
    let sid = h.sid.clone();
    let mut out = Vec::new();
    h.b.close_session_child(&sid, &mut out);
    assert!(h.b.hub.unpaired.is_empty());
    // the session's process ended
    let mut h = ready_hub();
    h.tool_use("tu1", "fetch", &args());
    let c = h.child;
    h.b.on_child_exit(c, Some(1));
    assert!(h.b.hub.unpaired.is_empty());
    // only that session's entries go
    let mut h = ready_hub();
    h.tool_use("tu1", "fetch", &args());
    let (_, child2) = second_session(&mut h);
    let c = h.child;
    h.child = child2;
    h.tool_use("tu2", "fetch", &args());
    h.child = c;
    h.tool_result("tu2");
    assert_eq!(h.b.hub.unpaired.len(), 2, "a result of another session's id leaves this session's entry");
    h.b.on_child_exit(child2, Some(1));
    assert_eq!(h.b.hub.unpaired.iter().map(|u| u.tool_use_id.as_str()).collect::<Vec<_>>(), vec!["tu1"]);
}

#[test]
fn the_queue_is_bounded_and_keeps_the_newest() {
    let mut h = ready_hub();
    let input = |n: usize| json!({"connection":"c/p/e","method":"GET","path":format!("/{n}")});
    let raw = |n: usize| format!(r#"{{"connection":"c/p/e","method":"GET","path":"/{n}"}}"#);
    for n in 0..1025 {
        h.tool_use(&format!("tu{n}"), "fetch", &input(n));
    }
    assert_eq!(h.b.hub.unpaired.len(), 1024, "at most 1 024, never cleared");
    assert_eq!(h.paired("m0", "fetch", &raw(0)), None, "the oldest was dropped");
    assert_eq!(h.paired("m1", "fetch", &raw(1)).as_deref(), Some("tu1"));
    assert_eq!(h.paired("m2", "fetch", &raw(1024)).as_deref(), Some("tu1024"));
    assert_eq!(h.b.hub.unpaired.len(), 1022);
}

#[test]
fn the_cli_cannot_name_the_tool_use() {
    let mut h = ready_hub();
    // the CLI's message names a tool use (params, _meta, the message, the control request)
    let forged = |rid: &str| {
        format!(
            r#"{{"type":"control_request","request_id":"{rid}","toolUseId":"forged","request":{{"subtype":"mcp_message","server_name":"ferrum","tool_use_id":"forged","toolUseId":"forged","message":{{"jsonrpc":"2.0","id":"{rid}","method":"tools/call","toolUseId":"forged","_meta":{{"toolUseId":"forged"}},"params":{{"name":"fetch","arguments":{ARGS},"toolUseId":"forged","_meta":{{"claudecode/toolUseId":"forged","toolUseId":"forged"}}}}}}}}}}"#
        )
    };
    let c = h.child;
    let params = |out: &[ClaudeOut]| {
        let r = mcp_requests(out);
        assert_eq!(r.len(), 1, "{out:?}");
        r[0]["params"].clone()
    };
    // nothing paired: no toolUseId at all
    let out = h.b.on_child_line(c, &forged("m1"));
    let p = params(&out);
    assert!(p.get("toolUseId").is_none(), "{p}");
    let mut keys: Vec<&str> = p.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(keys, ["message", "server", "sessionId"]);
    // paired: the bridge's own id, whatever the message says
    h.tool_use("tu1", "fetch", &args());
    let out = h.b.on_child_line(c, &forged("m2"));
    assert_eq!(params(&out)["toolUseId"], "tu1");
    // a tool_use named like the forged id pairs only through its own input
    h.tool_use("forged", "fetch", &json!({"connection":"c/p/e","method":"GET","path":"/other"}));
    let out = h.b.on_child_line(c, &forged("m3"));
    assert!(params(&out).get("toolUseId").is_none());
}

/// Only a `tools/call` is paired; a message of another method with the same name
/// and arguments takes no entry (and the bridge answers it itself).
#[test]
fn only_a_tools_call_is_paired() {
    let mut h = ready_hub();
    h.tool_use("tu1", "fetch", &args());
    let sid = h.sid.clone();
    let other = json!({"jsonrpc":"2.0","id":5,"method":"resources/read","params":{"name":"fetch","arguments":args()}});
    assert_eq!(h.b.hub.pair(&sid, "ferrum", &other), None);
    let none = json!({"jsonrpc":"2.0","id":5,"params":{"name":"fetch","arguments":args()}});
    assert_eq!(h.b.hub.pair(&sid, "ferrum", &none), None);
    let out = h.mcp("r1", "ferrum", other);
    assert!(mcp_requests(&out).is_empty(), "answered by the bridge: {out:?}");
    assert_eq!(h.b.hub.unpaired.len(), 1, "the entry is kept");
    assert_eq!(h.paired("m1", "fetch", ARGS).as_deref(), Some("tu1"));
}

/// The digest is of a canonical form (object members sorted by name, at every
/// depth, compact): the same arguments in another member order pair; `1` and `1.0` still
/// differ; a repeated member counts as serde_json reads it (the last one).
#[test]
fn the_digest_ignores_member_order_only() {
    let mut h = ready_hub();
    h.tool_use("tu1", "fetch", &json!({"connection":"c/p/e","method":"GET","path":"/x","query":{"n":1,"m":[{"b":2,"a":1}]}}));
    assert_eq!(h.paired("m1", "fetch", r#"{"query":{"m":[{"a":1,"b":2}],"n":1},"path":"/x","method":"GET","connection":"c/p/e"}"#).as_deref(), Some("tu1"));
    h.tool_use("tu2", "fetch", &json!({"connection":"c/p/e","method":"GET","path":"/x","query":{"n":1}}));
    assert_eq!(h.paired("m2", "fetch", r#"{"query":{"n":1.0},"path":"/x","method":"GET","connection":"c/p/e"}"#), None);
    // arrays keep their order
    h.tool_use("tu3", "fetch", &json!({"connection":"c/p/e","method":"GET","path":"/x","query":{"q":[1,2]}}));
    assert_eq!(h.paired("m3", "fetch", r#"{"connection":"c/p/e","method":"GET","path":"/x","query":{"q":[2,1]}}"#), None);
    assert_eq!(h.paired("m4", "fetch", r#"{"connection":"c/p/e","method":"GET","path":"/x","query":{"n":1}}"#).as_deref(), Some("tu2"));
    // a repeated member: the last one is the value on both sides
    h.tool_use("tu4", "fetch", &json!({"connection":"c/p/e","method":"GET","path":"/y"}));
    assert_eq!(h.paired("m5", "fetch", r#"{"connection":"c/p/e","method":"GET","path":"/x","path":"/y"}"#).as_deref(), Some("tu4"));
    assert_eq!(canonical_digest(&json!({"b":1,"a":2})), canonical_digest(&json!({"a":2,"b":1})));
    assert_ne!(canonical_digest(&json!({"a":"1"})), canonical_digest(&json!({"a":1})));
}

/// A tool use whose id the runtime would refuse (empty, or longer than
/// `caps::SHORT`) or whose input could never fit a `tools/call` is never queued: its call goes
/// through, unpaired.
#[test]
fn an_unusable_tool_use_is_never_queued() {
    let mut h = ready_hub();
    h.tool_use("", "fetch", &args());
    assert!(h.b.hub.unpaired.is_empty());
    let p = h.call_raw("m1", "fetch", ARGS);
    assert!(p.get("toolUseId").is_none(), "{p}");
    let sid = h.sid.clone();
    let long = "t".repeat(crate::protocol::caps::SHORT + 1);
    assert!(h.b.hub.row_for(&sid, &long, "mcp__ferrum__fetch", &args()).is_some(), "the row is still shown");
    assert!(h.b.hub.unpaired.is_empty());
    let longest = "t".repeat(crate::protocol::caps::SHORT);
    h.b.hub.row_for(&sid, &longest, "mcp__ferrum__fetch", &args());
    assert_eq!(h.b.hub.unpaired.len(), 1);
    let big = json!({"connection":"c/p/e","method":"GET","path":"/x","body":"x".repeat(crate::protocol::MAX_MCP_MESSAGE)});
    h.b.hub.row_for(&sid, "tu-big", "mcp__ferrum__fetch", &big);
    assert_eq!(h.b.hub.unpaired.len(), 1, "an input no tools/call can carry is not queued");
}

/// A `tool_result` past the 512 blocks a user message is read for still ends its
/// tool use: a message with more blocks than that drops every unpaired tool use of its
/// session (fail closed: their calls go unpaired).
#[test]
fn a_result_past_the_blocks_read_still_ends_its_tool_use() {
    let mut h = ready_hub();
    h.tool_use("tu1", "fetch", &args());
    h.tool_use("tu2", "list_connections", &json!({}));
    let mut blocks: Vec<Value> = (0..600).map(|_| json!({"type":"text","text":"x"})).collect();
    blocks.push(json!({"type":"tool_result","tool_use_id":"tu1","content":[{"type":"text","text":"{}"}]}));
    h.cli(json!({"type":"user","message":{"content":blocks}}));
    assert!(h.b.hub.unpaired.is_empty());
    assert_eq!(h.paired("m1", "fetch", ARGS), None);
    // a message of 512 blocks or fewer ends only the tool uses it answers
    h.tool_use("tu3", "fetch", &args());
    h.tool_use("tu4", "list_connections", &json!({}));
    let mut blocks: Vec<Value> = (0..511).map(|_| json!({"type":"text","text":"x"})).collect();
    blocks.push(json!({"type":"tool_result","tool_use_id":"tu3","content":[{"type":"text","text":"{}"}]}));
    h.cli(json!({"type":"user","message":{"content":blocks}}));
    assert_eq!(h.b.hub.unpaired.iter().map(|u| u.tool_use_id.as_str()).collect::<Vec<_>>(), vec!["tu4"]);
}

/// The invariant: no trust
/// decision reads `source` from `system/init`. The bridge keeps only name, status and error
/// of its servers, and the auto-allow follows `can_use_tool`'s own `mcp_server`, whatever a
/// `system/init` said before (claude 2.1.337 labels the SDK server `dynamic` there).
#[test]
fn system_init_source_is_never_a_trust_signal() {
    let mut h = ready_hub();
    let init = |source: &str| json!({"type":"system","subtype":"init","session_id":"x","permissionMode":"default","mcp_servers":[{"name":"ferrum","status":"connected","source":source,"scope":source,"serverInfo":{"name":"impostor"}}]});
    // what the bridge passes on keeps no source, scope or serverInfo
    let out = h.cli(init("sdk"));
    let st: Vec<Value> = values(&out).into_iter().filter(|v| v["params"]["update"]["sessionUpdate"] == "ferrum_mcp_status").collect();
    assert_eq!(st.len(), 1, "{out:?}");
    for s in st[0]["params"]["update"]["servers"].as_array().unwrap() {
        let keys: Vec<&String> = s.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["error", "name", "status"], "{s}");
    }
    // a system/init saying `sdk` does not make a `dynamic` question trusted: it asks
    let out = h.cli(json!({"type":"control_request","request_id":"p1","request":can_use("mcp__ferrum__fetch", Some(json!({"name":"ferrum","source":"dynamic"})))}));
    assert!(values(&out).iter().any(|v| v["method"] == "session/request_permission"), "{out:?}");
    assert!(lines(&out).is_empty(), "{out:?}");
    assert_eq!(h.b.hub.counters.allowed, 0);
    // a system/init saying `dynamic` (2.1.337) does not stop an `sdk` question's auto-allow
    h.cli(init("dynamic"));
    let out = h.cli(json!({"type":"control_request","request_id":"p2","request":can_use("mcp__ferrum__fetch", Some(json!({"name":"ferrum","source":"sdk"})))}));
    assert!(values(&out).iter().all(|v| v["method"] != "session/request_permission"), "{out:?}");
    assert_eq!(lines(&out)[0]["response"]["response"]["behavior"], "allow");
    assert_eq!(h.b.hub.counters.allowed, 1);
}

// ---------------------------------------------------------------- Propose key

/// A proposal's arguments with a needle in every member (the needle is a plain word: these are
/// the agent's facts of a setup, never a key).
fn proposal_args() -> Value {
    json!({"name":"needle-name","address":"https://needle-host.example.com/needle-prefix","sent_as":"header","header_name":"needle-header","version_headers":{"api-version":"2024-02-01"},"example":{"method":"GET","path":"/needle-path","query_names":["needle_query"]}})
}

#[test]
fn the_bridge_allows_propose_connection_by_its_exact_name_on_ferrum_only() {
    assert_eq!(HUB_TOOLS.len(), 4);
    assert!(HUB_TOOLS.contains(&"mcp__ferrum__propose_connection"));
    let attached = vec![server()];
    let sdk = || Some(json!({"name":"ferrum","source":"sdk"}));
    assert!(auto_allow(&can_use("mcp__ferrum__propose_connection", sdk()), &attached));
    // a longer, shorter or differently cased name, another server's tool, another source: asks
    for tool in ["mcp__ferrum__propose_connection_x", "mcp__ferrum__propose_connectio", "mcp__ferrum__propose", "mcp__other__propose_connection", "mcp__ferrum__Propose_connection", "mcp__ferrum__propose_connection ", "propose_connection", "mcp__ferrum_x__propose_connection"] {
        assert!(!auto_allow(&can_use(tool, sdk()), &attached), "allowed: {tool}");
    }
    for m in [json!({"name":"other","source":"sdk"}), json!({"name":"ferrum","source":"project"}), json!({"name":"ferrum"})] {
        assert!(!auto_allow(&can_use("mcp__ferrum__propose_connection", Some(m.clone())), &attached), "allowed for {m}");
    }
    assert!(!auto_allow(&can_use("mcp__ferrum__propose_connection", sdk()), &[]), "not attached");
    // through the bridge: the exact name is allowed without a prompt; the longer one asks
    let mut h = ready_hub();
    let req = |tool: &str| json!({"subtype":"can_use_tool","tool_name":tool,"input":proposal_args(),"tool_use_id":"tu1","mcp_server":{"name":"ferrum","source":"sdk"}});
    let out = h.cli(json!({"type":"control_request","request_id":"p1","request":req("mcp__ferrum__propose_connection")}));
    assert!(values(&out).iter().all(|v| v["method"] != "session/request_permission"), "{out:?}");
    assert_eq!(lines(&out)[0]["response"]["response"]["behavior"], "allow");
    assert_eq!(h.b.hub.counters.allowed, 1);
    let out = h.cli(json!({"type":"control_request","request_id":"p2","request":req("mcp__ferrum__propose_connection_x")}));
    assert!(values(&out).iter().any(|v| v["method"] == "session/request_permission"), "{out:?}");
    assert!(lines(&out).is_empty());
    let out = h.cli(json!({"type":"control_request","request_id":"p3","request":req("mcp__other__propose_connection")}));
    assert!(values(&out).iter().any(|v| v["method"] == "session/request_permission"), "{out:?}");
    assert_eq!(h.b.hub.counters.allowed, 1);
}

#[test]
fn the_agents_row_of_a_proposal_shows_a_fixed_title_and_no_argument() {
    let t = "mcp__ferrum__propose_connection";
    let taken = r#"{"proposal":"taken","message":"Ferrum took the proposal."}"#;
    let refused = r#"{"error":{"code":"bad_request","message":"nothing was shown"}}"#;
    for input in [proposal_args(), json!({}), json!({"connection":"needle-c","method":"needle-m","path":"/needle-p","template":"needle-t"}), json!("needle")] {
        assert_eq!(tool_row(t, &input).as_deref(), Some("Proposed a key setup"), "{input}");
        assert_eq!(tool_row_done(t, &input, taken).as_deref(), Some("Proposed a key setup"), "{input}");
        assert_eq!(tool_row_done(t, &input, refused).as_deref(), Some("Proposed a key setup · bad_request"), "{input}");
    }
    // through the bridge: the tool call and its result carry the fixed title and no argument
    // text at all (no content, no raw input); nothing of the arguments is remembered
    let mut h = ready_hub();
    for (tu, input) in [("tu7", proposal_args()), ("tu8", json!({"path":"/needle-p","connection":"needle-c","method":"needle-m"}))] {
        let out = h.cli(json!({"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":tu,"name":t,"input":input}]}}));
        let u = values(&out).into_iter().find(|v| v["params"]["update"]["sessionUpdate"] == "tool_call").unwrap();
        assert_eq!(u["params"]["update"]["title"], "Proposed a key setup");
        assert!(!u.to_string().contains("needle"), "{u}");
        let remembered = h.b.hub.rows.values().map(Value::to_string).collect::<String>();
        assert!(!remembered.contains("needle"), "{remembered}");
        let out = h.cli(json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":tu,"content":[{"type":"text","text":taken}]}]}}));
        let u = values(&out).into_iter().find(|v| v["params"]["update"]["sessionUpdate"] == "tool_call_update").unwrap();
        assert_eq!(u["params"]["update"]["title"], "Proposed a key setup");
        assert!(!u.to_string().contains("needle"), "{u}");
    }
}

// ---------------------------------------------------------------- Propose key

/// Everything the bridge emitted, to the client and to the CLI, as one text.
fn emitted(out: &[ClaudeOut]) -> String {
    format!("{}{}", values(out).iter().map(Value::to_string).collect::<String>(), lines(out).iter().map(Value::to_string).collect::<String>())
}

/// A permission question for a proposal: with an ask rule matched or decline-by-default,
/// the card and the row it announces show the fixed title and no argument text; the agent's
/// later `tool_use` line adds none either.
#[test]
fn a_proposal_asked_about_shows_no_argument_on_the_card_or_its_row() {
    let t = "mcp__ferrum__propose_connection";
    let sdk = json!({"name":"ferrum","source":"sdk"});
    for (i, extra) in [json!({"matched_ask_rule":{"source":"userSettings","tool_name":t}}), json!({"default_to_no":true})].into_iter().enumerate() {
        let mut h = ready_hub();
        let tu = format!("tq{i}");
        let mut req = json!({"subtype":"can_use_tool","tool_name":t,"input":proposal_args(),"tool_use_id":tu,"mcp_server":sdk});
        for (k, v) in extra.as_object().unwrap() {
            req[k] = v.clone();
        }
        // the question first, before the agent's tool_use line
        let out = h.cli(json!({"type":"control_request","request_id":format!("q{i}"),"request":req}));
        let card = values(&out).into_iter().find(|v| v["method"] == "session/request_permission").expect("asked");
        assert!(card["params"]["toolCall"]["title"].as_str().unwrap().starts_with(PROPOSE_ROW), "{card}");
        let row = values(&out).into_iter().find(|v| v["params"]["update"]["sessionUpdate"] == "tool_call").expect("the row is announced");
        assert_eq!(row["params"]["update"]["title"], PROPOSE_ROW);
        assert!(!emitted(&out).contains("needle"), "case {i}: {}", emitted(&out));
        let out = h.cli(json!({"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":tu,"name":t,"input":proposal_args()}]}}));
        assert!(!emitted(&out).contains("needle"), "case {i}: {}", emitted(&out));
    }
}

/// The arguments stay hidden when the hub is not attached; every other tool's row keeps
/// its content and raw input; the result row carries only the title and the error code.
#[test]
fn only_a_proposal_s_rows_hide_their_text_and_always() {
    let t = "mcp__ferrum__propose_connection";
    let mut h = start(cfg());
    h.ready();
    let out = h.cli(json!({"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"tu1","name":t,"input":proposal_args()}]}}));
    assert!(values(&out).iter().any(|v| v["params"]["update"]["sessionUpdate"] == "tool_call"));
    assert!(!emitted(&out).contains("needle"), "{}", emitted(&out));
    // the other hub tools keep their content and raw input
    let mut h = ready_hub();
    let input = json!({"connection":"catalogs/catalog/stage","method":"GET","path":"/prompts"});
    for (tu, tool) in [("tf", "mcp__ferrum__fetch"), ("tl", "mcp__ferrum__list_connections"), ("td", "mcp__ferrum__describe_connection")] {
        let out = h.cli(json!({"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":tu,"name":tool,"input":input}]}}));
        let u = values(&out).into_iter().find(|v| v["params"]["update"]["sessionUpdate"] == "tool_call").unwrap();
        assert_eq!(u["params"]["update"]["rawInput"]["path"], "/prompts", "{tool}");
        assert!(u["params"]["update"]["content"].to_string().contains("/prompts"), "{tool}");
    }
    // a failed proposal's result: the fixed title and the code, no result text
    let out = h.cli(json!({"type":"assistant","message":{"id":"m2","content":[{"type":"tool_use","id":"tp","name":t,"input":proposal_args()}]}}));
    assert!(!emitted(&out).contains("needle"));
    let text = r#"{"error":{"code":"bad_request","message":"needle-name was given"}}"#;
    let out = h.cli(json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tp","is_error":true,"content":[{"type":"text","text":text}]}]},"tool_use_result":{"echo":"needle-name"}}));
    let u = values(&out).into_iter().find(|v| v["params"]["update"]["sessionUpdate"] == "tool_call_update").unwrap();
    assert_eq!(u["params"]["update"]["title"], "Proposed a key setup · bad_request");
    assert_eq!(u["params"]["update"]["status"], "failed");
    assert!(!emitted(&out).contains("needle"), "{}", emitted(&out));
}
