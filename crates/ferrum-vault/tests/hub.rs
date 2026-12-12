//! The `ferrum` MCP server as a state machine. Every message here
//! comes from a hostile agent; each strictness rule has a test that fails without it.

use ferrum_vault::hub::*;
use serde_json::{Map, Value, json};

fn call(name: &str, args: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}})
}

fn rpc(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": 9, "method": method, "params": params})
}

fn reply(r: Route) -> Value {
    match r {
        Route::Reply(v) => v,
        other => panic!("expected a reply, got {other:?}"),
    }
}

/// The tool error of a refused call: (code, message). Panics when it is not one.
fn refused(msg: &Value) -> (String, String) {
    let v = reply(route(msg));
    assert_eq!(v["result"]["isError"], json!(true), "{v}");
    let text = v["result"]["content"][0]["text"].as_str().unwrap();
    let body: Value = serde_json::from_str(text).unwrap();
    (body["error"]["code"].as_str().unwrap().to_string(), body["error"]["message"].as_str().unwrap().to_string())
}

fn assert_bad(msg: &Value, member: &str) {
    let (code, message) = refused(msg);
    assert_eq!(code, "bad_request", "{msg}");
    assert!(message.starts_with(member), "{message:?} should start with {member:?} for {msg}");
}

fn accepted(msg: &Value) -> ToolCall {
    match route(msg) {
        Route::Call { call, .. } => call,
        other => panic!("expected a call, got {other:?} for {msg}"),
    }
}

fn fetch_ok() -> Value {
    json!({"connection": "loremapi/catalog/stage", "method": "GET", "path": "/api/public/v2/prompts"})
}

fn with(mut base: Value, key: &str, v: Value) -> Value {
    base[key] = v;
    base
}

#[test]
fn initialize_answers_with_the_instructions_and_a_known_version() {
    for (asked, answered) in [("2025-03-26", "2025-03-26"), ("2024-11-05", "2024-11-05"), ("2025-06-18", "2025-06-18"), ("1999-01-01", "2025-06-18")] {
        let v = reply(route(&rpc("initialize", json!({"protocolVersion": asked, "capabilities": {}}))));
        assert_eq!(v["id"], json!(9));
        assert_eq!(v["jsonrpc"], json!("2.0"));
        let r = &v["result"];
        assert_eq!(r["protocolVersion"], json!(answered));
        assert_eq!(r["capabilities"], json!({"tools": {}}));
        assert_eq!(r["serverInfo"], json!({"name": "ferrum", "version": env!("CARGO_PKG_VERSION")}));
        assert_eq!(r["instructions"], json!(format!("{INSTRUCTIONS} {INSTRUCTIONS_PROPOSE}"))); // (the propose sentence is served after the instructions)
    }
    // No version, a wrong type, no params at all: the newest known one.
    for params in [json!({}), json!({"protocolVersion": 5}), json!(null), json!([])] {
        let v = reply(route(&rpc("initialize", params)));
        assert_eq!(v["result"]["protocolVersion"], json!("2025-06-18"));
    }
    assert_eq!(initialize_result(Some("2024-11-05"))["protocolVersion"], json!("2024-11-05"));
    assert_eq!(initialize_result(None)["protocolVersion"], json!(PROTOCOL_VERSIONS[0]));
    assert_eq!(reply(route(&rpc("ping", json!({}))))["result"], json!({}));
    assert!(INSTRUCTIONS.starts_with("These tools reach HTTP APIs") && INSTRUCTIONS.ends_with("paste keys into the chat."));
    assert_eq!(SERVER_NAME, "ferrum");
    // The instructions without the sentence about `propose_plan`.
    assert_eq!(INSTRUCTIONS, include_str!("fixtures/hub-instructions.txt"));
}

#[test]
fn c6_tools_are_not_mentioned_before_c6() {
    let served = [initialize_result(None).to_string(), tools_list().to_string(), reply(route(&rpc("tools/list", json!({})))).to_string()];
    for text in served {
        assert!(!text.contains("propose_plan") && !text.contains("plan_status"), "{text}");
    }
    assert!(!INSTRUCTIONS.contains("propose_plan"));
}

#[test]
fn tools_list_is_the_spec_verbatim() {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/hub-tools.json")).unwrap();
    assert_eq!(tools_list(), fixture);
    let v = reply(route(&rpc("tools/list", json!({}))));
    assert_eq!(v["result"], fixture);
    let names: Vec<&str> = fixture["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, TOOLS);
    for t in fixture["tools"].as_array().unwrap() {
        assert_eq!(t["inputSchema"]["additionalProperties"], json!(false));
    }
}

#[test]
fn every_schema_refuses_unknown_members() {
    for (tool, args) in [
        ("list_connections", json!({"template": "x", "extra": 1})),
        ("describe_connection", json!({"template": "x", "extra": 1})),
        ("fetch", with(fetch_ok(), "extra", json!(1))),
        ("list_connections", json!({"extra": null})),
        ("fetch", with(fetch_ok(), "Method", json!("GET"))),
    ] {
        let (code, message) = refused(&call(tool, args.clone()));
        assert_eq!(code, "bad_request", "{tool} {args}");
        assert!(message.contains("xtra") || message.contains("Method"), "{message}");
        assert!(message.contains("unknown member"), "{message}");
    }
    // A hostile member name is shown cut and without control characters.
    let long = format!("a\nb{}", "z".repeat(500));
    let (_, message) = refused(&call("fetch", with(fetch_ok(), &long, json!(1))));
    assert!(message.len() < 100 && !message.contains('\n'), "{message}");
    // Control characters and display-changing characters never reach a message.
    for c in ['\r', '\u{1b}', '\u{7f}', '\u{85}', '\0', '\t', '\u{202A}', '\u{202E}', '\u{2066}', '\u{2069}', '\u{200B}', '\u{200F}', '\u{FEFF}'] {
        let (_, message) = refused(&call("fetch", with(fetch_ok(), &format!("a{c}b"), json!(1))));
        assert!(message.starts_with("a?b: unknown member"), "{c:?}: {message:?}");
    }
    let (_, message) = refused(&call("list_connections", json!({"é\u{200E}": 1})));
    assert!(message.starts_with("é?: unknown member"), "{message:?}");
    // The valid ones pass.
    assert!(matches!(accepted(&call("list_connections", json!({}))), ToolCall::List(_)));
    assert!(matches!(accepted(&call("fetch", fetch_ok())), ToolCall::Fetch(_)));
}

#[test]
fn bounds_refuse_and_never_cut() {
    // list_connections
    let list = |k: &str, v: Value| call("list_connections", json!({ k: v }));
    assert_bad(&list("template", json!("t".repeat(33))), "template");
    assert_bad(&list("project", json!("p".repeat(65))), "project");
    assert_bad(&list("environment", json!("e".repeat(33))), "environment");
    assert_bad(&list("query", json!("q".repeat(65))), "query");
    assert_bad(&list("cursor", json!("c".repeat(129))), "cursor");
    assert_bad(&list("limit", json!(0)), "limit");
    assert_bad(&list("limit", json!(201)), "limit");
    assert_bad(&list("limit", json!(-1)), "limit");
    assert_bad(&list("limit", json!(1.5)), "limit");
    assert_bad(&list("limit", json!(5.0)), "limit");
    assert_bad(&list("limit", json!("5")), "limit");
    assert_bad(&list("limit", json!(u64::MAX)), "limit");
    assert_bad(&list("template", json!(5)), "template");
    assert_bad(&list("template", json!(null)), "template");
    // At the bound: accepted, not changed.
    let ToolCall::List(a) = accepted(&list("template", json!("t".repeat(32)))) else { panic!() };
    assert_eq!(a.template.as_deref(), Some("t".repeat(32).as_str()));
    assert_eq!(a.limit, 50);
    let ToolCall::List(a) = accepted(&list("limit", json!(200))) else { panic!() };
    assert_eq!(a.limit, 200);
    let ToolCall::List(a) = accepted(&list("limit", json!(1))) else { panic!() };
    assert_eq!(a.limit, 1);
    // maxLength counts characters, not bytes: 32 two-byte characters are fine.
    assert!(matches!(accepted(&list("template", json!("é".repeat(32)))), ToolCall::List(_)));
    assert_bad(&list("template", json!("é".repeat(33))), "template");

    // describe_connection
    let desc = |v: Value| call("describe_connection", v);
    assert_bad(&desc(json!({})), "template");
    assert_bad(&desc(json!({"template": "t".repeat(33)})), "template");
    assert_bad(&desc(json!({"template": "x", "search": "s".repeat(65)})), "search");
    assert_bad(&desc(json!({"template": "x", "operation": "o".repeat(301)})), "operation");
    assert_bad(&desc(json!({"template": "x", "cursor": "c".repeat(129)})), "cursor");
    assert_bad(&desc(json!({"template": "x", "operation": 7})), "operation");
    assert!(matches!(accepted(&desc(json!({"template": "x", "operation": "o".repeat(300)}))), ToolCall::Describe(_)));

    // fetch
    let fetch = |k: &str, v: Value| call("fetch", with(fetch_ok(), k, v));
    for k in ["connection", "method", "path"] {
        let mut args = fetch_ok();
        args.as_object_mut().unwrap().remove(k);
        assert_bad(&call("fetch", args), k);
    }
    assert_bad(&fetch("connection", json!("c".repeat(141))), "connection");
    assert_bad(&fetch("method", json!("get")), "method");
    assert_bad(&fetch("method", json!("TRACE")), "method");
    assert_bad(&fetch("method", json!("GET ")), "method");
    assert_bad(&fetch("method", json!(1)), "method");
    assert_bad(&fetch("path", json!("")), "path");
    assert_bad(&fetch("path", json!(format!("/{}", "p".repeat(2048)))), "path");
    assert_bad(&fetch("reason", json!("r".repeat(301))), "reason");
    assert_bad(&fetch("max_response_bytes", json!(1023)), "max_response_bytes");
    assert_bad(&fetch("max_response_bytes", json!(1_048_577)), "max_response_bytes");
    assert_bad(&fetch("max_response_bytes", json!(1024.0)), "max_response_bytes");
    assert_bad(&fetch("max_response_bytes", json!("2000")), "max_response_bytes");
    // query: 65 members, 65 array items, nesting, null, wrong type.
    let members: Map<String, Value> = (0..65).map(|i| (format!("k{i}"), json!(i))).collect();
    assert_bad(&fetch("query", Value::Object(members.clone())), "query");
    let mut sixty_four = members;
    sixty_four.remove("k64");
    assert!(matches!(accepted(&fetch("query", Value::Object(sixty_four))), ToolCall::Fetch(_)));
    assert_bad(&fetch("query", json!({"a": (0..65).collect::<Vec<_>>()})), "query.a");
    assert!(matches!(accepted(&fetch("query", json!({"a": (0..64).collect::<Vec<_>>()}))), ToolCall::Fetch(_)));
    assert_bad(&fetch("query", json!({"a": [[1]]})), "query.a");
    assert_bad(&fetch("query", json!({"a": [null]})), "query.a");
    assert_bad(&fetch("query", json!({"a": null})), "query.a");
    assert_bad(&fetch("query", json!({"a": {"b": 1}})), "query.a");
    assert_bad(&fetch("query", json!("a=1")), "query");
    // headers: 9 members, a value of 1 025 bytes, a non-string value.
    let nine: Map<String, Value> = (0..9).map(|i| (format!("X-H{i}"), json!("v"))).collect();
    assert_bad(&fetch("headers", Value::Object(nine)), "headers");
    assert_bad(&fetch("headers", json!({"X-A": "h".repeat(1025)})), "headers.X-A");
    assert_bad(&fetch("headers", json!({"X-A": 1})), "headers.X-A");
    // A header value is counted in bytes, the one exception: 600 two-byte characters are 1 200 bytes.
    assert_bad(&fetch("headers", json!({"X-A": "é".repeat(600)})), "headers.X-A");
    assert_bad(&fetch("headers", json!({"X-A": "é".repeat(513)})), "headers.X-A");
    assert!(matches!(accepted(&fetch("headers", json!({"X-A": "é".repeat(512)}))), ToolCall::Fetch(_)));
    assert_bad(&fetch("headers", json!(["X-A: 1"])), "headers");
    let ToolCall::Fetch(f) = accepted(&fetch("headers", json!({"X-A": "h".repeat(1024)}))) else { panic!() };
    assert_eq!(f.request.headers[0].1.len(), 1024);
    let eight: Map<String, Value> = (0..8).map(|i| (format!("X-H{i}"), json!("v"))).collect();
    assert!(matches!(accepted(&fetch("headers", Value::Object(eight))), ToolCall::Fetch(_)));
    assert_bad(&fetch("body_text", json!(5)), "body_text");
    // arguments that are not an object.
    for bad in [json!([]), json!("x"), json!(null), json!(3)] {
        let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "fetch", "arguments": bad}});
        assert_bad(&msg, "arguments");
    }
}

#[test]
fn fetch_arguments_become_an_agent_request() {
    let args = json!({
        "connection": "loremapi/catalog/stage", "method": "POST", "path": "/api/public/v2/prompts",
        "query": {"limit": 5, "tag": ["a", "b"], "flag": true, "q": "x y"},
        "headers": {"Content-Type": "application/json", "X-Trace": "t1"},
        "body": {"name": "p", "prompt": [1, 2, {"k": null}]},
        "max_response_bytes": 4096, "reason": "Copy the prompt to stage"});
    let ToolCall::Fetch(f) = accepted(&call("fetch", args)) else { panic!() };
    assert_eq!(f.connection, "loremapi/catalog/stage");
    assert_eq!(f.reason.as_deref(), Some("Copy the prompt to stage"));
    let r = &f.request;
    assert_eq!((r.method.as_str(), r.path.as_str()), ("POST", "/api/public/v2/prompts"));
    assert_eq!(Value::Object(r.query.clone().unwrap()), json!({"limit": 5, "tag": ["a", "b"], "flag": true, "q": "x y"}));
    let mut headers = r.headers.clone();
    headers.sort();
    assert_eq!(headers, vec![("Content-Type".to_string(), "application/json".to_string()), ("X-Trace".to_string(), "t1".to_string())]);
    assert_eq!(r.body, Some(json!({"name": "p", "prompt": [1, 2, {"k": null}]})));
    assert_eq!(r.body_text, None);
    assert_eq!(r.max_response_bytes, 4096);

    // Defaults: 262 144, nothing else invented.
    let ToolCall::Fetch(f) = accepted(&call("fetch", fetch_ok())) else { panic!() };
    assert_eq!(f.request.max_response_bytes, 262_144);
    assert_eq!(f.request, ferrum_vault::engine::request::AgentRequest::get("/api/public/v2/prompts"));
    assert_eq!(f.reason, None);
    // Limits at the edge are kept as given.
    let ToolCall::Fetch(f) = accepted(&call("fetch", with(fetch_ok(), "max_response_bytes", json!(1_048_576)))) else { panic!() };
    assert_eq!(f.request.max_response_bytes, 1_048_576);
    let ToolCall::Fetch(f) = accepted(&call("fetch", with(fetch_ok(), "max_response_bytes", json!(1024)))) else { panic!() };
    assert_eq!(f.request.max_response_bytes, 1024);
    // The path is not judged here, whatever it looks like (the engine's 6.2 rule is the grammar).
    let ToolCall::Fetch(f) = accepted(&call("fetch", with(fetch_ok(), "path", json!("https://evil.example/../x?y")))) else { panic!() };
    assert_eq!(f.request.path, "https://evil.example/../x?y");
    // body_text alone.
    let args = with(with(fetch_ok(), "method", json!("PUT")), "body_text", json!("a=1"));
    let ToolCall::Fetch(f) = accepted(&call("fetch", args)) else { panic!() };
    assert_eq!((f.request.body, f.request.body_text.as_deref()), (None, Some("a=1")));
    // All six methods.
    for m in ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"] {
        assert!(matches!(accepted(&call("fetch", with(fetch_ok(), "method", json!(m)))), ToolCall::Fetch(_)));
    }
    // The other two tools.
    let ToolCall::List(l) = accepted(&call("list_connections", json!({"template": "t", "project": "p*", "environment": "e", "query": "q", "limit": 7, "cursor": "c"}))) else { panic!() };
    assert_eq!(
        l,
        ListArgs {
            template: Some("t".into()),
            project: Some("p*".into()),
            environment: Some("e".into()),
            query: Some("q".into()),
            single_only: false, // (new members, never from the agent's arguments)
            headers: Vec::new(), // (as above)
            limit: 7,
            cursor: Some("c".into())
        }
    );
    let ToolCall::Describe(d) = accepted(&call("describe_connection", json!({"template": "t", "operation": "GET /a"}))) else { panic!() };
    assert_eq!(d, DescribeArgs { template: "t".into(), search: None, headers: Vec::new(), single_only: false, operation: Some("GET /a".into()), cursor: None }); // (the new members, never from the agent's arguments)
    // No arguments member at all is the empty object.
    let msg = json!({"jsonrpc": "2.0", "id": "a", "method": "tools/call", "params": {"name": "list_connections"}});
    let Route::Call { id, call } = route(&msg) else { panic!() };
    assert_eq!(id, json!("a"));
    assert_eq!(call, ToolCall::List(ListArgs { limit: 50, ..Default::default() }));
}

#[test]
fn body_and_body_text_together_are_refused() {
    let both = with(with(fetch_ok(), "body", json!({"a": 1})), "body_text", json!("a=1"));
    assert_bad(&call("fetch", both), "body");
    // Even an empty or null body counts as present.
    let both = with(with(fetch_ok(), "body", json!(null)), "body_text", json!(""));
    assert_bad(&call("fetch", both), "body");
}

#[test]
fn unknown_tools_and_methods_are_errors() {
    for tool in ["propose_plan", "plan_status", "retry_plan", "rollback_plan", "", "Fetch", "fetch ", "x".repeat(1000).as_str()] {
        let (code, message) = refused(&call(tool, json!({})));
        assert_eq!(code, "bad_request");
        assert!(message.contains("not a tool"), "{message}");
        assert!(message.len() < 100);
    }
    for m in ["resources/list", "prompts/list", "completion/complete", "tools/list/", "Initialize", "", "notifications/initialized"] {
        let v = reply(route(&rpc(m, json!({}))));
        assert_eq!(v["error"]["code"], json!(-32601), "{m}");
        assert_eq!(v["id"], json!(9));
        assert!(v.get("result").is_none());
    }
    // A tool call without a usable name or params is a protocol error, not a call.
    for params in [json!({}), json!({"name": 5}), json!([]), json!(null), json!("fetch")] {
        let v = reply(route(&rpc("tools/call", params)));
        assert_eq!(v["error"]["code"], json!(-32602));
    }
    // A request method sent as a notification (no id) never runs.
    for m in ["tools/call", "initialize", "tools/list", "ping", "x"] {
        let msg = json!({"jsonrpc": "2.0", "method": m, "params": {"name": "fetch", "arguments": fetch_ok()}});
        assert_eq!(route(&msg), Route::Ignore, "{m}");
    }
    // Not JSON-RPC 2.0 requests: -32600 with a usable id, Ignore without one.
    let v = reply(route(&json!({"id": 3, "method": "ping"})));
    assert_eq!((v["error"]["code"].clone(), v["id"].clone()), (json!(-32600), json!(3)));
    let v = reply(route(&json!({"jsonrpc": "1.0", "id": "s", "method": "ping"})));
    assert_eq!((v["error"]["code"].clone(), v["id"].clone()), (json!(-32600), json!("s")));
    let v = reply(route(&json!({"jsonrpc": "2.0", "id": 4, "method": 5})));
    assert_eq!(v["error"]["code"], json!(-32600));
    let v = reply(route(&json!({"jsonrpc": "2.0", "id": 4})));
    assert_eq!(v["error"]["code"], json!(-32600));
    for bad in [
        json!({"jsonrpc": "2.0", "id": null, "method": "ping"}),
        json!({"jsonrpc": "2.0", "id": [1], "method": "ping"}),
        json!({"jsonrpc": "2.0", "id": {"a": 1}, "method": "tools/call", "params": {"name": "fetch", "arguments": fetch_ok()}}),
        json!({"jsonrpc": "2.0", "id": true, "method": "tools/call", "params": {"name": "fetch", "arguments": fetch_ok()}}),
        json!({"jsonrpc": "1.0", "method": "ping"}),
        json!({"method": "ping"}),
        json!([]),
        json!([{"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "fetch", "arguments": fetch_ok()}}]),
        json!("tools/call"),
        json!(7),
        json!(null),
        json!({}),
    ] {
        assert_eq!(route(&bad), Route::Ignore, "{bad}");
    }
    // A response from the agent is ignored, whatever it says.
    for resp in [
        json!({"jsonrpc": "2.0", "id": 1, "result": {}}),
        json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -1, "message": "no"}}),
        json!({"id": "x", "result": null}),
    ] {
        assert_eq!(route(&resp), Route::Ignore);
    }
    // String ids and integer ids are answered under the same id.
    let Route::Call { id, .. } = route(&json!({"jsonrpc": "2.0", "id": "r-1", "method": "tools/call", "params": {"name": "fetch", "arguments": fetch_ok()}})) else { panic!() };
    assert_eq!(id, json!("r-1"));
    for ok in [json!(0), json!(-7), json!(i64::MIN), json!(i64::MAX), json!(u64::MAX), json!("a".repeat(128)), json!("é".repeat(64)), json!("")] {
        let msg = json!({"jsonrpc": "2.0", "id": ok, "method": "ping"});
        assert_eq!(reply(route(&msg))["id"], msg["id"]);
    }
}

#[test]
fn ids_that_cannot_be_answered_are_ignored() {
    // A string id over 128 bytes, a fractional or exponent number, a number outside i64/u64:
    // like null and containers, the message is ignored, never run, never echoed.
    let texts = [
        format!(r#"{{"jsonrpc":"2.0","id":"{}","method":"ping"}}"#, "a".repeat(129)),
        format!(r#"{{"jsonrpc":"2.0","id":"{}","method":"ping"}}"#, "é".repeat(65)),
        r#"{"jsonrpc":"2.0","id":1.5,"method":"ping"}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":1e3,"method":"ping"}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":2.0,"method":"ping"}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":18446744073709551616,"method":"ping"}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":-9223372036854775809,"method":"ping"}"#.to_string(),
        format!(r#"{{"jsonrpc":"2.0","id":"{}","method":"tools/call","params":{{"name":"fetch","arguments":{{"connection":"a/b/c","method":"GET","path":"/x"}}}}}}"#, "i".repeat(5000)),
        format!(r#"{{"jsonrpc":"2.0","id":"{}","method":"nope"}}"#, "i".repeat(5000)),
        format!(r#"{{"jsonrpc":"1.0","id":"{}","method":"ping"}}"#, "i".repeat(5000)),
    ];
    for t in texts {
        let msg: Value = serde_json::from_str(&t).unwrap();
        assert_eq!(route(&msg), Route::Ignore, "{}", &t[..t.len().min(80)]);
    }
    // The too-large reply never echoes a large id: with a 128-byte id it echoes at most that.
    let big_text = "a".repeat(MAX_MESSAGE_BYTES);
    let msg = json!({"jsonrpc": "2.0", "id": "i".repeat(5000), "method": "x", "params": big_text});
    assert_eq!(route(&msg), Route::Ignore);
    let msg = json!({"jsonrpc": "2.0", "id": "i".repeat(128), "method": "x", "params": big_text});
    let v = reply(route(&msg));
    assert!(v.to_string().len() < 400, "{}", v.to_string().len());
    // The same for the depth refusal.
    let msg = json!({"jsonrpc": "2.0", "id": "i".repeat(5000), "method": "x", "params": nested(MAX_DEPTH + 1)});
    assert_eq!(route(&msg), Route::Ignore);
}

#[test]
fn notifications_are_classified() {
    let n = |m: &str, p: Value| route(&json!({"jsonrpc": "2.0", "method": m, "params": p}));
    assert_eq!(n("notifications/cancelled", json!({"requestId": 7})), Route::Notification(Notice::Cancelled { request_id: json!(7) }));
    assert_eq!(
        n("notifications/cancelled", json!({"requestId": "abc", "reason": "x"})),
        Route::Notification(Notice::Cancelled { request_id: json!("abc") })
    );
    // No usable request id: nothing to cancel.
    assert_eq!(n("notifications/cancelled", json!({})), Route::Notification(Notice::Other));
    assert_eq!(n("notifications/cancelled", json!({"requestId": {"a": 1}})), Route::Notification(Notice::Other));
    assert_eq!(n("notifications/cancelled", json!(null)), Route::Notification(Notice::Other));
    assert_eq!(n("notifications/initialized", json!({})), Route::Notification(Notice::Initialized));
    assert_eq!(n("notifications/roots/list_changed", json!({})), Route::Notification(Notice::Other));
    assert_eq!(n("notifications/progress", json!({})), Route::Notification(Notice::Other));
    // Without params at all.
    assert_eq!(route(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"})), Route::Notification(Notice::Initialized));
}

fn nested(depth: usize) -> Value {
    let mut v = json!(1);
    for _ in 0..depth {
        v = json!([v]);
    }
    v
}

#[test]
fn oversized_and_deep_messages_are_refused() {
    // Exactly 2 MiB of compact JSON is fine to route (unknown method here); one byte more is not.
    let base = json!({"jsonrpc": "2.0", "id": 5, "method": "x", "params": {"p": ""}});
    let overhead = serde_json::to_string(&base).unwrap().len();
    let fill = |n: usize| json!({"jsonrpc": "2.0", "id": 5, "method": "x", "params": {"p": "a".repeat(n)}});
    assert_eq!(serde_json::to_string(&fill(MAX_MESSAGE_BYTES - overhead)).unwrap().len(), MAX_MESSAGE_BYTES);
    let v = reply(route(&fill(MAX_MESSAGE_BYTES - overhead)));
    assert_eq!(v["error"]["code"], json!(-32601));
    let v = reply(route(&fill(MAX_MESSAGE_BYTES - overhead + 1)));
    assert_eq!(v["error"]["code"], json!(-32600));
    assert!(v["error"]["message"].as_str().unwrap().contains("too large"));
    assert_eq!(v["id"], json!(5));
    // Too large wins over everything else: a valid call with a huge argument is never a call.
    let big = json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "fetch", "arguments": with(fetch_ok(), "body_text", json!("a".repeat(MAX_MESSAGE_BYTES)))}});
    assert!(reply(route(&big))["error"]["message"].as_str().unwrap().contains("too large"));
    // Without a usable id it is ignored.
    let big = json!({"jsonrpc": "2.0", "method": "x", "params": "a".repeat(MAX_MESSAGE_BYTES + 1)});
    assert_eq!(route(&big), Route::Ignore);

    // Depth: 64 containers are accepted, 65 are refused.
    let at = |d: usize| json!({"jsonrpc": "2.0", "id": 6, "method": "x", "params": nested(d - 1)});
    assert_eq!(reply(route(&at(MAX_DEPTH)))["error"]["code"], json!(-32601));
    let v = reply(route(&at(MAX_DEPTH + 1)));
    assert_eq!(v["error"]["code"], json!(-32600));
    assert!(v["error"]["message"].as_str().unwrap().contains("too deep"));
    // Objects count too, and a deep value in a tool argument never becomes a call.
    let mut o = json!(1);
    for _ in 0..70 {
        o = json!({"k": o});
    }
    let deep = json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "fetch", "arguments": with(fetch_ok(), "body", o)}});
    assert!(reply(route(&deep))["error"]["message"].as_str().unwrap().contains("too deep"));
    // 64 levels inside a body is legal to carry: it is the agent's JSON value.
    let ok = json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "fetch", "arguments": with(fetch_ok(), "body", nested(MAX_DEPTH - 4))}});
    assert!(matches!(route(&ok), Route::Call { .. }));
    // Objects count exactly as arrays do: 64 nested objects are accepted, 65 refused.
    let obj = |d: usize| {
        let mut v = json!(1);
        for _ in 0..d {
            v = json!({"k": v});
        }
        json!({"jsonrpc": "2.0", "id": 6, "method": "x", "params": v})
    };
    assert_eq!(reply(route(&obj(MAX_DEPTH - 1)))["error"]["code"], json!(-32601));
    assert!(reply(route(&obj(MAX_DEPTH)))["error"]["message"].as_str().unwrap().contains("too deep"));
    // Mixed object / array nesting, starting with either, at the same boundary.
    let mixed = |d: usize, object_first: bool| {
        let mut v = json!(1);
        for i in 0..d {
            v = if (i % 2 == 0) == object_first { json!({"k": v}) } else { json!([v]) };
        }
        json!({"jsonrpc": "2.0", "id": 6, "method": "x", "params": v})
    };
    for first in [true, false] {
        assert_eq!(reply(route(&mixed(MAX_DEPTH - 1, first)))["error"]["code"], json!(-32601));
        assert!(reply(route(&mixed(MAX_DEPTH, first)))["error"]["message"].as_str().unwrap().contains("too deep"));
    }
    // A wide array of containers is not deep.
    let wide = json!({"jsonrpc": "2.0", "id": 6, "method": "x", "params": (0..5000).map(|_| json!([[]])).collect::<Vec<_>>()});
    assert_eq!(reply(route(&wide))["error"]["code"], json!(-32601));

    // A 10 000-member object: refused by the schema rule (unknown member), no panic.
    let members: Map<String, Value> = (0..10_000).map(|i| (format!("m{i}"), json!(i))).collect();
    let msg = call("fetch", Value::Object(members.clone()));
    assert_bad(&msg, "m");
    // ... and as the query of a valid call: refused by the 64-member bound.
    assert_bad(&call("fetch", with(fetch_ok(), "query", Value::Object(members))), "query");
}

// ---------------------------------------------------------------- the fuzz test

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn random_value(r: &mut Rng, depth: usize) -> Value {
    match r.below(if depth > 2 { 7 } else { 9 }) {
        0 => Value::Null,
        1 => json!(r.next().is_multiple_of(3)),
        2 => json!((r.next() % 3000) as i64 - 500),
        3 => json!((r.next() % 100_000) as f64 / 8.0),
        4 => json!(u64::MAX - r.next() % 4),
        5 => json!(["", "GET", "x", "é", "a\nb", "POST", "/p"][r.below(7)]),
        6 => {
            let unit = if r.below(3) == 0 { "é" } else { "h" };
            json!(unit.repeat([1, 31, 32, 33, 64, 65, 128, 129, 300, 301, 512, 513, 600, 1024, 1025, 2048, 2049, 3000][r.below(18)]))
        }
        7 => Value::Array((0..r.below(70)).map(|_| random_value(r, depth + 1)).collect()),
        _ => Value::Object((0..r.below(70)).map(|i| (format!("k{i}"), random_value(r, depth + 1))).collect()),
    }
}

fn mutate(v: &mut Value, r: &mut Rng) {
    match v {
        Value::Object(o) if !o.is_empty() => match r.below(5) {
            0 => {
                let k = o.keys().nth(r.below(o.len())).unwrap().clone();
                o.remove(&k);
            }
            1 => {
                let key = ["extra", "limit", "body", "body_text", "headers", "query", "method", "template", "max_response_bytes", "reason", "path", "connection", "cursor", "search", "operation", "project"][r.below(16)];
                o.insert(key.to_string(), random_value(r, 1));
            }
            2 => {
                let k = o.keys().nth(r.below(o.len())).unwrap().clone();
                o.insert(k, random_value(r, 1));
            }
            _ => {
                let k = o.keys().nth(r.below(o.len())).unwrap().clone();
                mutate(o.get_mut(&k).unwrap(), r);
            }
        },
        Value::Array(a) if !a.is_empty() => {
            let i = r.below(a.len());
            mutate(&mut a[i], r);
        }
        other => *other = random_value(r, 1),
    }
}

// An independent validator: a small JSON Schema interpreter driven by the fixture's own
// schemas (not by the code under test), plus the two rules 8 states outside the schema.
fn is_integer(v: &Value) -> bool {
    v.as_i64().is_some() || v.as_u64().is_some()
}

fn type_ok(t: &Value, v: &Value) -> bool {
    let one = |t: &str| match t {
        "string" => v.is_string(),
        "number" => v.is_number(),
        "integer" => is_integer(v),
        "boolean" => v.is_boolean(),
        "object" => v.is_object(),
        "array" => v.is_array(),
        _ => false,
    };
    match t {
        Value::String(s) => one(s),
        Value::Array(a) => a.iter().any(|s| one(s.as_str().unwrap())),
        _ => true,
    }
}

fn u(s: &Value, k: &str) -> Option<u64> {
    s.get(k).and_then(Value::as_u64)
}

fn int_value(v: &Value) -> Option<i128> {
    v.as_i64().map(i128::from).or_else(|| v.as_u64().map(i128::from))
}

fn schema_ok(s: &Value, v: &Value) -> bool {
    let chars = v.as_str().map(|x| x.chars().count() as u64);
    let alternatives_ok = s.get("anyOf").is_none_or(|any| any.as_array().unwrap().iter().any(|alt| schema_ok(alt, v)));
    let basics = s.get("type").is_none_or(|t| type_ok(t, v))
        && s.get("enum").is_none_or(|e| e.as_array().unwrap().contains(v))
        && chars.zip(u(s, "maxLength")).is_none_or(|(n, m)| n <= m)
        && chars.zip(u(s, "minLength")).is_none_or(|(n, m)| n >= m)
        && int_value(v).zip(s.get("minimum").and_then(Value::as_i64)).is_none_or(|(n, m)| n >= i128::from(m))
        && int_value(v).zip(s.get("maximum").and_then(Value::as_i64)).is_none_or(|(n, m)| n <= i128::from(m))
        && v.as_array().zip(u(s, "maxItems")).is_none_or(|(a, m)| a.len() as u64 <= m)
        && v.as_array().zip(s.get("items")).is_none_or(|(a, it)| a.iter().all(|i| schema_ok(it, i)))
        && alternatives_ok;
    if !basics {
        return false;
    }
    let Some(o) = v.as_object() else { return true };
    if u(s, "maxProperties").is_some_and(|m| o.len() as u64 > m) {
        return false;
    }
    if !s.get("required").is_none_or(|req| req.as_array().unwrap().iter().all(|k| o.contains_key(k.as_str().unwrap()))) {
        return false;
    }
    let props = s.get("properties").and_then(Value::as_object);
    o.iter().all(|(k, val)| match props.and_then(|p| p.get(k)) {
        Some(ps) => schema_ok(ps, val),
        None => match s.get("additionalProperties") {
            Some(Value::Bool(false)) => false,
            Some(ap @ Value::Object(_)) => schema_ok(ap, val),
            _ => true,
        },
    })
}

/// Would the spec accept this whole message as a call of one of the three tools?
fn oracle(tools: &Value, msg: &Value) -> bool {
    let Some(m) = msg.as_object() else { return false };
    if m.get("jsonrpc") != Some(&json!("2.0")) || m.get("method") != Some(&json!("tools/call")) {
        return false;
    }
    match m.get("id") {
        Some(Value::String(s)) if s.len() <= 128 => {}
        Some(Value::Number(n)) if n.is_i64() || n.is_u64() => {}
        _ => return false,
    }
    let Some(p) = m.get("params").and_then(Value::as_object) else { return false };
    let Some(name) = p.get("name").and_then(Value::as_str) else { return false };
    let empty = json!({});
    let args = p.get("arguments").unwrap_or(&empty);
    let Some(tool) = tools["tools"].as_array().unwrap().iter().find(|t| t["name"] == json!(name)) else { return false };
    if !args.is_object() || !schema_ok(&tool["inputSchema"], args) {
        return false;
    }
    if name == "fetch" && args.get("body").is_some() && args.get("body_text").is_some() {
        return false;
    }
    // The one exception to "maxLength counts characters": a header value is counted in bytes.
    let long_header = args.get("headers").and_then(Value::as_object).is_some_and(|h| h.values().any(|v| v.as_str().is_some_and(|x| x.len() > 1024)));
    !long_header
}

#[test]
fn fuzzed_messages_never_panic_and_never_call() {
    let tools: Value = serde_json::from_str(include_str!("fixtures/hub-tools.json")).unwrap();
    let bases = [
        call("fetch", json!({"connection": "a/b/c", "method": "POST", "path": "/x", "query": {"a": 1, "b": ["x", "y"]}, "headers": {"X-A": "1"}, "body": {"k": [1, 2]}, "max_response_bytes": 2048, "reason": "r"})),
        call("fetch", json!({"connection": "a/b/c", "method": "PUT", "path": "/x", "body_text": "t"})),
        call("list_connections", json!({"template": "t", "project": "p*", "environment": "e", "query": "q", "limit": 10, "cursor": "c"})),
        call("describe_connection", json!({"template": "t", "search": "s", "operation": "GET /a", "cursor": "c"})),
        // (the fourth tool is fuzzed too)
        call("propose_connection", json!({"name": "zq7canary", "address": "https://api.example.com/public/v1", "sent_as": "header", "header_name": "api-key", "version_headers": {"api-version": "2024-02-01"}, "example": {"method": "GET", "path": "/runs", "query_names": ["limit"]}})),
    ];
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let (mut calls, mut refusals) = (0, 0);
    let mut proposals = 0;
    for i in 0..20_000 {
        let mut msg = bases[i % bases.len()].clone();
        for _ in 0..1 + rng.below(3) {
            match rng.below(8) {
                0 => msg["id"] = random_value(&mut rng, 1),
                1 => msg["params"]["name"] = json!(["fetch", "list_connections", "describe_connection", "propose_plan", "", "x", "propose_connection"][rng.below(7)]), // (and the fourth tool's name)
                2 => {
                    msg.as_object_mut().unwrap().remove(["id", "jsonrpc", "method", "params"][rng.below(4)]);
                }
                3 => msg["method"] = json!(["tools/call", "tools/list", "ping", "initialize", "notifications/cancelled", "zz"][rng.below(6)]),
                _ => mutate(&mut msg["params"]["arguments"], &mut rng),
            }
        }
        let routed = route(&msg); // must not panic
        // (a proposal is a call whenever its envelope is one, its refusal
        // inside it; was `oracle(&tools, &msg)` for every message)
        let proposal = msg.pointer("/params/name") == Some(&json!("propose_connection"));
        let expected = if proposal { propose_envelope(&msg) } else { oracle(&tools, &msg) };
        match &routed {
            Route::Call { id, call } => {
                if let ToolCall::Propose(p) = call {
                    // a taken proposal always meets the published schema; nothing of it is in
                    // any Debug output, taken or refused
                    assert!(p.is_err() || oracle(&tools, &msg), "a proposal was taken that the schema refuses: {msg}");
                    assert!(!format!("{routed:?}").contains("zq7canary"), "a proposal's text in its route");
                    proposals += 1;
                }
                assert!(expected, "a call was routed that the schema refuses: {msg}");
                assert_eq!(Some(id), msg.get("id"));
                calls += 1;
            }
            _ => {
                assert!(!expected, "a call the schema accepts was not routed ({routed:?}): {msg}");
                refusals += 1;
            }
        }
        if let Route::Reply(v) = &routed {
            assert_eq!(v["jsonrpc"], json!("2.0"));
            assert!(v.get("result").is_some() ^ v.get("error").is_some());
            assert_eq!(Some(&v["id"]), msg.get("id"));
        }
    }
    assert!(calls > 1000 && refusals > 5000, "the fuzz should hit both sides: {calls} calls, {refusals} others");
    assert!(proposals > 1000, "the fuzz should reach the fourth tool: {proposals} proposals");
}

/// The envelope of a `tools/call` as [`oracle`] reads it, with arguments that are absent or an
/// object: what makes a `propose_connection` message a call (its members are judged inside it,
/// by `propose::check`, and a refusal is a call holding the refusal).
fn propose_envelope(msg: &Value) -> bool {
    let Some(m) = msg.as_object() else { return false };
    if m.get("jsonrpc") != Some(&json!("2.0")) || m.get("method") != Some(&json!("tools/call")) {
        return false;
    }
    match m.get("id") {
        Some(Value::String(s)) if s.len() <= 128 => {}
        Some(Value::Number(n)) if n.is_i64() || n.is_u64() => {}
        _ => return false,
    }
    let Some(p) = m.get("params").and_then(Value::as_object) else { return false };
    p.get("name").and_then(Value::as_str).is_some() && p.get("arguments").is_none_or(Value::is_object)
}

#[test]
fn results_are_one_compact_text_item() {
    let id = json!("abc");
    let body = json!({"status": 200, "body": "{\"a\": 1}", "list": [1, 2]});
    let v = tool_result(&id, &body);
    assert_eq!(v["jsonrpc"], json!("2.0"));
    assert_eq!(v["id"], id);
    assert!(v.get("error").is_none());
    let content = v["result"]["content"].as_array().unwrap();
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["type"], json!("text"));
    let text = content[0]["text"].as_str().unwrap();
    assert_eq!(text, r#"{"body":"{\"a\": 1}","list":[1,2],"status":200}"#);
    assert_eq!(serde_json::from_str::<Value>(text).unwrap(), body);
    assert!(v["result"].get("isError").is_none());
    assert_eq!(v["result"].as_object().unwrap().len(), 1);

    let e = tool_error(&json!(7), "denied", "the user said no");
    assert_eq!(e["id"], json!(7));
    assert_eq!(e["result"]["isError"], json!(true));
    let content = e["result"]["content"].as_array().unwrap();
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["type"], json!("text"));
    assert_eq!(content[0]["text"], json!(r#"{"error":{"code":"denied","message":"the user said no"}}"#));
    assert!(e.get("error").is_none());
}

/// The repository's design document for the Vault, when the tree has one (a copy of the source
/// tree without its `docs` folder does not). The checks of what the code serves never depend on it.
fn vault_document() -> Option<String> {
    std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/VAULT.md")).ok()
}

/// The schemas served are the ones in the design document, read from the document itself (not
/// only from the fixture copy), when the document exists. The one difference the document states:
/// the `fetch` description's last sentence names `propose_plan`, which is not served yet. What the
/// code serves is checked either way: the four tools, each with a closed input schema, and the
/// `fetch` description without the sentence about `propose_plan`.
#[test]
fn tools_list_is_the_document_verbatim() {
    let served = tools_list();
    let tools = served["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, TOOLS);
    for t in tools {
        assert_eq!(t["inputSchema"]["additionalProperties"], json!(false), "{t}");
    }
    let served_fetch = tools.iter().find(|t| t["name"] == "fetch").unwrap();
    assert!(!served_fetch["description"].as_str().unwrap().contains("propose_plan"), "{served_fetch}");
    // the served list is the fixture's, whether or not the document is there
    let fixture: Value = serde_json::from_str(include_str!("fixtures/hub-tools.json")).unwrap();
    assert_eq!(served, fixture);

    let Some(doc) = vault_document() else { return };
    let block = |heading: &str| -> Value {
        let at = doc.find(heading).unwrap_or_else(|| panic!("{heading} not in docs/VAULT.md"));
        let rest = &doc[at..];
        let start = rest.find("```json\n").unwrap_or_else(|| panic!("no json block under {heading}")) + "```json\n".len();
        let end = rest[start..].find("```").unwrap();
        serde_json::from_str(&rest[start..start + end]).unwrap_or_else(|e| panic!("the block under {heading} is no JSON: {e}"))
    };
    let mut fetch = block("### 8.3 `fetch`");
    let d = fetch["description"].as_str().unwrap().to_string();
    let c6 = " For several related changes use propose_plan instead.";
    assert!(d.ends_with(c6), "{d}");
    fetch["description"] = json!(d.trim_end_matches(c6));
    let documented = json!({"tools": [block("### 8.1 `list_connections`"), block("### 8.2 `describe_connection`"), fetch, block("##### The tool `propose_connection`")]}); // (a fourth block, read under "##### The tool `propose_connection`")
    assert_eq!(served, documented);
}


// ---------------------------------------------------------------- Propose key

/// A typical proposal: a header key with one version header
/// and an example.
fn proposal() -> Value {
    json!({
        "name": "staging-api",
        "address": "https://api.example.com/public/v1",
        "sent_as": "header",
        "header_name": "api-key",
        "version_headers": {"api-version": "2024-02-01"},
        "example": {"method": "GET", "path": "/runs", "query_names": ["changed_since", "limit"]}
    })
}

#[test]
fn the_instructions_gain_the_propose_sentence_and_keep_their_first_bytes() {
    let served = initialize_result(None)["instructions"].as_str().unwrap().to_string();
    assert!(served.starts_with(INSTRUCTIONS), "{served}");
    assert_eq!(served, format!("{INSTRUCTIONS} {INSTRUCTIONS_PROPOSE}"));
    // the first bytes are still the instructions without the `propose_plan` sentence
    assert_eq!(INSTRUCTIONS, include_str!("fixtures/hub-instructions.txt"));
    // word for word from the document
    assert_eq!(
        INSTRUCTIONS_PROPOSE,
        "To set up a connection the user does not have yet, call `propose_connection` with its name, its address and how the key is sent, never with the key: the user checks it and types the key in Ferrum, and you are not told what they did."
    );
    if let Some(doc) = vault_document() {
        assert!(doc.replace('\n', " ").contains(INSTRUCTIONS_PROPOSE), "the sentence is the document's");
    }
    // every version is answered with the same instructions
    for v in PROTOCOL_VERSIONS {
        assert_eq!(initialize_result(Some(v))["instructions"], json!(served));
    }
    assert_eq!(TOOLS, ["list_connections", "describe_connection", "fetch", "propose_connection"]);
}

#[test]
fn a_proposal_becomes_a_checked_call() {
    let args = proposal();
    let got = accepted(&call("propose_connection", args.clone()));
    let expected = ferrum_vault::propose::check(args.as_object().unwrap()).expect("the fixture is checked");
    match got {
        ToolCall::Propose(Ok(c)) => {
            assert_eq!(*c, expected);
            assert_eq!(c.name(), "staging-api");
            assert_eq!(c.host(), "api.example.com");
            assert_eq!(c.base_url(), "https://api.example.com/public/v1");
        }
        other => panic!("a checked proposal: {other:?}"),
    }
    // the id is kept as for any call
    match route(&call("propose_connection", proposal())) {
        Route::Call { id, .. } => assert_eq!(id, json!(1)),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_refused_proposal_is_a_call_with_its_refusal_and_none_of_its_text() {
    let needles = ["needlehost", "Needle Name", "needlepath", "needleheader", "needlemember", "needleversion"];
    let refused_args = [
        with(proposal(), "name", json!("Needle Name")),
        with(proposal(), "address", json!("https://user@needlehost.example.com/x")),
        with(proposal(), "needlemember", json!("x")),
        with(proposal(), "header_name", json!("needleheader needleheader")),
        with(proposal(), "version_headers", json!({"needleversion": "free text"})),
        with(proposal(), "example", json!({"method": "GET", "path": "needlepath"})),
        with(proposal(), "address", json!("https://127.0.0.1/needlepath")),
        with(proposal(), "sent_as", json!("needlemember")),
    ];
    for args in refused_args {
        let r = route(&call("propose_connection", args.clone()));
        let Route::Call { call: ToolCall::Propose(Err(why)), .. } = &r else { panic!("a refused proposal is a call with its refusal: {r:?} for {args}") };
        assert!(!why.sentence().is_empty());
        let shown = format!("{r:?} {why} {}", why.sentence());
        for n in needles {
            assert!(!shown.contains(n), "{n} in {shown}");
        }
    }
    // an accepted one prints none of its facts either
    let shown = format!("{:?}", route(&call("propose_connection", proposal())));
    for fact in ["staging-api", "api.example.com", "api-key", "2024-02-01", "changed_since"] {
        assert!(!shown.contains(fact), "{fact} in {shown}");
    }
}

#[test]
fn proposal_arguments_that_are_no_object_are_refused() {
    for args in [json!([]), json!("staging-api"), json!(5), json!(null), json!(true)] {
        let (code, message) = refused(&call("propose_connection", args.clone()));
        assert_eq!(code, "bad_request", "{args}");
        assert_eq!(message, "arguments: must be an object", "{args}");
    }
    // no arguments at all: an empty proposal, refused by the check (never a reply with text)
    let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "propose_connection"}});
    assert!(matches!(accepted(&msg), ToolCall::Propose(Err(_))));
    // the tool's name is exact
    for name in ["Propose_connection", "propose_connection ", "propose", "propose_connections"] {
        let (_, message) = refused(&call(name, proposal()));
        assert!(message.contains("not a tool"), "{name}: {message}");
    }
}
