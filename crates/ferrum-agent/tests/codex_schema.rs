//! Bridge invariant: every message the Codex bridge can send to `codex app-server`
//! is valid against the generated 0.145 schema (the minimal schema files are copied into
//! `tests/fixtures/codex-0.145/`: schema only, no account data). Table-driven: each row
//! drives the pure bridge to one answer or request and checks it.

use std::path::Path;

use ferrum_agent::bridge::codex::CodexBridge;
use ferrum_agent::bridge::{Bridge, BridgeOptions, BridgeOut};
use serde_json::{Value, json};

// ------------------------------------------------------------------ a minimal validator

/// The JSON-schema keywords these files use: `$ref` (local `#/definitions/…`), `type`
/// (one or a list), `enum`, `oneOf`, `anyOf`, `allOf`, `properties`, `required`,
/// `additionalProperties` (false or a schema), `items`, `minimum`. `format`,
/// `description`, `title`, `default` are annotations.
fn valid(root: &Value, s: &Value, v: &Value) -> Result<(), String> {
    if let Some(r) = s.get("$ref").and_then(Value::as_str) {
        let name = r.strip_prefix("#/definitions/").ok_or(format!("unsupported ref {r}"))?;
        return valid(root, &root["definitions"][name], v);
    }
    if let Some(t) = s.get("type") {
        let types: Vec<&str> = match t {
            Value::String(x) => vec![x.as_str()],
            Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
            _ => vec![],
        };
        let ok = types.iter().any(|t| match *t {
            "string" => v.is_string(),
            "boolean" => v.is_boolean(),
            "integer" => v.is_i64() || v.is_u64(),
            "number" => v.is_number(),
            "object" => v.is_object(),
            "array" => v.is_array(),
            "null" => v.is_null(),
            _ => false,
        });
        if !ok {
            return Err(format!("{v} is not of type {t}"));
        }
    }
    if let Some(e) = s.get("enum").and_then(Value::as_array)
        && !e.contains(v)
    {
        return Err(format!("{v} not in {e:?}"));
    }
    if let Some(m) = s.get("minimum").and_then(Value::as_f64)
        && v.as_f64().is_some_and(|x| x < m)
    {
        return Err(format!("{v} < {m}"));
    }
    if let Some(all) = s.get("allOf").and_then(Value::as_array) {
        for x in all {
            valid(root, x, v)?;
        }
    }
    if let Some(any) = s.get("anyOf").and_then(Value::as_array)
        && !any.iter().any(|x| valid(root, x, v).is_ok())
    {
        return Err(format!("{v} matches none of anyOf"));
    }
    if let Some(one) = s.get("oneOf").and_then(Value::as_array) {
        let n = one.iter().filter(|x| valid(root, x, v).is_ok()).count();
        if n != 1 {
            return Err(format!("{v} matches {n} of oneOf"));
        }
    }
    if let Some(o) = v.as_object() {
        let props = s.get("properties").and_then(Value::as_object);
        for r in s.get("required").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
            if !o.contains_key(r) {
                return Err(format!("missing required `{r}` in {v}"));
            }
        }
        for (k, x) in o {
            match props.and_then(|p| p.get(k)) {
                Some(ps) => valid(root, ps, x).map_err(|e| format!("{k}: {e}"))?,
                None => match s.get("additionalProperties") {
                    Some(Value::Bool(false)) => return Err(format!("unexpected `{k}` in {v}")),
                    Some(a @ Value::Object(_)) => valid(root, a, x)?,
                    _ => {}
                },
            }
        }
    }
    if let (Some(items), Some(a)) = (s.get("items"), v.as_array()) {
        for x in a {
            valid(root, items, x)?;
        }
    }
    Ok(())
}

fn schema(file: &str) -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex-0.145").join(file);
    serde_json::from_str(&std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))).unwrap()
}

fn check(file: &str, v: &Value) {
    let s = schema(file);
    if let Err(e) = valid(&s, &s, v) {
        panic!("{file}: {e}\n{v}");
    }
}

#[test]
fn the_validator_rejects_what_the_old_bridge_sent() {
    // the legacy deny as the string "denied"
    let s = schema("ExecCommandApprovalResponse.json");
    assert!(valid(&s, &s, &json!({"decision": "denied"})).is_err());
    assert!(valid(&s, &s, &json!({"decision": {"denied": {"rejection": "no"}}})).is_ok());
    assert!(valid(&s, &s, &json!({"decision": "approved", "extra": 1})).is_ok(), "additional properties allowed at the top");
    let s = schema("CommandExecutionRequestApprovalResponse.json");
    assert!(valid(&s, &s, &json!({"decision": "denied"})).is_err());
}

// ------------------------------------------------------------------ the bridge, driven

fn agent_lines(out: &[BridgeOut]) -> Vec<Value> {
    out.iter().filter_map(|o| if let BridgeOut::ToAgent(l) = o { serde_json::from_str(l).ok() } else { None }).collect()
}
fn client_msgs(out: &[BridgeOut]) -> Vec<Value> {
    out.iter().filter_map(|o| if let BridgeOut::ToClient(v) = o { Some(v.clone()) } else { None }).collect()
}

/// A bridge through the handshake and a running turn; every native line it sent so far.
fn running(cwd: &Path, mode: &str) -> (CodexBridge, Vec<Value>) {
    let mut b = CodexBridge::new(&BridgeOptions::default());
    let mut sent = agent_lines(&b.on_start());
    sent.extend(agent_lines(&b.on_agent_line(&json!({"id":0,"result":{"userAgent":"ferrum/0.145.0 (x)"}}).to_string())));
    b.on_client(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}));
    sent.extend(agent_lines(&b.on_client(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":cwd}}))));
    sent.extend(agent_lines(&b.on_agent_line(&json!({"id":1,"result":{"account":{"type":"chatgpt"},"requiresOpenaiAuth":true}}).to_string())));
    sent.extend(agent_lines(&b.on_agent_line(&json!({"id":2,"result":{"thread":{"id":"th1"}}}).to_string())));
    if mode != "ask" {
        b.on_client(json!({"jsonrpc":"2.0","id":4,"method":"session/set_mode","params":{"sessionId":"th1","modeId":mode}}));
    }
    sent.extend(agent_lines(&b.on_client(json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":"th1","prompt":[{"type":"text","text":"x"}]}}))));
    let turn_id = sent.iter().find(|l| l["method"] == "turn/start").map(|l| l["id"].clone()).expect("turn/start");
    b.on_agent_line(&json!({"id":turn_id,"result":{"turn":{"id":"tu1"}}}).to_string());
    (b, sent)
}

#[test]
fn every_request_the_bridge_sends_is_schema_valid() {
    let dir = tempfile::tempdir().unwrap();
    for mode in ["read-only", "ask", "auto-edit", "auto-sandboxed"] {
        let (mut b, mut sent) = running(dir.path(), mode);
        b.on_client(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"th1"}}));
        sent.extend(agent_lines(&b.on_client(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"th1"}}))));
        let (_, more) = running(dir.path(), mode);
        sent.extend(more);
        // cancel before the turn id is known, then the id arrives: the interrupt
        let mut b2 = running(dir.path(), mode).0;
        sent.extend(agent_lines(&b2.on_client(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"th1"}}))));
        let mut seen = std::collections::BTreeSet::new();
        for l in &sent {
            let Some(m) = l.get("method").and_then(Value::as_str) else { continue };
            seen.insert(m.to_string());
            let file = match m {
                "initialize" => "InitializeParams.json",
                "account/read" => "GetAccountParams.json",
                "thread/start" => "ThreadStartParams.json",
                "turn/start" => "TurnStartParams.json",
                "turn/interrupt" => "TurnInterruptParams.json",
                "skills/list" => "SkillsListParams.json",
                "model/list" => "ModelListParams.json",
                "initialized" => continue, // a notification without params
                other => panic!("an unchecked method: {other}"),
            };
            check(file, l.get("params").unwrap_or(&json!({})));
            assert!(l.get("jsonrpc").is_none(), "Codex's JSONL omits jsonrpc: {l}");
        }
        assert!(["initialize", "account/read", "thread/start", "turn/start"].iter().all(|m| seen.contains(*m)), "{seen:?}");
    }
    // the interrupt, once the turn id is known
    let (mut b, _) = running(dir.path(), "ask");
    let out = b.on_client(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"th1"}}));
    let i = agent_lines(&out).into_iter().find(|l| l["method"] == "turn/interrupt").expect("interrupt");
    check("TurnInterruptParams.json", &i["params"]);
}

/// One server request, answered with `answer` (an ACP outcome; `None` = session/cancel).
fn answer_of(method: &str, params: Value, answer: Option<Value>) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let (mut b, _) = running(dir.path(), "ask");
    // `$CWD`: the session's folder (a session approval is offered only for files inside it)
    let params: Value = serde_json::from_str(&params.to_string().replace("$CWD", &dir.path().to_string_lossy())).unwrap();
    let out = b.on_agent_line(&json!({"id":"srv-1","method":method,"params":params}).to_string());
    let direct: Vec<Value> = agent_lines(&out).into_iter().filter(|l| l["id"] == "srv-1").collect();
    if let Some(d) = direct.into_iter().next() {
        return d;
    }
    let perm = client_msgs(&out).into_iter().find(|v| v["method"] == "session/request_permission").unwrap_or_else(|| panic!("{method}: no prompt: {out:?}"));
    let out = match answer {
        Some(a) => b.on_client(json!({"jsonrpc":"2.0","id":perm["id"],"result":a})),
        None => b.on_client(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"th1"}})),
    };
    agent_lines(&out).into_iter().find(|l| l["id"] == "srv-1").unwrap_or_else(|| panic!("{method}: no answer"))
}

#[test]
fn every_answer_the_bridge_can_send_is_schema_valid() {
    let exec = json!({"conversationId":"th1","callId":"c1","command":["ls","-la"],"cwd":"/","parsedCmd":[]});
    let patch = json!({"conversationId":"th1","callId":"c2","fileChanges":{"$CWD/a.txt":{"type":"add","content":"x"}}});
    let cmd = json!({"threadId":"th1","turnId":"tu1","itemId":"i1","startedAtMs":1,"command":"ls","cwd":"/"});
    let file = json!({"threadId":"th1","turnId":"tu1","itemId":"i2","startedAtMs":1});
    let sel = |o: &str| Some(json!({"outcome":{"outcome":"selected","optionId":o}}));
    let cancelled = Some(json!({"outcome":{"outcome":"cancelled"}}));
    let rows: Vec<(&str, Value, Option<Value>, &str, Value)> = vec![
        ("execCommandApproval", exec.clone(), sel("allow"), "ExecCommandApprovalResponse.json", json!("approved")),
        ("execCommandApproval", exec.clone(), sel("allow-session"), "ExecCommandApprovalResponse.json", json!("approved_for_session")),
        ("execCommandApproval", exec.clone(), sel("deny"), "ExecCommandApprovalResponse.json", json!({"denied":{"rejection":"The user denied this in the editor."}})),
        ("execCommandApproval", exec.clone(), cancelled.clone(), "ExecCommandApprovalResponse.json", json!({"denied":{"rejection":"The user denied this in the editor."}})),
        ("execCommandApproval", exec.clone(), None, "ExecCommandApprovalResponse.json", json!("abort")),
        ("execCommandApproval", json!({"conversationId":"nope","callId":"c1","command":["ls"],"cwd":"/","parsedCmd":[]}), None, "ExecCommandApprovalResponse.json", json!({"denied":{"rejection":"The user denied this in the editor."}})),
        ("applyPatchApproval", patch.clone(), sel("allow"), "ApplyPatchApprovalResponse.json", json!("approved")),
        ("applyPatchApproval", patch.clone(), sel("allow-session"), "ApplyPatchApprovalResponse.json", json!("approved_for_session")),
        ("applyPatchApproval", patch.clone(), sel("deny"), "ApplyPatchApprovalResponse.json", json!({"denied":{"rejection":"The user denied this in the editor."}})),
        ("applyPatchApproval", patch.clone(), None, "ApplyPatchApprovalResponse.json", json!("abort")),
        ("item/commandExecution/requestApproval", cmd.clone(), sel("allow"), "CommandExecutionRequestApprovalResponse.json", json!("accept")),
        ("item/commandExecution/requestApproval", cmd.clone(), sel("allow-session"), "CommandExecutionRequestApprovalResponse.json", json!("acceptForSession")),
        ("item/commandExecution/requestApproval", cmd.clone(), sel("deny"), "CommandExecutionRequestApprovalResponse.json", json!("decline")),
        ("item/commandExecution/requestApproval", cmd.clone(), sel("bogus"), "CommandExecutionRequestApprovalResponse.json", json!("decline")),
        ("item/commandExecution/requestApproval", cmd.clone(), None, "CommandExecutionRequestApprovalResponse.json", json!("cancel")),
        ("item/fileChange/requestApproval", file.clone(), sel("allow"), "FileChangeRequestApprovalResponse.json", json!("accept")),
        ("item/fileChange/requestApproval", file.clone(), sel("allow-session"), "FileChangeRequestApprovalResponse.json", json!("acceptForSession")),
        ("item/fileChange/requestApproval", file.clone(), sel("deny"), "FileChangeRequestApprovalResponse.json", json!("decline")),
        ("item/fileChange/requestApproval", file.clone(), None, "FileChangeRequestApprovalResponse.json", json!("cancel")),
    ];
    for (method, params, answer, schema_file, want) in rows {
        let a = answer_of(method, params, answer.clone());
        assert_eq!(a["result"]["decision"], want, "{method} {answer:?}: {a}");
        check(schema_file, &a["result"]);
    }
    // answered without a prompt
    let a = answer_of("mcpServer/elicitation/request", json!({"threadId":"th1","serverName":"s","message":"m"}), None);
    check("McpServerElicitationRequestResponse.json", &a["result"]);
    let a = answer_of("item/permissions/requestApproval", json!({"threadId":"th1","turnId":"tu1","itemId":"p1"}), None);
    check("PermissionsRequestApprovalResponse.json", &a["result"]);
    // refused requests: a JSON-RPC error body
    for m in ["item/tool/call", "item/tool/requestUserInput", "account/chatgptAuthTokens/refresh", "attestation/generate", "some/futureRequest"] {
        let a = answer_of(m, json!({"threadId":"th1"}), None);
        check("JSONRPCErrorError.json", &a["error"]);
        assert!(a.get("result").is_none(), "{m}: never an approval: {a}");
    }
}

/// The slash commands' requests (`skills/list`, a skill's `skill` input,
/// `thread/compact/start`, `review/start` both targets, `account/rateLimits/read` without
/// params) are valid against the 0.145 schema.
#[test]
fn slash_command_requests_are_schema_valid() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = CodexBridge::new(&BridgeOptions::default());
    b.on_start();
    b.on_agent_line(&json!({"id":0,"result":{"userAgent":"ferrum/0.145.0 (x)"}}).to_string());
    b.on_client(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}));
    b.on_client(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":dir.path()}}));
    b.on_agent_line(&json!({"id":1,"result":{"account":{"type":"chatgpt"},"requiresOpenaiAuth":true}}).to_string());
    let sent = agent_lines(&b.on_agent_line(&json!({"id":2,"result":{"thread":{"id":"th1"}}}).to_string()));
    let sl = sent.iter().find(|l| l["method"] == "skills/list").expect("skills/list");
    check("SkillsListParams.json", &sl["params"]);
    b.on_agent_line(&json!({"id":sl["id"],"result":{"data":[{"cwd":dir.path(),"errors":[],"skills":[{"name":"pdf","description":"d","path":"/s/pdf/SKILL.md","scope":"user","enabled":true}]}]}}).to_string());
    let mut n = 10;
    let mut prompt = |b: &mut CodexBridge, text: &str| {
        n += 1;
        let out = agent_lines(&b.on_client(json!({"jsonrpc":"2.0","id":n,"method":"session/prompt","params":{"sessionId":"th1","prompt":[{"type":"text","text":text}]}})));
        let l = out.into_iter().next().expect("a request");
        // the turn ends so the next prompt is taken
        b.on_agent_line(&json!({"method":"turn/completed","params":{"threadId":"th1","turn":{"id":"t","status":"completed"}}}).to_string());
        l
    };
    let skill = prompt(&mut b, "/pdf fill it");
    assert_eq!(skill["method"], "turn/start");
    assert_eq!(skill["params"]["input"][0]["type"], "skill");
    check("TurnStartParams.json", &skill["params"]);
    let compact = prompt(&mut b, "/compact");
    assert_eq!(compact["method"], "thread/compact/start");
    check("ThreadCompactStartParams.json", &compact["params"]);
    for text in ["/review", "/review the parser only"] {
        let r = prompt(&mut b, text);
        assert_eq!(r["method"], "review/start");
        check("ReviewStartParams.json", &r["params"]);
    }
    let u = agent_lines(&b.on_client(json!({"jsonrpc":"2.0","id":99,"method":"_ferrum/command","params":{"sessionId":"th1","command":"usage"}})));
    assert_eq!(u[0]["method"], "account/rateLimits/read");
}

/// The chat's note: a `systemPrompt` append becomes `thread/start`'s
/// `developerInstructions`, valid against the schema; any other mode sends nothing, and
/// `baseInstructions` (which would replace Codex's own) never.
#[test]
fn the_note_s_thread_start_is_schema_valid() {
    let start = |sp: Value| {
        let mut b = CodexBridge::new(&BridgeOptions::default());
        b.on_start();
        b.on_agent_line(&json!({"id":0,"result":{"userAgent":"ferrum/0.145.0 (x)"}}).to_string());
        b.on_client(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}));
        b.on_client(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":"/w","systemPrompt":sp}}));
        let sent = agent_lines(&b.on_agent_line(&json!({"id":1,"result":{"account":{"type":"chatgpt"},"requiresOpenaiAuth":true}}).to_string()));
        sent.into_iter().find(|l| l["method"] == "thread/start").expect("thread/start")["params"].clone()
    };
    let p = start(json!({"mode": "append", "content": [{"type": "text", "text": "a note"}, {"type": "image", "data": "x"}, {"type": "text", "text": "more"}]}));
    check("ThreadStartParams.json", &p);
    assert_eq!(p["developerInstructions"], "a note\nmore");
    assert!(p.get("baseInstructions").is_none() && p.get("config").is_none());
    for sp in [json!({"mode": "replace", "content": [{"type": "text", "text": "a note"}]}), json!({"content": [{"type": "text", "text": "a note"}]}), json!({"mode": "append", "content": [{"type": "text", "text": "  "}]}), json!({"mode": "append", "content": [{"type": "text", "text": "x".repeat(65 << 10)}]})] {
        let p = start(sp);
        check("ThreadStartParams.json", &p);
        assert!(p.get("developerInstructions").is_none() && p.get("baseInstructions").is_none(), "{p}");
    }
}
