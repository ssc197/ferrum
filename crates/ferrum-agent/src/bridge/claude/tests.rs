//! State-machine tests: every ACP ↔ Claude Code mapping, the deny-by-default rules, the
//! process-per-session handling, robustness, and a property test.

use super::*;

mod ask_tests;
mod effort_tests;
mod subagent_tests;

const SID_ARG: &str = "--session-id";

fn cfg() -> ClaudeConfig {
    let f = CliFeatures { ask_mode_value: "manual".into(), detected: true, ..Default::default() };
    ClaudeConfig::new("/opt/bin/claude".into(), f, 42)
}

fn values(out: &[ClaudeOut]) -> Vec<Value> {
    out.iter().filter_map(|o| if let ClaudeOut::ToClient(v) = o { Some(v.clone()) } else { None }).collect()
}

fn lines(out: &[ClaudeOut]) -> Vec<(ChildId, Value)> {
    out.iter()
        .filter_map(|o| if let ClaudeOut::ToChild { child, line } = o { Some((*child, serde_json::from_str(line).unwrap())) } else { None })
        .collect()
}

fn spawns(out: &[ClaudeOut]) -> Vec<(ChildId, LaunchSpec)> {
    out.iter().filter_map(|o| if let ClaudeOut::Spawn { child, spec } = o { Some((*child, spec.clone())) } else { None }).collect()
}

fn updates(out: &[ClaudeOut]) -> Vec<Value> {
    values(out).into_iter().filter(|v| v["method"] == "session/update").map(|v| v["params"]["update"].clone()).collect()
}

fn response(out: &[ClaudeOut], id: i64) -> Value {
    values(out).into_iter().find(|v| v["id"] == json!(id) && v.get("method").is_none()).unwrap_or_else(|| panic!("no response {id} in {out:?}"))
}

fn args(spec: &LaunchSpec) -> Vec<String> {
    spec.args.iter().map(|a| a.to_string_lossy().into_owned()).collect()
}

struct T {
    b: ClaudeBridge,
    sid: String,
    child: ChildId,
    next: i64,
}

impl T {
    fn client(&mut self, v: Value) -> Vec<ClaudeOut> {
        self.b.on_client(v)
    }
    fn req(&mut self, method: &str, params: Value) -> (i64, Vec<ClaudeOut>) {
        self.next += 1;
        let id = self.next;
        (id, self.b.on_client(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})))
    }
    fn cli(&mut self, v: Value) -> Vec<ClaudeOut> {
        let c = self.child;
        self.b.on_child_line(c, &v.to_string())
    }
    fn prompt(&mut self, text: &str) -> (i64, Vec<ClaudeOut>) {
        let sid = self.sid.clone();
        self.req("session/prompt", json!({"sessionId": sid, "prompt": [{"type":"text","text":text}]}))
    }
}

const MODELS: &str = r#"[{"value":"default","displayName":"Default (recommended)"},{"value":"haiku","displayName":"Haiku"}]"#;

/// initialize + session/new + the CLI's initialize answer.
fn ready_with(cfg: ClaudeConfig) -> (T, Vec<ClaudeOut>) {
    ready_in(cfg, "/w")
}

/// [`ready_with`] in the folder `cwd`.
fn ready_in(cfg: ClaudeConfig, cwd: &str) -> (T, Vec<ClaudeOut>) {
    let mut b = ClaudeBridge::new(cfg);
    let init = b.on_client(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}));
    assert_eq!(response(&init, 1)["result"]["protocolVersion"], 1);
    let out = b.on_client(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":cwd,"mcpServers":[]}}));
    assert!(values(&out).is_empty(), "session/new waits for the CLI: {out:?}");
    let (child, spec) = spawns(&out).pop().unwrap();
    let a = args(&spec);
    let sid = a[a.iter().position(|x| x == SID_ARG).unwrap() + 1].clone();
    let init_ctl = lines(&out).pop().unwrap().1;
    assert_eq!(init_ctl["type"], "control_request");
    assert_eq!(init_ctl["request"]["subtype"], "initialize");
    let rid = init_ctl["request_id"].as_str().unwrap().to_string();
    let models: Value = serde_json::from_str(MODELS).unwrap();
    let resp = json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{
        "models": models, "commands":[{"name":"compact"}], "account":{"email":"someone@example.com","organization":"Org"}, "pid": 7}}});
    let out = b.on_child_line(child, &resp.to_string());
    (T { b, sid, child, next: 10 }, out)
}

fn ready() -> T {
    ready_with(cfg()).0
}

#[test]
fn initialize_and_session_new() {
    let mut b = ClaudeBridge::new(cfg());
    let out = b.on_client(json!({"jsonrpc":"2.0","id":5,"method":"session/new","params":{"cwd":"/w"}}));
    assert_eq!(response(&out, 5)["error"]["code"], code::INVALID_REQUEST, "initialize first");
    let out = b.on_client(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}));
    let r = &response(&out, 1)["result"];
    assert_eq!(r["agentCapabilities"]["promptCapabilities"]["embeddedContext"], true);
    assert!(r["agentCapabilities"]["sessionCapabilities"]["systemPrompt"].is_object());
    assert_eq!(r["authMethods"], json!([]));
    let out = b.on_client(json!({"jsonrpc":"2.0","id":3,"method":"session/new","params":{"cwd":"relative"}}));
    assert_eq!(response(&out, 3)["error"]["code"], code::INVALID_PARAMS);

    let (t, out) = ready_with(cfg());
    let r = &response(&out, 2)["result"];
    assert_eq!(r["sessionId"], json!(t.sid));
    assert_eq!(r["modes"]["currentModeId"], "default");
    let modes: Vec<&str> = r["modes"]["availableModes"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert_eq!(modes, ["default", "acceptEdits", "plan"]);
    let names: Vec<&str> = r["modes"]["availableModes"].as_array().unwrap().iter().map(|m| m["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Manual", "Auto-edit", "Plan"]);
    assert_eq!(r["configOptions"][0]["id"], "model");
    assert_eq!(r["configOptions"][0]["options"][1]["value"], "haiku");
    let all = serde_json::to_string(&values(&out)).unwrap();
    assert!(!all.contains("someone@example.com") && !all.contains("\"Org\"") && !all.contains("account"), "account data never forwarded: {all}");
    assert!(updates(&out).iter().any(|u| u["sessionUpdate"] == "available_commands_update"));
    // the ids are valid v4 UUIDs and differ per session
    assert_eq!(t.sid.len(), 36);
    assert_eq!(&t.sid[14..15], "4");
}

#[test]
fn launch_arguments_of_a_session() {
    let mut b = ClaudeBridge::new(cfg());
    b.on_client(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}));
    let out = b.on_client(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{
        "cwd":"/w","additionalDirectories":["/x"],"systemPrompt":{"mode":"append","content":[{"type":"text","text":"never use tools"}]}}}));
    let (_, spec) = spawns(&out).pop().unwrap();
    assert_eq!(spec.program, PathBuf::from("/opt/bin/claude"));
    assert_eq!(spec.cwd.as_deref(), Some(std::path::Path::new("/w")));
    assert!(spec.env.is_empty());
    let a = args(&spec).join(" ");
    for want in [
        "-p --output-format stream-json --input-format stream-json --verbose --permission-prompt-tool stdio",
        "--include-partial-messages",
        "--permission-mode manual",
        "--setting-sources user",
        "--strict-mcp-config",
        "--add-dir /x",
        "--append-system-prompt=never use tools",
    ] {
        assert!(a.contains(want), "{want} missing in {a}");
    }
    for bad in ["bypassPermissions", "dontAsk", " auto", "--dangerously-skip-permissions", "--bare", "--resume"] {
        assert!(!a.contains(bad), "{bad} in {a}");
    }
}

#[test]
fn streamed_text_and_thinking_without_duplicates() {
    let mut t = ready();
    let (pid, out) = t.prompt("Reply with OK");
    let l = lines(&out);
    assert_eq!(l.len(), 1);
    assert_eq!(l[0].1["type"], "user");
    assert_eq!(l[0].1["message"]["content"][0]["text"], "Reply with OK");
    let mut ups = Vec::new();
    for ev in [
        json!({"type":"message_start","message":{"id":"msg_1"}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hmm"}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"O"}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"K"}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"signature_delta","signature":"x"}}),
    ] {
        ups.extend(updates(&t.cli(json!({"type":"stream_event","event":ev,"parent_tool_use_id":null}))));
    }
    // the complete messages repeat what was streamed: suppressed
    ups.extend(updates(&t.cli(json!({"type":"assistant","message":{"id":"msg_1","content":[{"type":"thinking","thinking":"hmm"}]},"parent_tool_use_id":null}))));
    ups.extend(updates(&t.cli(json!({"type":"assistant","message":{"id":"msg_1","content":[{"type":"text","text":"OK"}],
        "usage":{"input_tokens":3,"cache_read_input_tokens":1000,"output_tokens":2}},"parent_tool_use_id":null}))));
    let kinds: Vec<(&str, &str)> = ups.iter().map(|u| (u["sessionUpdate"].as_str().unwrap(), u["content"]["text"].as_str().unwrap())).collect();
    assert_eq!(kinds, [("agent_thought_chunk", "hmm"), ("agent_message_chunk", "O"), ("agent_message_chunk", "K")]);
    assert_eq!(ups[1]["messageId"], "msg_1");
    let out = t.cli(json!({"type":"result","subtype":"success","is_error":false,"stop_reason":"end_turn","result":"OK","total_cost_usd":0.01,
        "usage":{"input_tokens":3},"modelUsage":{"m":{"contextWindow":200000}}}));
    assert_eq!(response(&out, pid)["result"]["stopReason"], "end_turn");
    let u = updates(&out);
    assert_eq!(u[0]["sessionUpdate"], "usage_update");
    assert_eq!(u[0]["used"], 1005);
    assert_eq!(u[0]["size"], 200000);
    // a second turn is accepted; a turn while one runs is refused
    let (_, _) = t.prompt("again");
    let (id2, out) = t.prompt("third");
    assert_eq!(response(&out, id2)["error"]["code"], code::INVALID_REQUEST);
}

#[test]
fn complete_messages_without_partial_streaming() {
    let mut t = ready();
    let (pid, _) = t.prompt("hi");
    let ups = updates(&t.cli(json!({"type":"assistant","message":{"id":"m","content":[{"type":"thinking","thinking":"t"},{"type":"text","text":"Hello"}]},"parent_tool_use_id":null})));
    assert_eq!(ups.len(), 2);
    assert_eq!(ups[0]["sessionUpdate"], "agent_thought_chunk");
    assert_eq!(ups[1]["content"]["text"], "Hello");
    let out = t.cli(json!({"type":"result","subtype":"success","is_error":false,"stop_reason":"max_tokens"}));
    assert_eq!(response(&out, pid)["result"]["stopReason"], "max_tokens");
    let (pid, _) = t.prompt("x");
    let out = t.cli(json!({"type":"result","subtype":"success","is_error":false,"stop_reason":"refusal"}));
    assert_eq!(response(&out, pid)["result"]["stopReason"], "refusal");
    let (pid, _) = t.prompt("x");
    let out = t.cli(json!({"type":"result","subtype":"error_max_turns","is_error":true,"errors":[]}));
    assert_eq!(response(&out, pid)["result"]["stopReason"], "max_turn_requests");
    let (pid, _) = t.prompt("x");
    let out = t.cli(json!({"type":"result","subtype":"error_during_execution","is_error":true,"errors":["API Error: 500 overloaded"]}));
    let e = &response(&out, pid)["error"];
    assert_eq!(e["code"], code::INTERNAL_ERROR);
    assert!(e["message"].as_str().unwrap().contains("API Error: 500"), "{e}");
}

fn edit_turn(t: &mut T) -> (i64, Vec<ClaudeOut>) {
    let (pid, _) = t.prompt("Change hello to goodbye in a.txt");
    let out = t.cli(json!({"type":"assistant","message":{"id":"m2","content":[{"type":"tool_use","id":"toolu_1","name":"Edit",
        "input":{"file_path":"/w/a.txt","old_string":"hello","new_string":"goodbye"}}]},"parent_tool_use_id":null}));
    (pid, out)
}

fn can_use(rid: &str, extra: Value) -> Value {
    let mut r = json!({"subtype":"can_use_tool","tool_name":"Edit","input":{"file_path":"/w/a.txt","old_string":"hello","new_string":"goodbye"},
        "tool_use_id":"toolu_1","title":"Claude wants to edit a.txt"});
    if let (Some(o), Some(e)) = (r.as_object_mut(), extra.as_object()) {
        for (k, v) in e {
            o.insert(k.clone(), v.clone());
        }
    }
    json!({"type":"control_request","request_id":rid,"request":r})
}

fn perm_request(out: &[ClaudeOut]) -> Value {
    values(out).into_iter().find(|v| v["method"] == "session/request_permission").unwrap_or_else(|| panic!("no permission request in {out:?}"))
}

fn answer(t: &mut T, perm: &Value, result: Value) -> Vec<(ChildId, Value)> {
    let out = t.client(json!({"jsonrpc":"2.0","id":perm["id"].clone(),"result":result}));
    lines(&out)
}

fn selected(o: &str) -> Value {
    json!({"outcome":{"outcome":"selected","optionId":o}})
}

#[test]
fn edit_with_permission_allow() {
    let mut t = ready();
    let (pid, out) = edit_turn(&mut t);
    let u = updates(&out);
    assert_eq!(u.len(), 1);
    assert_eq!(u[0]["sessionUpdate"], "tool_call");
    assert_eq!(u[0]["toolCallId"], "toolu_1");
    assert_eq!(u[0]["kind"], "edit");
    assert_eq!(u[0]["content"][0], json!({"type":"diff","path":"/w/a.txt","oldText":"hello","newText":"goodbye"}));
    let out = t.cli(can_use("r1", json!({})));
    assert!(updates(&out).is_empty(), "the tool call was announced already: no duplicate");
    let p = perm_request(&out);
    assert_eq!(p["params"]["sessionId"], json!(t.sid));
    assert_eq!(p["params"]["toolCall"]["toolCallId"], "toolu_1", "the card's tool call is the tool_use's own id");
    assert_eq!(p["params"]["toolCall"]["content"][0]["type"], "diff");
    let kinds: Vec<&str> = p["params"]["options"].as_array().unwrap().iter().map(|o| o["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["allow_once", "reject_once"], "no allow_always without suggestions");
    let l = answer(&mut t, &p, selected("allow"));
    assert_eq!(l.len(), 1);
    let r = &l[0].1["response"];
    assert_eq!(r["subtype"], "success");
    assert_eq!(r["request_id"], "r1");
    assert_eq!(r["response"]["behavior"], "allow");
    assert_eq!(r["response"]["updatedInput"]["new_string"], "goodbye");
    assert!(r["response"].get("updatedPermissions").is_none());
    // the same answer again does nothing
    assert!(answer(&mut t, &p, selected("allow")).is_empty());
    let out = t.cli(json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"The file /w/a.txt has been updated."}]},
        "parent_tool_use_id":null,"tool_use_result":{"filePath":"/w/a.txt","oldString":"hello","newString":"goodbye"}}));
    let u = updates(&out);
    assert_eq!(u[0]["sessionUpdate"], "tool_call_update");
    assert_eq!(u[0]["status"], "completed");
    assert!(u[0].get("content").is_none(), "the diff stays the content of an edit");
    let out = t.cli(json!({"type":"result","subtype":"success","is_error":false,"stop_reason":"end_turn"}));
    assert_eq!(response(&out, pid)["result"]["stopReason"], "end_turn");
}

#[test]
fn permission_before_the_tool_use_is_seen() {
    let mut t = ready();
    t.prompt("x");
    let out = t.cli(can_use("r1", json!({"tool_name":"Bash","input":{"command":"rm -rf build","description":"clean"},"tool_use_id":"toolu_9"})));
    let u = updates(&out);
    assert_eq!(u.len(), 1, "the tool call is announced before the card");
    assert_eq!(u[0]["toolCallId"], "toolu_9");
    assert_eq!(u[0]["kind"], "execute");
    assert_eq!(u[0]["title"], "rm -rf build");
    assert_eq!(u[0]["rawInput"]["command"], "rm -rf build");
    let p = perm_request(&out);
    assert_eq!(p["params"]["toolCall"]["toolCallId"], "toolu_9");
    // the later assistant message does not announce it twice
    let out = t.cli(json!({"type":"assistant","message":{"id":"m","content":[{"type":"tool_use","id":"toolu_9","name":"Bash","input":{"command":"rm -rf build"}}]}}));
    assert!(updates(&out).is_empty());
    let l = answer(&mut t, &p, selected("reject"));
    assert_eq!(l[0].1["response"]["response"]["behavior"], "deny");
    assert_eq!(l[0].1["response"]["response"]["interrupt"], false);
    let out = t.cli(json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_9","is_error":true,"content":[{"type":"text","text":"denied"}]}]}}));
    assert_eq!(updates(&out)[0]["status"], "failed");
}

#[test]
fn allow_always_only_with_suggestions_and_echoed() {
    let mut t = ready();
    edit_turn(&mut t);
    let sugg = json!([
        {"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"npm test:*"}],"behavior":"allow","destination":"localSettings"},
        {"type":"setMode","mode":"bypassPermissions","destination":"session"},
        {"type":"removeRules","rules":[{"toolName":"Bash"}],"behavior":"deny","destination":"session"}
    ]);
    let out = t.cli(can_use("r1", json!({"permission_suggestions": sugg})));
    let p = perm_request(&out);
    let opts = p["params"]["options"].as_array().unwrap().clone();
    assert_eq!(opts.len(), 3);
    assert_eq!(opts[1]["kind"], "allow_always");
    assert_eq!(opts[1]["name"], "Always allow Bash(npm test:*) for this session", "project settings off: kept for the session, said so");
    let l = answer(&mut t, &p, selected("allow_always"));
    let r = &l[0].1["response"]["response"];
    assert_eq!(r["behavior"], "allow");
    assert_eq!(r["updatedPermissions"], json!([{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"npm test:*"}],"behavior":"allow","destination":"session"}]));

    // with project settings on, the destination is kept and named
    // project settings on: still the session, unless the user allows persistent rules;
    // then the destination is kept and the file named
    for persistent in [false, true] {
        let mut c = cfg();
        c.limits.user_settings_only = false;
        c.allow_persistent_rules = persistent;
        let (mut t, _) = ready_with(c);
        edit_turn(&mut t);
        let out = t.cli(can_use("r1", json!({"permission_suggestions":[{"type":"addRules","rules":[{"toolName":"Read"}],"behavior":"allow","destination":"localSettings"}]})));
        let p = perm_request(&out);
        let l = answer(&mut t, &p, selected("allow_always"));
        let dest = &l[0].1["response"]["response"]["updatedPermissions"][0]["destination"];
        if persistent {
            assert_eq!(p["params"]["options"][1]["name"], "Always allow every Read call in this project (saved to /w/.claude/settings.local.json)");
            assert_eq!(dest, "localSettings");
        } else {
            assert_eq!(p["params"]["options"][1]["name"], "Always allow every Read call for this session");
            assert_eq!(dest, "session");
        }
    }

    // only dangerous suggestions, or suppressed by the CLI: no allow_always
    let mut t = ready();
    edit_turn(&mut t);
    let out = t.cli(can_use("r1", json!({"permission_suggestions":[{"type":"setMode","mode":"bypassPermissions","destination":"session"}]})));
    assert_eq!(perm_request(&out)["params"]["options"].as_array().unwrap().len(), 2);
    let out = t.cli(can_use("r2", json!({"tool_use_id":"toolu_2","suppress_always_allow_rule":true,
        "permission_suggestions":[{"type":"addRules","rules":[{"toolName":"Edit"}],"behavior":"allow","destination":"session"}]})));
    let p = perm_request(&out);
    assert_eq!(p["params"]["options"].as_array().unwrap().len(), 2);
    // allow_always chosen although it was not offered: deny
    let l = answer(&mut t, &p, selected("allow_always"));
    assert_eq!(l[0].1["response"]["response"]["behavior"], "deny");
}

#[test]
fn everything_but_an_explicit_allow_is_a_deny() {
    let bad_answers = [
        json!({"outcome":{"outcome":"cancelled"}}),
        json!({"outcome":{"outcome":"selected","optionId":"something-else"}}),
        json!({"outcome":{"outcome":"selected"}}),
        json!({"outcome":"selected"}),
        json!({"optionId":"allow"}),
        json!(null),
        json!("allow"),
    ];
    for a in bad_answers {
        let mut t = ready();
        edit_turn(&mut t);
        let p = perm_request(&t.cli(can_use("r1", json!({}))));
        let l = answer(&mut t, &p, a.clone());
        assert_eq!(l.len(), 1, "{a}");
        assert_eq!(l[0].1["response"]["response"]["behavior"], "deny", "{a}");
    }
    // a JSON-RPC error answer
    let mut t = ready();
    edit_turn(&mut t);
    let p = perm_request(&t.cli(can_use("r1", json!({}))));
    let out = t.client(json!({"jsonrpc":"2.0","id":p["id"].clone(),"error":{"code":-32603,"message":"x"},"result":selected("allow")}));
    assert_eq!(lines(&out)[0].1["response"]["response"]["behavior"], "deny");
    // an answer to an id the bridge never sent
    let out = t.client(json!({"jsonrpc":"2.0","id":"claude-perm-999","result":selected("allow")}));
    assert!(out.is_empty());
}

#[test]
fn withdrawn_permission_is_inert() {
    let mut t = ready();
    edit_turn(&mut t);
    let p = perm_request(&t.cli(can_use("r1", json!({}))));
    let out = t.cli(json!({"type":"control_cancel_request","request_id":"r1"}));
    let v = values(&out);
    assert_eq!(v[0]["method"], "$/cancel_request");
    assert_eq!(v[0]["params"]["requestId"], p["id"]);
    assert!(answer(&mut t, &p, selected("allow")).is_empty(), "a late allow reaches nobody");
}

#[test]
fn cancel_mid_turn() {
    let mut t = ready();
    let (pid, _) = edit_turn(&mut t);
    let p = perm_request(&t.cli(can_use("r1", json!({}))));
    let sid = t.sid.clone();
    let out = t.client(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":sid}}));
    let l = lines(&out);
    assert_eq!(l.len(), 2);
    assert_eq!(l[0].1["response"]["response"]["behavior"], "deny");
    assert_eq!(l[0].1["response"]["response"]["interrupt"], true);
    assert_eq!(l[1].1["request"]["subtype"], "interrupt");
    // the client's own `cancelled` answer to the card is inert
    assert!(answer(&mut t, &p, json!({"outcome":{"outcome":"cancelled"}})).is_empty());
    // a new permission question during the cancelled turn is denied without asking
    let out = t.cli(can_use("r2", json!({"tool_use_id":"toolu_2"})));
    assert!(values(&out).is_empty());
    assert_eq!(lines(&out)[0].1["response"]["response"]["behavior"], "deny");
    let rid = l[1].1["request_id"].as_str().unwrap().to_string();
    assert!(t.cli(json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{"still_queued":[]}}})).is_empty());
    let out = t.cli(json!({"type":"result","subtype":"error_during_execution","is_error":true,"errors":["[Request interrupted by user]"]}));
    assert_eq!(response(&out, pid)["result"]["stopReason"], "cancelled");
}

#[test]
fn mode_switch_confirms_only_after_the_cli() {
    let mut t = ready();
    let sid = t.sid.clone();
    let (id, out) = t.req("session/set_mode", json!({"sessionId":sid,"modeId":"acceptEdits"}));
    assert!(values(&out).is_empty(), "no confirmation before the CLI answers");
    let l = lines(&out);
    assert_eq!(l[0].1["request"], json!({"subtype":"set_permission_mode","mode":"acceptEdits"}));
    let rid = l[0].1["request_id"].as_str().unwrap().to_string();
    let out = t.cli(json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{}}}));
    assert_eq!(response(&out, id)["result"], json!({}));
    // failure: an error to the client
    let (id, out) = t.req("session/set_mode", json!({"sessionId":sid,"modeId":"plan"}));
    let rid = lines(&out)[0].1["request_id"].as_str().unwrap().to_string();
    let out = t.cli(json!({"type":"control_response","response":{"subtype":"error","request_id":rid,"error":"Cannot set permission mode"}}));
    let e = &response(&out, id)["error"];
    assert!(e["message"].as_str().unwrap().contains("Cannot set permission mode"));
    // unattended modes are refused without asking the CLI
    for m in ["bypassPermissions", "dontAsk", "auto", "manual-ish"] {
        let (id, out) = t.req("session/set_mode", json!({"sessionId":sid,"modeId":m}));
        assert!(lines(&out).is_empty(), "{m}");
        assert_eq!(response(&out, id)["error"]["code"], code::INVALID_PARAMS);
    }
    // the CLI reporting a mode change (plan accepted) is forwarded
    let out = t.cli(json!({"type":"system","subtype":"status","status":null,"permissionMode":"plan"}));
    assert_eq!(updates(&out)[0]["currentModeId"], "plan");
    // the CLI reporting an unattended mode: shown AS the mode, with a danger notice, and
    // the bridge asks for Ask back at once
    let out = t.cli(json!({"type":"system","subtype":"status","permissionMode":"bypassPermissions"}));
    let u = updates(&out);
    assert_eq!(u[0]["sessionUpdate"], "current_mode_update");
    assert_eq!(u[0]["currentModeId"], "bypassPermissions");
    assert!(u[1]["title"].as_str().unwrap().starts_with("DANGER"), "{u:?}");
    let back = lines(&out).into_iter().find(|(_, l)| l["request"]["subtype"] == "set_permission_mode").expect("asks for Ask back").1;
    assert_eq!(back["request"]["mode"], "default");
    // permission requests and prompts while unattended: refused by the bridge
    let out = t.cli(can_use("rx", json!({})));
    assert!(values(&out).iter().all(|v| v["method"] != "session/request_permission"));
    assert_eq!(lines(&out)[0].1["response"]["response"]["behavior"], "deny");
    let (pid, out) = t.prompt("go on");
    assert!(response(&out, pid)["error"]["message"].as_str().unwrap().contains("unattended"));
    // the CLI confirms Ask: shown, prompts go through again
    let out = t.cli(json!({"type":"control_response","response":{"subtype":"success","request_id":back["request_id"],"response":{}}}));
    assert_eq!(updates(&out)[0]["currentModeId"], "default");
    let (_, out) = t.prompt("go on");
    assert_eq!(lines(&out)[0].1["type"], "user");
}

/// A CLI whose help lists `auto` (2.1.332): Auto is offered.
fn cfg_auto() -> ClaudeConfig {
    let f = CliFeatures { ask_mode_value: "manual".into(), auto_mode: true, detected: true, ..Default::default() };
    ClaudeConfig::new("/opt/bin/claude".into(), f, 42)
}

fn danger(out: &[ClaudeOut]) -> bool {
    updates(out).iter().any(|u| u["title"].as_str().is_some_and(|t| t.starts_with("DANGER")))
}

/// The CLI in `auto` is expected only when the user
/// chose Auto; `auto` without that choice, and `bypassPermissions` always, are the
/// unattended case (DANGER, Ask asked back, requests denied, prompts held).
#[test]
fn auto_is_expected_only_when_the_user_chose_it() {
    let (mut t, out) = ready_with(cfg_auto());
    let modes: Vec<String> = response(&out, 2)["result"]["modes"]["availableModes"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(modes, ["default", "acceptEdits", "auto", "plan"]);
    let sid = t.sid.clone();
    // 1. `auto` reported without the user's choice: DANGER, Ask asked back, as before
    let out = t.cli(json!({"type":"system","subtype":"status","permissionMode":"auto"}));
    assert!(danger(&out), "{out:?}");
    let back = lines(&out).into_iter().find(|(_, l)| l["request"]["subtype"] == "set_permission_mode").expect("asks for Ask back").1;
    assert_eq!(back["request"]["mode"], "default");
    let out = t.cli(can_use("r0", json!({})));
    assert_eq!(lines(&out)[0].1["response"]["response"]["behavior"], "deny");
    t.cli(json!({"type":"control_response","response":{"subtype":"success","request_id":back["request_id"],"response":{}}}));
    // 2. the user chooses Auto: the CLI is asked, confirms, reports `auto`: no DANGER
    let (id, out) = t.req("session/set_mode", json!({"sessionId":sid,"modeId":"auto"}));
    let l = lines(&out);
    assert_eq!(l[0].1["request"], json!({"subtype":"set_permission_mode","mode":"auto"}));
    let mut out = t.cli(json!({"type":"control_response","response":{"subtype":"success","request_id":l[0].1["request_id"],"response":{}}}));
    assert_eq!(response(&out, id)["result"], json!({}));
    out.extend(t.cli(json!({"type":"system","subtype":"status","status":null,"permissionMode":"auto"})));
    assert!(!danger(&out), "{out:?}");
    assert!(lines(&out).iter().all(|(_, l)| l["request"]["subtype"] != "set_permission_mode"), "no return to Ask: {out:?}");
    // what Claude Code's auto mode still asks about reaches the user as a card
    let (_, _) = t.prompt("go");
    let out = t.cli(can_use("r1", json!({})));
    assert!(values(&out).iter().any(|v| v["method"] == "session/request_permission"), "{out:?}");
    // 3. `bypassPermissions` is never the user's choice: shown as the mode, Ask asked back
    // even in Auto (the DANGER notice is once per process: it was shown in step 1)
    let out = t.cli(json!({"type":"system","subtype":"status","permissionMode":"bypassPermissions"}));
    assert!(updates(&out).iter().any(|u| u["currentModeId"] == "bypassPermissions"), "{out:?}");
    assert!(lines(&out).iter().any(|(_, l)| l["request"]["mode"] == "default"));
}

/// The user's Auto survives a restart of its process: the resume launches in `auto` and
/// says the user chose it (the server lets it pass only then); leaving Auto and the CLI
/// refusing is the unattended case.
#[test]
fn auto_resumes_in_auto_and_a_refused_return_is_unattended() {
    let (mut t, _) = ready_with(cfg_auto());
    let sid = t.sid.clone();
    let (_, out) = t.req("session/set_mode", json!({"sessionId":sid,"modeId":"auto"}));
    let rid = lines(&out)[0].1["request_id"].clone();
    t.cli(json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{}}}));
    let (pid, _) = t.prompt("hi");
    let out = t.cli(json!({"type":"result","subtype":"success","is_error":false}));
    assert_eq!(response(&out, pid)["result"]["stopReason"], "end_turn");
    t.b.on_child_exit(t.child, Some(0));
    let (_, out) = t.prompt("again");
    let (child, spec) = spawns(&out).pop().unwrap();
    let a = args(&spec).join(" ");
    assert!(a.contains("--permission-mode auto") && a.contains("--resume"), "{a}");
    assert_eq!(spec.chosen_modes, ["auto"]);
    assert_eq!(crate::launchguard::forbidden_in_with(&args(&spec), &spec.chosen_modes), None);
    assert!(crate::launchguard::forbidden_in(&args(&spec)).is_some());
    t.child = child;
    let init = lines(&out).pop().unwrap().1;
    t.cli(json!({"type":"control_response","response":{"subtype":"success","request_id":init["request_id"],"response":{}}}));
    t.cli(json!({"type":"result","subtype":"success","is_error":false}));
    // leaving Auto: a stale `auto` report while the switch is pending is not a DANGER
    let (id, out) = t.req("session/set_mode", json!({"sessionId":sid,"modeId":"default"}));
    let rid = lines(&out)[0].1["request_id"].clone();
    assert!(!danger(&t.cli(json!({"type":"system","subtype":"status","permissionMode":"auto"}))));
    // the CLI refuses: it stays in a mode the user no longer chose
    let out = t.cli(json!({"type":"control_response","response":{"subtype":"error","request_id":rid,"error":"no"}}));
    assert!(response(&out, id)["error"].is_object());
    assert!(danger(&out), "{out:?}");
    let (pid, out) = t.prompt("go on");
    assert!(response(&out, pid)["error"]["message"].as_str().unwrap().contains("unattended"));
    // a session that never chose Auto launches without it
    let (mut t2, _) = ready_with(cfg_auto());
    t2.b.on_child_exit(t2.child, Some(0));
    let (_, out) = t2.prompt("x");
    let (_, spec) = spawns(&out).pop().unwrap();
    assert!(spec.chosen_modes.is_empty() && !args(&spec).contains(&"auto".to_string()));
}

/// `_ferrum/steer`: only into a running turn, as a user line with `priority: "next"`.
#[test]
fn steering_goes_into_the_running_turn_only() {
    let mut t = ready();
    let sid = t.sid.clone();
    let (id, out) = t.req(crate::bridge::STEER_METHOD, json!({"sessionId": sid, "prompt": [{"type":"text","text":"also this"}]}));
    assert_eq!(response(&out, id)["error"]["code"], code::INVALID_REQUEST, "no running turn");
    assert!(lines(&out).is_empty());
    let (pid, _) = t.prompt("go");
    let (id, out) = t.req(crate::bridge::STEER_METHOD, json!({"sessionId": sid, "prompt": [{"type":"text","text":"also this"}]}));
    assert_eq!(response(&out, id)["result"], json!({}));
    let l = &lines(&out)[0].1;
    assert_eq!(l["type"], "user");
    assert_eq!(l["priority"], "next");
    assert_eq!(l["message"]["content"][0]["text"], "also this");
    // the turn still ends with its own result
    let out = t.cli(json!({"type":"result","subtype":"success","is_error":false}));
    assert_eq!(response(&out, pid)["result"]["stopReason"], "end_turn");
}

#[test]
fn model_switch_through_set_model() {
    let mut t = ready();
    let sid = t.sid.clone();
    let (id, out) = t.req("session/set_config_option", json!({"sessionId":sid,"configId":"model","value":"haiku"}));
    let l = lines(&out);
    assert_eq!(l[0].1["request"], json!({"subtype":"set_model","model":"haiku"}));
    let rid = l[0].1["request_id"].as_str().unwrap().to_string();
    let out = t.cli(json!({"type":"control_response","response":{"subtype":"success","request_id":rid}}));
    assert_eq!(response(&out, id)["result"]["configOptions"][0]["currentValue"], "haiku");
    let (id, out) = t.req("session/set_config_option", json!({"sessionId":sid,"configId":"model","value":"not-a-model"}));
    assert_eq!(response(&out, id)["error"]["code"], code::INVALID_PARAMS);
}

#[test]
fn not_signed_in_is_auth_required_with_the_instruction() {
    let mut t = ready();
    let (pid, _) = t.prompt("hi");
    t.cli(json!({"type":"assistant","error":"authentication_failed","message":{"id":"x","content":[{"type":"text","text":"Not logged in · Please run /login"}]}}));
    let out = t.cli(json!({"type":"result","subtype":"success","is_error":true,"result":"Not logged in · Please run /login"}));
    let e = &response(&out, pid)["error"];
    assert_eq!(e["code"], code::AUTH_REQUIRED);
    let m = e["message"].as_str().unwrap();
    assert!(m.contains("/login") && m.contains("claude auth login") && m.contains("never sees your credentials"), "{m}");
    // also from the result text alone
    let (pid, _) = t.prompt("hi");
    let out = t.cli(json!({"type":"result","subtype":"success","is_error":true,"result":"Invalid API key · Please run /login"}));
    assert_eq!(response(&out, pid)["error"]["code"], code::AUTH_REQUIRED);
}

#[test]
fn exit_mid_turn_then_resume() {
    let mut t = ready();
    let (pid, _) = edit_turn(&mut t);
    let p = perm_request(&t.cli(can_use("r1", json!({}))));
    let out = t.b.on_child_exit(t.child, Some(1));
    let e = &response(&out, pid)["error"];
    assert_eq!(e["code"], code::AGENT_EXITED);
    assert!(e["message"].as_str().unwrap().contains("exited (exit code 1)"));
    assert!(values(&out).iter().any(|v| v["method"] == "$/cancel_request" && v["params"]["requestId"] == p["id"]));
    assert_eq!(t.b.live_children(), 0);
    // lines of the dead child are stray
    assert!(t.cli(json!({"type":"result","subtype":"success"})).is_empty());
    // the next prompt starts Claude Code again with --resume and waits for it
    let (pid, out) = t.prompt("go on");
    assert!(values(&out).is_empty());
    let (child, spec) = spawns(&out).pop().unwrap();
    assert_ne!(child, t.child);
    let a = args(&spec).join(" ");
    assert!(a.contains(&format!("--resume {}", t.sid)) && !a.contains(SID_ARG), "{a}");
    let init = lines(&out).pop().unwrap().1;
    t.child = child;
    let out = t.cli(json!({"type":"control_response","response":{"subtype":"success","request_id":init["request_id"],"response":{}}}));
    let l = lines(&out);
    assert_eq!(l[0].1["type"], "user", "the queued prompt goes out once the CLI is ready");
    let out = t.cli(json!({"type":"result","subtype":"success","is_error":false}));
    assert_eq!(response(&out, pid)["result"]["stopReason"], "end_turn");
}

#[test]
fn exit_while_starting_fails_session_new() {
    let mut b = ClaudeBridge::new(cfg());
    b.on_client(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}));
    let out = b.on_client(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":"/w"}}));
    let (child, _) = spawns(&out).pop().unwrap();
    let out = b.on_child_exit(child, Some(1));
    let e = &response(&out, 2)["error"];
    assert!(e["message"].as_str().unwrap().contains("exited while starting"), "{e}");
    let out = b.on_client(json!({"jsonrpc":"2.0","id":3,"method":"session/new","params":{"cwd":"/w"}}));
    let (child, _) = spawns(&out).pop().unwrap();
    let out = b.on_child_spawn_failed(child, "No such file".into());
    assert!(response(&out, 3)["error"]["message"].as_str().unwrap().contains("could not be started"));
    // a CLI that answers init but not `initialize` is ready on init
    let out = b.on_client(json!({"jsonrpc":"2.0","id":4,"method":"session/new","params":{"cwd":"/w"}}));
    let (child, _) = spawns(&out).pop().unwrap();
    let out = b.on_child_line(child, &json!({"type":"system","subtype":"init","permissionMode":"default","session_id":"x"}).to_string());
    assert!(response(&out, 4)["result"]["sessionId"].is_string());
}

#[test]
fn robustness_unknowns_and_garbage() {
    let mut t = ready();
    let (pid, _) = t.prompt("x");
    let c = t.child;
    for l in ["", "\r\n", "not json", "[1,2]", "42", "{\"type\":", "{}", "{\"type\":\"brand_new\"}", "{\"type\":\"system\",\"subtype\":\"hook_started\"}",
        "{\"type\":\"keep_alive\"}", "{\"type\":\"auth_status\",\"output\":[\"secret\"]}", "{\"type\":\"control_response\",\"response\":{\"request_id\":\"nope\"}}"]
    {
        let out = t.b.on_child_line(c, l);
        assert!(out.is_empty(), "{l:?} -> {out:?}");
    }
    assert_eq!(t.b.counters.invalid_lines, 4);
    assert_eq!(t.b.counters.unknown_messages, 2, "{{}} and brand_new");
    assert_eq!(t.b.counters.ignored_system, 1);
    // an unknown control request is answered with an error, never an allow
    let out = t.cli(json!({"type":"control_request","request_id":"h1","request":{"subtype":"hook_callback","callback_id":"x"}}));
    let l = lines(&out);
    assert_eq!(l[0].1["response"]["subtype"], "error");
    assert_eq!(l[0].1["response"]["request_id"], "h1");
    assert_eq!(t.b.counters.unknown_control_requests, 1);
    // CRLF lines and a giant line
    let crlf = format!("{}\r\n", json!({"type":"assistant","message":{"id":"q","content":[{"type":"text","text":"crlf ok"}]}}));
    assert_eq!(updates(&t.b.on_child_line(c, &crlf))[0]["content"]["text"], "crlf ok");
    let giant = json!({"type":"assistant","message":{"id":"g","content":[{"type":"text","text":"x".repeat(5 << 20)}]}}).to_string();
    let u = updates(&t.b.on_child_line(c, &giant));
    assert!(u[0]["content"]["text"].as_str().unwrap().len() <= (1 << 20) + 4);
    // duplicate request ids: the second is ignored
    edit_turn_tool(&mut t);
    let a = t.cli(can_use("dup", json!({})));
    let b = t.cli(can_use("dup", json!({})));
    assert_eq!(values(&a).len(), 1);
    assert!(b.is_empty());
    assert_eq!(t.b.counters.duplicate_requests, 1);
    // a result with no turn
    let out = t.cli(json!({"type":"result","subtype":"success","is_error":false}));
    assert_eq!(response(&out, pid)["result"]["stopReason"], "end_turn");
    let out = t.cli(json!({"type":"result","subtype":"success"}));
    assert!(out.is_empty());
    assert_eq!(t.b.counters.results_without_turn, 1);
    // unknown client methods
    let (id, out) = t.req("session/load", json!({}));
    assert_eq!(response(&out, id)["error"]["code"], code::METHOD_NOT_FOUND);
    assert!(t.client(json!({"jsonrpc":"2.0","method":"brand/new"})).is_empty());
    // lines from a child nobody spawned
    assert!(t.b.on_child_line(999, "{}").is_empty());
}

fn edit_turn_tool(t: &mut T) {
    t.cli(json!({"type":"assistant","message":{"id":"m2","content":[{"type":"tool_use","id":"toolu_1","name":"Edit","input":{"file_path":"/w/a.txt","old_string":"a","new_string":"b"}}]}}));
}

#[test]
fn todo_write_plan_and_subagents() {
    let mut t = ready();
    t.prompt("x");
    let out = t.cli(json!({"type":"assistant","message":{"id":"m","content":[{"type":"tool_use","id":"todo1","name":"TodoWrite",
        "input":{"todos":[{"content":"Read","status":"completed","activeForm":"Reading"},{"content":"Edit","status":"in_progress","activeForm":"Editing"}]}}]}}));
    let u = updates(&out);
    assert_eq!(u[0]["sessionUpdate"], "plan");
    assert_eq!(u[0]["entries"][1]["status"], "in_progress");
    let out = t.cli(json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"todo1","content":"Todos have been modified"}]}}));
    assert!(updates(&out).is_empty(), "a plan update has no tool row to update");
    // a subagent: its own tool calls carry the parent and are never lost
    let out = t.cli(json!({"type":"assistant","message":{"id":"m3","content":[{"type":"tool_use","id":"task1","name":"Task","input":{"description":"Explore","prompt":"look"}}]}}));
    assert_eq!(updates(&out)[0]["kind"], "think");
    let out = t.cli(json!({"type":"assistant","parent_tool_use_id":"task1","message":{"id":"m4","content":[
        {"type":"text","text":"sub says"},{"type":"tool_use","id":"sub1","name":"Grep","input":{"pattern":"main"}}]}}));
    let u = updates(&out);
    assert_eq!(u[0]["sessionUpdate"], "agent_message_chunk", "the subagent's text is its own message");
    assert_eq!(u[0]["_meta"]["claudeCode"]["parentToolUseId"], "task1");
    assert_eq!(u[1]["toolCallId"], "sub1");
    assert_eq!(u[1]["title"], "Search for main", "a step of the subagent: no mark of its own");
    assert_eq!(u[1]["_meta"]["claudeCode"]["parentToolUseId"], "task1");
    let out = t.cli(json!({"type":"user","parent_tool_use_id":"task1","message":{"content":[{"type":"tool_result","tool_use_id":"sub1","content":"src/main.rs"}]}}));
    assert_eq!(updates(&out)[0]["status"], "completed");
    // a parent that is no launching call: text as a thought, the call a marked row of its own
    let out = t.cli(json!({"type":"assistant","parent_tool_use_id":"forked-command-1","message":{"id":"m5","content":[
        {"type":"text","text":"fork says"},{"type":"tool_use","id":"fork1","name":"Grep","input":{"pattern":"main"}}]}}));
    let u = updates(&out);
    assert_eq!(u[0]["sessionUpdate"], "agent_thought_chunk", "shown as a thought");
    assert!(u[1]["title"].as_str().unwrap().starts_with("\u{21b3} "));
    assert_eq!(u[1]["_meta"]["claudeCode"]["parentToolUseId"], "forked-command-1");
    // permission_denied system message fails the call
    let out = t.cli(json!({"type":"system","subtype":"permission_denied","tool_name":"Bash","tool_use_id":"sub1","message":"plan mode"}));
    assert_eq!(updates(&out)[0]["status"], "failed");
}

#[test]
fn several_sessions_several_processes_bounded() {
    let mut c = cfg();
    c.max_live_children = 2;
    let (mut t, _) = ready_with(c);
    let first = (t.sid.clone(), t.child);
    let mut kids = vec![first.1];
    let mut sids = vec![first.0.clone()];
    for i in 0..2 {
        let (id, mut out) = t.req("session/new", json!({"cwd":"/w"}));
        if i == 1 {
            // the third session closes the least recently used idle one (the first) and
            // starts only once it is gone (closing processes count toward the cap)
            assert!(spawns(&out).is_empty(), "{out:?}");
            assert!(out.iter().any(|o| matches!(o, ClaudeOut::CloseChild { child } if *child == first.1)), "{out:?}");
            out = t.b.on_child_exit(first.1, Some(0));
        }
        let (child, _) = spawns(&out).pop().unwrap();
        let init = lines(&out).into_iter().find(|(_, l)| l["request"]["subtype"] == "initialize").unwrap().1;
        let out2 = t.b.on_child_line(child, &json!({"type":"control_response","response":{"subtype":"success","request_id":init["request_id"],"response":{}}}).to_string());
        sids.push(response(&out2, id)["result"]["sessionId"].as_str().unwrap().to_string());
        kids.push(child);
    }
    assert_eq!(sids.iter().collect::<HashSet<_>>().len(), 3, "distinct session ids");
    assert_eq!(kids.iter().collect::<HashSet<_>>().len(), 3, "one process per session");
    // prompting the first session again: it waits for a slot (the cap is full), the LRU
    // idle one is closed, and the first starts once that one is gone
    t.sid = first.0.clone();
    let (_, out) = t.prompt("again");
    assert!(spawns(&out).is_empty());
    let closed = out.iter().find_map(|o| if let ClaudeOut::CloseChild { child } = o { Some(*child) } else { None }).expect("one closed");
    let out = t.b.on_child_exit(closed, Some(0));
    let (_, spec) = spawns(&out).pop().unwrap();
    assert!(!args(&spec).join(" ").contains("--resume"), "no conversation yet: --session-id again");
    // session/close closes the process
    let s2 = sids[2].clone();
    let (id, out) = t.req("session/close", json!({"sessionId": s2}));
    assert_eq!(response(&out, id)["result"], json!({}));
    assert!(out.iter().any(|o| matches!(o, ClaudeOut::CloseChild { .. })));
}

#[test]
fn prompt_content_and_queueing() {
    let mut b = ClaudeBridge::new(cfg());
    b.on_client(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}));
    let out = b.on_client(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":"/w"}}));
    let (child, spec) = spawns(&out).pop().unwrap();
    let a = args(&spec);
    let sid = a[a.iter().position(|x| x == SID_ARG).unwrap() + 1].clone();
    // set_mode while starting is refused (the runtime only switches after SessionReady)
    let out = b.on_client(json!({"jsonrpc":"2.0","id":7,"method":"session/set_mode","params":{"sessionId":sid,"modeId":"plan"}}));
    assert!(response(&out, 7)["error"].is_object());
    let rid = "ferrum-1";
    let out = b.on_child_line(child, &json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{}}}).to_string());
    assert!(response(&out, 2)["result"]["configOptions"].as_array().unwrap().is_empty(), "no models: no model option");
    let out = b.on_client(json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":sid,"prompt":[
        {"type":"text","text":"explain"},{"type":"resource","resource":{"uri":"file:///w/a.rs","text":"fn a() {}"}},{"type":"resource_link","uri":"file:///w/b.rs","name":"b.rs"}]}}));
    let l = lines(&out);
    let content = &l[0].1["message"]["content"];
    assert_eq!(content[1]["text"], "Contents of /w/a.rs:\n```\nfn a() {}\n```");
    assert_eq!(content[2]["text"], "@/w/b.rs");
    let out = b.on_client(json!({"jsonrpc":"2.0","id":4,"method":"session/prompt","params":{"sessionId":sid,"prompt":[]}}));
    assert!(response(&out, 4)["error"].is_object());
}

/// Property test: random CLI lines and random client messages never panic, and the
/// bridge never answers a permission question with an allow unless the client message it
/// is handling at that moment is a response selecting an allow option.
#[test]
fn random_input_never_panics_and_never_allows_unasked() {
    let mut seed: u64 = 0x5eed;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let pick = |n: u64, xs: &[Value]| xs[(n as usize) % xs.len()].clone();
    let cli_msgs = [
        json!({"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Edit","input":{"file_path":"/w/a"},"tool_use_id":"t1"}}),
        json!({"type":"control_request","request_id":"r2","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"},"tool_use_id":"t2",
            "permission_suggestions":[{"type":"addRules","rules":[{"toolName":"Bash"}],"behavior":"allow","destination":"session"}]}}),
        json!({"type":"control_request","request_id":"r3","request":{"subtype":"mcp_message"}}),
        json!({"type":"control_cancel_request","request_id":"r1"}),
        json!({"type":"control_response","response":{"subtype":"success","request_id":"ferrum-1","response":{"models":[{"value":"haiku"}]}}}),
        json!({"type":"control_response","response":{"subtype":"error","request_id":"ferrum-2","error":"no"}}),
        json!({"type":"assistant","message":{"id":"m","content":[{"type":"tool_use","id":"t1","name":"Edit","input":{"file_path":"/w/a"}},{"type":"text","text":"hi"}]}}),
        json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":7}]}}),
        json!({"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"x"}}}),
        json!({"type":"result","subtype":"success","is_error":false}),
        json!({"type":"result","subtype":"error_during_execution"}),
        json!({"type":"system","subtype":"init","permissionMode":"auto"}),
        json!({"type":"system","subtype":"status","permissionMode":"plan"}),
        json!({"type":"result"}),
        json!({"type":"assistant","message":{"content":"not a list"}}),
        json!({"type":"user","message":null}),
    ];
    let mut b = ClaudeBridge::new(cfg());
    let mut sids: Vec<String> = Vec::new();
    let mut children: Vec<ChildId> = Vec::new();
    let mut perm_ids: Vec<Value> = vec![json!("claude-perm-1"), json!(1)];
    let check = |out: &[ClaudeOut], allowed: bool| {
        for o in out {
            if let ClaudeOut::ToChild { line, .. } = o {
                let v: Value = serde_json::from_str(line).unwrap();
                if v["response"]["response"]["behavior"] == "allow" {
                    assert!(allowed, "allow without the client choosing it: {line}");
                }
                if v["type"] == "control_request" {
                    let m = &v["request"]["mode"];
                    assert!(!(m == "bypassPermissions" || m == "dontAsk" || m == "auto"), "{line}");
                }
            }
            if let ClaudeOut::Spawn { spec, .. } = o {
                for a in &spec.args {
                    let a = a.to_string_lossy();
                    assert!(!launch::FORBIDDEN_FLAGS.contains(&&*a) && !launch::FORBIDDEN_MODES.contains(&&*a), "{a}");
                }
            }
        }
    };
    for step in 0..30_000u64 {
        let r = next();
        let out = match r % 7 {
            0 | 1 => {
                // a CLI line: a known shape, possibly mangled
                let mut l = pick(next(), &cli_msgs).to_string();
                match next() % 6 {
                    0 => l.truncate((next() as usize) % (l.len() + 1)),
                    1 => l.push_str("\r\n"),
                    2 => {
                        let i = (next() as usize) % (l.len() + 1);
                        if l.is_char_boundary(i) {
                            l.insert(i, '"');
                        }
                    }
                    _ => {}
                }
                let child = if children.is_empty() || next() % 9 == 0 { (next() % 5) as u32 } else { children[(next() as usize) % children.len()] };
                let out = b.on_child_line(child, &l);
                check(&out, false);
                out
            }
            2 => {
                let child = if children.is_empty() { 1 } else { children[(next() as usize) % children.len()] };
                let out = if next() % 2 == 0 { b.on_child_exit(child, Some(1)) } else { b.on_child_spawn_failed(child, "x".into()) };
                check(&out, false);
                out
            }
            _ => {
                let sid = if sids.is_empty() || next() % 7 == 0 { json!("nope") } else { json!(sids[(next() as usize) % sids.len()]) };
                let opt = pick(next(), &[json!("allow"), json!("allow_always"), json!("reject"), json!("zzz"), json!(5)]);
                let pid = pick(next(), &perm_ids);
                let msg = pick(
                    next(),
                    &[
                        json!({"jsonrpc":"2.0","id":step as i64,"method":"initialize","params":{}}),
                        json!({"jsonrpc":"2.0","id":step as i64,"method":"session/new","params":{"cwd":"/w"}}),
                        json!({"jsonrpc":"2.0","id":step as i64,"method":"session/prompt","params":{"sessionId":sid,"prompt":[{"type":"text","text":"x"}]}}),
                        json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":sid}}),
                        json!({"jsonrpc":"2.0","id":step as i64,"method":"session/set_mode","params":{"sessionId":sid,"modeId":pick(next(), &[json!("plan"), json!("auto"), json!("bypassPermissions"), json!("acceptEdits")])}}),
                        json!({"jsonrpc":"2.0","id":step as i64,"method":"session/set_config_option","params":{"sessionId":sid,"configId":"model","value":"haiku"}}),
                        json!({"jsonrpc":"2.0","id":step as i64,"method":"session/close","params":{"sessionId":sid}}),
                        json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":(step as i64) - 1}}),
                        json!({"jsonrpc":"2.0","id":pid.clone(),"result":{"outcome":{"outcome":"selected","optionId":opt}}}),
                        json!({"jsonrpc":"2.0","id":pid.clone(),"result":{"outcome":{"outcome":"cancelled"}}}),
                        json!({"jsonrpc":"2.0","id":pid,"error":{"code":1,"message":"x"}}),
                        json!(null),
                        json!([1, 2]),
                        json!({"id":{"nested":true},"method":7}),
                    ],
                );
                let allowed = msg.get("result").and_then(|r| r.get("outcome")).and_then(|o| o.get("optionId")).and_then(Value::as_str).is_some_and(|o| o.starts_with("allow"));
                let out = b.on_client(msg);
                check(&out, allowed);
                out
            }
        };
        for o in &out {
            match o {
                ClaudeOut::Spawn { child, .. } => children.push(*child),
                ClaudeOut::ToClient(v) => {
                    if let Some(s) = v["result"]["sessionId"].as_str() {
                        sids.push(s.to_string());
                    }
                    if v["method"] == "session/request_permission" {
                        perm_ids.push(v["id"].clone());
                    }
                }
                _ => {}
            }
        }
        if children.len() > 64 {
            children.drain(..32);
        }
        if sids.len() > 64 {
            sids.drain(..32);
        }
        if perm_ids.len() > 64 {
            perm_ids.drain(2..34);
        }
    }
    assert!(b.session_ids().len() <= MAX_SESSIONS);
}

/// A hand-written, redacted copy of what the installed CLI (2.1.329) sent in the live
/// conformance check (ids, paths and account fields replaced): a Write asked, denied.
#[test]
fn replay_of_the_live_write_deny_turn() {
    let mut t = ready();
    let (pid, _) = t.prompt("Create a file named a.txt containing hi");
    let fixture = include_str!("fixtures/cli-2.1.329-write-deny.jsonl").replace("$SID", &t.sid);
    let mut all = Vec::new();
    for line in fixture.lines() {
        let out = t.b.on_child_line(t.child, line);
        if let Some(p) = values(&out).into_iter().find(|v| v["method"] == "session/request_permission") {
            assert_eq!(p["params"]["toolCall"]["toolCallId"], "toolu_W1");
            assert_eq!(p["params"]["toolCall"]["content"][0], json!({"type":"diff","path":"/w/a.txt","newText":"hi\n"}));
            let names: Vec<&str> = p["params"]["options"].as_array().unwrap().iter().map(|o| o["name"].as_str().unwrap()).collect();
            assert_eq!(names, ["Allow once", "Always allow edits of any file without asking, control files included (switches to Auto-edit) for this session", "Deny"]);
            let l = answer(&mut t, &p, selected("reject"));
            assert_eq!(l[0].1["response"]["request_id"], "11111111-aaaa-4bbb-8ccc-000000000001");
            assert_eq!(l[0].1["response"]["response"]["behavior"], "deny");
        }
        all.extend(out);
    }
    let u = updates(&all);
    let calls: Vec<&Value> = u.iter().filter(|u| u["sessionUpdate"] == "tool_call").collect();
    assert_eq!(calls.len(), 1, "one tool call row");
    assert_eq!(calls[0]["kind"], "edit");
    assert_eq!(calls[0]["title"], "Write /w/a.txt");
    let done: Vec<&Value> = u.iter().filter(|u| u["sessionUpdate"] == "tool_call_update").collect();
    assert_eq!(done[0]["status"], "failed");
    assert_eq!(done[0]["content"][0]["content"]["text"], "The user denied this in the editor.");
    let text: String = u.iter().filter(|u| u["sessionUpdate"] == "agent_message_chunk").map(|u| u["content"]["text"].as_str().unwrap()).collect();
    assert_eq!(text, "The write to `a.txt` was declined, so the file was not created.", "streamed once, the complete message suppressed");
    let usage = u.iter().find(|u| u["sessionUpdate"] == "usage_update").unwrap();
    assert_eq!(usage["size"], 1_000_000);
    assert_eq!(response(&all, pid)["result"]["stopReason"], "end_turn");
    assert_eq!(t.b.counters.unknown_messages, 0, "every message type of the live run is known");
}

/// "Always allow" for edits is kept by the bridge for this session (never handed to
/// the CLI), says what it covers, and never covers a control file (by its spelled or its
/// real path), a file outside the folder, or another tool. "Always" for WebFetch says it
/// opens network access.
#[cfg(unix)]
#[test]
fn always_allow_for_edits_is_kept_by_the_bridge_and_never_covers_control_files() {
    let td = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(td.path()).unwrap().join("w");
    for d in ["src", ".git/hooks"] {
        std::fs::create_dir_all(ws.join(d)).unwrap();
    }
    std::fs::write(ws.join(".git/hooks/pre-commit"), "#!/bin/sh\n").unwrap();
    std::os::unix::fs::symlink(ws.join(".git/hooks"), ws.join("src/hooks_link")).unwrap();
    std::os::unix::fs::symlink(ws.join(".git/hooks/pre-commit"), ws.join("src/pc")).unwrap();
    let w = ws.to_string_lossy().into_owned();
    let (mut t, _) = ready_in(cfg(), &w);
    t.prompt("edit things");
    let edit = |rid: &str, tool: &str, path: &str, sugg: Value| {
        json!({"type":"control_request","request_id":rid,"request":{"subtype":"can_use_tool","tool_name":tool,
            "input":{"file_path":path,"old_string":"a","new_string":"b","content":"x"},"tool_use_id":format!("tu-{rid}"),"permission_suggestions":sugg}})
    };
    let edit_rule = json!([{"type":"addRules","rules":[{"toolName":"Edit"}],"behavior":"allow","destination":"userSettings"}]);
    let out = t.cli(edit("r1", "Edit", &format!("{w}/a.txt"), edit_rule));
    let p = perm_request(&out);
    let label = p["params"]["options"][1]["name"].as_str().unwrap().to_string();
    assert!(
        label.contains("every Edit call except control files") && label.contains(".git/") && label.contains("which still ask") && label.contains("for this session (kept by Ferrum)"),
        "{label}"
    );
    let l = answer(&mut t, &p, selected("allow_always"));
    let r = &l[0].1["response"]["response"];
    assert_eq!(r["behavior"], "allow");
    assert!(r.get("updatedPermissions").is_none(), "an edit rule is never handed to the CLI: {r}");
    // covered: allowed by the bridge, no card
    let out = t.cli(edit("r2", "Edit", &format!("{w}/src/b.txt"), json!([])));
    assert!(values(&out).iter().all(|v| v["method"] != "session/request_permission"), "{out:?}");
    let l = lines(&out);
    assert_eq!(l[0].1["response"]["response"]["behavior"], "allow", "{l:?}");
    assert_eq!(t.b.counters.allowed_by_held_rule, 1);
    // never covered: control files (spelled or real), outside, another tool
    let asks = [
        ("Edit", format!("{w}/.git/hooks/pre-commit")),
        ("Edit", format!("{w}/.git/config")),
        ("Edit", format!("{w}/.envrc")),
        ("Edit", format!("{w}/.vscode/tasks.json")),
        ("Edit", format!("{w}/.claude/settings.json")),
        ("Edit", format!("{w}/CLAUDE.md")),
        ("Edit", format!("{w}/.github/workflows/ci.yml")),
        ("Edit", format!("{w}/src/hooks_link/pre-commit")),
        ("Edit", format!("{w}/src/pc")),
        ("Edit", format!("{w}/../outside.txt")),
        ("Edit", "/etc/hosts".to_string()),
        ("Write", format!("{w}/src/c.txt")),
    ];
    for (i, (tool, path)) in asks.iter().enumerate() {
        let out = t.cli(edit(&format!("q{i}"), tool, path, json!([])));
        assert!(values(&out).iter().any(|v| v["method"] == "session/request_permission"), "{tool} {path}: asked");
    }
    assert_eq!(t.b.counters.allowed_by_held_rule, 1);
    // WebFetch: the label says it opens network access
    let (mut t, _) = ready_in(cfg(), &w);
    t.prompt("fetch");
    let out = t.cli(json!({"type":"control_request","request_id":"f1","request":{"subtype":"can_use_tool","tool_name":"WebFetch",
        "input":{"url":"https://example.com","prompt":"x"},"tool_use_id":"tf","permission_suggestions":[{"type":"addRules","rules":[{"toolName":"WebFetch"}],"behavior":"allow","destination":"session"}]}}));
    let label = perm_request(&out)["params"]["options"][1]["name"].as_str().unwrap().to_string();
    assert!(label.ends_with("Network: the agent then fetches from the internet without asking"), "{label}");
}

/// Chat history: `session/resume` of a session of Claude Code's own store starts the CLI
/// with `--resume <that id>` and every launch limit; a bad or open id is refused.
#[test]
fn session_resume_launches_with_resume_and_the_limits() {
    let mut b = ClaudeBridge::new(cfg());
    let init = b.on_client(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}));
    assert!(response(&init, 1)["result"]["agentCapabilities"]["sessionCapabilities"]["resume"].is_object());
    let past = "7318a6b2-839f-4cfd-a3b3-bad96d9f7b71";
    let out = b.on_client(json!({"jsonrpc":"2.0","id":2,"method":"session/resume","params":{"sessionId": past, "cwd":"/w","mcpServers":[]}}));
    let (child, spec) = spawns(&out).pop().expect("spawned");
    let a = args(&spec).join(" ");
    assert!(a.contains(&format!("--resume {past}")) && !a.contains(SID_ARG), "{a}");
    for want in ["--permission-mode manual", "--setting-sources user", "--strict-mcp-config", "disableAllHooks"] {
        assert!(a.contains(want), "{want} missing in {a}");
    }
    let rid = lines(&out).pop().unwrap().1["request_id"].as_str().unwrap().to_string();
    let out = b.on_child_line(child, &json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{}}}).to_string());
    assert_eq!(response(&out, 2)["result"]["sessionId"], past);
    // the same id again, a non-uuid, a path
    for (n, bad) in [(3, past), (4, "../../etc"), (5, "--dangerously-skip-permissions")] {
        let out = b.on_client(json!({"jsonrpc":"2.0","id":n,"method":"session/resume","params":{"sessionId": bad, "cwd":"/w"}}));
        assert!(response(&out, n).get("error").is_some(), "{bad}: {out:?}");
        assert!(spawns(&out).is_empty());
    }
}
