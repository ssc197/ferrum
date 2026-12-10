//! Unit tests of the Codex translator (pure state machine: no process).

use serde_json::{Value, json};

use super::*;

fn client(outs: &[BridgeOut]) -> Vec<Value> {
    outs.iter().filter_map(|o| if let BridgeOut::ToClient(v) = o { Some(v.clone()) } else { None }).collect()
}

fn agent(outs: &[BridgeOut]) -> Vec<Value> {
    outs.iter().filter_map(|o| if let BridgeOut::ToAgent(s) = o { serde_json::from_str(s).ok() } else { None }).collect()
}

/// A bridge through initialize and one session (`thr-1`, cwd `dir`).
fn ready(dir: &Path) -> CodexBridge {
    let mut b = CodexBridge::new(&BridgeOptions::default());
    let init = agent(&b.on_start());
    assert_eq!(init[0]["method"], "initialize");
    assert_eq!(init[0]["params"]["clientInfo"]["name"], "ferrum");
    assert!(init[0].get("jsonrpc").is_none());
    let o = b.on_agent_line(&json!({"id": init[0]["id"], "result": {"userAgent": "ferrum/0.145.0 (Linux; x86_64) x", "codexHome": "/h", "platformFamily": "unix", "platformOs": "linux"}}).to_string());
    assert_eq!(agent(&o), vec![json!({"method": "initialized"})]);
    let o = b.on_client(json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": 1}}));
    let r = &client(&o)[0];
    assert_eq!(r["result"]["agentInfo"]["version"], "0.145.0");
    let o = b.on_client(json!({"jsonrpc": "2.0", "id": 1, "method": "session/new", "params": {"cwd": dir.to_string_lossy(), "mcpServers": []}}));
    let acc = &agent(&o)[0];
    assert_eq!(acc["method"], "account/read");
    let o = b.on_agent_line(&json!({"id": acc["id"], "result": {"account": {"type": "apiKey"}, "requiresOpenaiAuth": true}}).to_string());
    let ts = &agent(&o)[0];
    assert_eq!(ts["method"], "thread/start");
    assert_eq!(ts["params"]["sandbox"], "workspace-write");
    assert_eq!(ts["params"]["approvalPolicy"], "untrusted");
    assert!(ts["params"].get("config").is_none(), "no config overrides");
    let o = b.on_agent_line(&json!({"id": ts["id"], "result": {"thread": {"id": "thr-1", "cliVersion": "0.145.0"}, "model": "m", "modelProvider": "openai", "cwd": dir, "approvalPolicy": "untrusted", "approvalsReviewer": "user", "sandbox": {"type": "workspaceWrite"}}}).to_string());
    let c = client(&o);
    assert_eq!(c.len(), 1, "tested version: no notice");
    assert_eq!(c[0]["result"]["sessionId"], "thr-1");
    assert_eq!(c[0]["result"]["modes"]["currentModeId"], "ask");
    let ids: Vec<&str> = c[0]["result"]["modes"]["availableModes"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["read-only", "ask", "auto-edit", "auto-sandboxed"]);
    b
}

fn prompt(b: &mut CodexBridge, id: i64, text: &str) -> Value {
    let o = b.on_client(json!({"jsonrpc": "2.0", "id": id, "method": "session/prompt", "params": {"sessionId": "thr-1", "prompt": [{"type": "text", "text": text}]}}));
    let ts = agent(&o).remove(0);
    assert_eq!(ts["method"], "turn/start");
    let o = b.on_agent_line(&json!({"id": ts["id"], "result": {"turn": {"id": "turn-1", "items": [], "status": "inProgress"}}}).to_string());
    assert!(o.is_empty());
    ts
}

#[test]
fn versions() {
    assert_eq!(version_from_user_agent("ferrum/0.145.0 (Ubuntu 24.4.0; x86_64) WindowsTerminal (ferrum; 0.1.0)").as_deref(), Some("0.145.0"));
    assert_eq!(version_from_user_agent("garbage"), None);
    assert_eq!(parse_version("0.146.0-alpha.2"), Some((0, 146, 0)));
    assert_eq!(parse_version("x"), None);
}

#[test]
fn streams_text_and_ends_the_turn() {
    let d = tempfile::tempdir().unwrap();
    let mut b = ready(d.path());
    let ts = prompt(&mut b, 5, "hi");
    assert_eq!(ts["params"]["input"][0], json!({"type": "text", "text": "hi", "text_elements": []}));
    assert_eq!(ts["params"]["sandboxPolicy"]["networkAccess"], false);
    let o = b.on_agent_line(r#"{"method":"item/agentMessage/delta","params":{"threadId":"thr-1","turnId":"turn-1","itemId":"m1","delta":"Hel"}}"#);
    assert_eq!(client(&o)[0]["params"]["update"]["sessionUpdate"], "agent_message_chunk");
    // completed message that streamed is not repeated
    let o = b.on_agent_line(r#"{"method":"item/completed","params":{"threadId":"thr-1","turnId":"turn-1","item":{"type":"agentMessage","id":"m1","text":"Hello"}}}"#);
    assert!(o.is_empty());
    // completed message that did not stream is sent whole
    let o = b.on_agent_line(r#"{"method":"item/completed","params":{"threadId":"thr-1","turnId":"turn-1","item":{"type":"agentMessage","id":"m2","text":"Whole"}}}"#);
    assert_eq!(client(&o)[0]["params"]["update"]["content"]["text"], "Whole");
    let o = b.on_agent_line(r#"{"method":"turn/completed","params":{"threadId":"thr-1","turn":{"id":"turn-1","items":[],"status":"completed"}}}"#);
    assert_eq!(client(&o)[0], json!({"jsonrpc": "2.0", "id": 5, "result": {"stopReason": "end_turn"}}));
}

#[test]
fn signed_out_is_auth_required() {
    let mut b = CodexBridge::new(&BridgeOptions::default());
    let init = agent(&b.on_start());
    b.on_agent_line(&json!({"id": init[0]["id"], "result": {"userAgent": "ferrum/0.145.0"}}).to_string());
    let o = b.on_client(json!({"id": 1, "method": "session/new", "params": {"cwd": "/w"}}));
    let acc = &agent(&o)[0];
    let o = b.on_agent_line(&json!({"id": acc["id"], "result": {"account": null, "requiresOpenaiAuth": true}}).to_string());
    let e = &client(&o)[0]["error"];
    assert_eq!(e["code"], codes::AUTH_REQUIRED);
    assert!(e["message"].as_str().unwrap().contains("codex login"));
    assert!(agent(&o).is_empty(), "no thread is started");
}

#[test]
fn untested_version_notice_and_missing_method() {
    let mut b = CodexBridge::new(&BridgeOptions::default());
    let init = agent(&b.on_start());
    b.on_agent_line(&json!({"id": init[0]["id"], "result": {"userAgent": "ferrum/9.0.0"}}).to_string());
    let o = b.on_client(json!({"id": 1, "method": "session/new", "params": {"cwd": "/w"}}));
    let acc = &agent(&o)[0];
    let o = b.on_agent_line(&json!({"id": acc["id"], "error": {"code": -32600, "message": "Invalid request: unknown variant `account/read`"}}).to_string());
    let m = client(&o)[0]["error"]["message"].as_str().unwrap().to_string();
    assert!(m.contains("9.0.0") && m.contains("has not been tested"), "{m}");
}

#[test]
fn approval_ids_kinds_and_deny_by_default() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("a.txt");
    std::fs::write(&f, "one\ntwo\n").unwrap();
    let mut b = ready(d.path());
    prompt(&mut b, 5, "edit");
    let started = json!({"method": "item/started", "params": {"threadId": "thr-1", "turnId": "turn-1", "startedAtMs": 1, "item": {"type": "fileChange", "id": "call-7", "status": "inProgress",
        "changes": [{"path": f, "kind": {"type": "update", "move_path": null}, "diff": "@@ -1,2 +1,2 @@\n one\n-two\n+TWO\n"}]}}});
    let o = b.on_agent_line(&started.to_string());
    let u = &client(&o)[0]["params"]["update"];
    assert_eq!(u["sessionUpdate"], "tool_call");
    assert_eq!(u["kind"], "edit");
    assert_eq!(u["content"][0], json!({"type": "diff", "path": f, "oldText": "one\ntwo\n", "newText": "one\nTWO\n"}));
    let o = b.on_agent_line(r#"{"id":"srv-1","method":"item/fileChange/requestApproval","params":{"threadId":"thr-1","turnId":"turn-1","itemId":"call-7","startedAtMs":2}}"#);
    let c = client(&o);
    assert_eq!(c.len(), 1, "already announced");
    let req = &c[0];
    assert_eq!(req["method"], "session/request_permission");
    assert_eq!(req["params"]["toolCall"]["toolCallId"], "call-7", "the permission is on the item's own tool call");
    assert_eq!(req["params"]["toolCall"]["content"][0]["type"], "diff");
    let kinds: Vec<&str> = req["params"]["options"].as_array().unwrap().iter().map(|o| o["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["allow_once", "allow_always", "reject_once"]);
    assert!(req["params"]["options"][1]["name"].as_str().unwrap().contains("rest of this Codex session"));
    // cancelled outcome -> decline
    let o = b.on_client(json!({"jsonrpc": "2.0", "id": req["id"], "result": {"outcome": {"outcome": "cancelled"}}}));
    assert_eq!(agent(&o)[0], json!({"id": "srv-1", "result": {"decision": "decline"}}));
    // an answer to it again: ignored
    assert!(b.on_client(json!({"id": req["id"], "result": {"outcome": {"outcome": "selected", "optionId": "allow"}}})).is_empty());
    // a command approval answered with an unknown option id -> decline; allow -> accept
    for (answer, want) in [(json!({"outcome": {"outcome": "selected", "optionId": "bogus"}}), "decline"), (json!({"outcome": {"outcome": "selected", "optionId": "allow"}}), "accept"), (json!("garbage"), "decline")] {
        let o = b.on_agent_line(r#"{"id":9,"method":"item/commandExecution/requestApproval","params":{"threadId":"thr-1","turnId":"turn-1","itemId":"cmd-1","startedAtMs":2,"command":"rm -rf x","cwd":"/w"}}"#);
        let req = client(&o).into_iter().find(|v| v["method"] == "session/request_permission").unwrap();
        assert_eq!(req["params"]["toolCall"]["kind"], "execute");
        let o = b.on_client(json!({"id": req["id"], "result": answer}));
        assert_eq!(agent(&o)[0]["result"]["decision"], want);
    }
    // an error answer -> decline
    let o = b.on_agent_line(r#"{"id":10,"method":"item/commandExecution/requestApproval","params":{"threadId":"thr-1","turnId":"turn-1","itemId":"cmd-2","startedAtMs":2,"command":"ls"}}"#);
    let req = client(&o).into_iter().find(|v| v["method"] == "session/request_permission").unwrap();
    let o = b.on_client(json!({"id": req["id"], "error": {"code": -1, "message": "x"}}));
    assert_eq!(agent(&o)[0]["result"]["decision"], "decline");
}

#[test]
fn cancel_answers_pending_approvals_and_interrupts() {
    let d = tempfile::tempdir().unwrap();
    let mut b = ready(d.path());
    prompt(&mut b, 5, "x");
    let o = b.on_agent_line(r#"{"id":3,"method":"item/commandExecution/requestApproval","params":{"threadId":"thr-1","turnId":"turn-1","itemId":"c","startedAtMs":2,"command":"ls"}}"#);
    let req = client(&o).into_iter().find(|v| v["method"] == "session/request_permission").unwrap();
    let o = b.on_client(json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": "thr-1"}}));
    let a = agent(&o);
    assert_eq!(a[0], json!({"id": 3, "result": {"decision": "cancel"}}));
    assert_eq!(a[1]["method"], "turn/interrupt");
    assert_eq!(a[1]["params"], json!({"threadId": "thr-1", "turnId": "turn-1"}));
    // the client's own cancelled answer afterwards is ignored
    assert!(b.on_client(json!({"id": req["id"], "result": {"outcome": {"outcome": "cancelled"}}})).is_empty());
    // approvals arriving after the cancel: cancel
    let o = b.on_agent_line(r#"{"id":4,"method":"item/fileChange/requestApproval","params":{"threadId":"thr-1","turnId":"turn-1","itemId":"f","startedAtMs":2}}"#);
    assert_eq!(agent(&o)[0]["result"]["decision"], "cancel");
    let o = b.on_agent_line(r#"{"method":"turn/completed","params":{"threadId":"thr-1","turn":{"id":"turn-1","items":[],"status":"interrupted"}}}"#);
    assert_eq!(client(&o).last().unwrap()["result"]["stopReason"], "cancelled");
}

#[test]
fn unknown_requests_are_refused_and_notifications_counted() {
    let d = tempfile::tempdir().unwrap();
    let mut b = ready(d.path());
    let o = b.on_agent_line(r#"{"id":77,"method":"item/tool/call","params":{}}"#);
    assert!(agent(&o)[0]["error"].is_object());
    let o = b.on_agent_line(r#"{"id":78,"method":"brand/new","params":{}}"#);
    assert!(agent(&o)[0]["error"].is_object());
    b.on_agent_line(r#"{"method":"brand/newNotification","params":{}}"#);
    b.on_agent_line(r#"{"method":"remoteControl/status/changed","params":{}}"#);
    b.on_agent_line("not json");
    b.on_agent_line(r#"{"id":12345,"result":{}}"#);
    assert_eq!(b.counters.unknown_requests, 2);
    assert_eq!(b.counters.unknown_notifications, 1);
    assert_eq!(b.counters.ignored_notifications, 1);
    assert_eq!(b.counters.invalid_lines, 1);
    assert_eq!(b.counters.unexpected_responses, 1);
}

#[test]
fn exit_mid_turn_is_an_error() {
    let d = tempfile::tempdir().unwrap();
    let mut b = ready(d.path());
    prompt(&mut b, 5, "x");
    b.on_agent_line(r#"{"method":"item/started","params":{"threadId":"thr-1","turnId":"turn-1","item":{"type":"commandExecution","id":"c1","command":"sleep 9","cwd":"/w","commandActions":[],"status":"inProgress"}}}"#);
    let o = b.on_agent_exit(Some(3));
    let c = client(&o);
    assert_eq!(c[0]["params"]["update"]["status"], "failed");
    let e = &c[1];
    assert_eq!(e["id"], 5);
    assert!(e["error"]["message"].as_str().unwrap().contains("exit code 3"));
    let o = b.on_client(json!({"id": 9, "method": "session/prompt", "params": {"sessionId": "thr-1", "prompt": []}}));
    assert!(client(&o)[0]["error"].is_object());
}

#[test]
fn a_sub_agent_row_is_marked_with_its_state() {
    let d = tempfile::tempdir().unwrap();
    let mut b = ready(d.path());
    prompt(&mut b, 5, "x");
    let item = |method: &str, ty: &str, id: &str, status: &str| json!({"method": method, "params": {"threadId": "thr-1", "turnId": "turn-1", "item": {"type": ty, "id": id, "status": status}}}).to_string();
    for (ty, id, end, state, shown) in [("collabAgentToolCall", "s1", "completed", "done", "completed"), ("subAgentActivity", "s2", "failed", "failed", "failed")] {
        let o = b.on_agent_line(&item("item/started", ty, id, "inProgress"));
        let u = &client(&o)[0]["params"]["update"];
        assert_eq!((u["title"].as_str(), u["status"].as_str()), (Some("Sub-agent"), Some("in_progress")));
        assert_eq!(u["_meta"]["ferrum"]["subagent"], json!({"state": "running", "stoppable": false}));
        let o = b.on_agent_line(&item("item/completed", ty, id, end));
        let u = &client(&o)[0]["params"]["update"];
        assert_eq!(u["status"], shown);
        assert_eq!(u["_meta"]["ferrum"]["subagent"], json!({"state": state, "stoppable": false}));
    }
    // no other row carries the mark
    let o = b.on_agent_line(&json!({"method": "item/started", "params": {"threadId": "thr-1", "turnId": "turn-1", "item": {"type": "webSearch", "id": "w1", "query": "q"}}}).to_string());
    assert!(client(&o)[0]["params"]["update"].get("_meta").is_none());
}

/// A sub-agent still running when its turn ends (stopped or not) ends as stopped with it.
#[test]
fn a_running_sub_agent_row_ends_stopped_with_its_turn() {
    let d = tempfile::tempdir().unwrap();
    let mut b = ready(d.path());
    prompt(&mut b, 5, "x");
    b.on_agent_line(&json!({"method": "item/started", "params": {"threadId": "thr-1", "turnId": "turn-1", "item": {"type": "collabAgentToolCall", "id": "s1", "status": "inProgress"}}}).to_string());
    b.on_agent_line(&json!({"method": "item/started", "params": {"threadId": "thr-1", "turnId": "turn-1", "item": {"type": "webSearch", "id": "w1", "query": "q"}}}).to_string());
    let o = b.on_agent_line(r#"{"method":"turn/completed","params":{"threadId":"thr-1","turn":{"id":"turn-1","items":[],"status":"interrupted"}}}"#);
    let c = client(&o);
    let s1 = c.iter().find(|m| m["params"]["update"]["toolCallId"] == "s1").expect("the sub-agent row is closed");
    assert_eq!(s1["params"]["update"]["_meta"]["ferrum"]["subagent"], json!({"state": "stopped", "stoppable": false}), "{s1}");
    let w1 = c.iter().find(|m| m["params"]["update"]["toolCallId"] == "w1").unwrap();
    assert!(w1["params"]["update"].get("_meta").is_none(), "{w1}");
}

#[test]
fn command_output_streams_and_completes() {
    let d = tempfile::tempdir().unwrap();
    let mut b = ready(d.path());
    prompt(&mut b, 5, "x");
    let o = b.on_agent_line(r#"{"method":"item/started","params":{"threadId":"thr-1","turnId":"turn-1","item":{"type":"commandExecution","id":"c1","command":"echo hi","cwd":"/w","commandActions":[],"status":"inProgress"}}}"#);
    let u = &client(&o)[0]["params"]["update"];
    assert_eq!((u["kind"].as_str(), u["rawInput"]["command"].as_str()), (Some("execute"), Some("echo hi")));
    assert!(b.on_agent_line(r#"{"method":"item/commandExecution/outputDelta","params":{"threadId":"thr-1","turnId":"turn-1","itemId":"c1","delta":"h"}}"#).is_empty(), "coalesced");
    let o = b.on_agent_line(r#"{"method":"item/commandExecution/outputDelta","params":{"threadId":"thr-1","turnId":"turn-1","itemId":"c1","delta":"i\n"}}"#);
    assert_eq!(client(&o)[0]["params"]["update"]["content"][0]["content"]["text"], "hi\n");
    let o = b.on_agent_line(r#"{"method":"item/completed","params":{"threadId":"thr-1","turnId":"turn-1","item":{"type":"commandExecution","id":"c1","command":"echo hi","cwd":"/w","commandActions":[],"status":"completed","aggregatedOutput":"hi\n","exitCode":0}}}"#);
    let u = &client(&o)[0]["params"]["update"];
    assert_eq!(u["status"], "completed");
    assert_eq!(u["content"][0]["content"]["text"], "hi\n(exit code 0)");
}

#[test]
fn plans_reasoning_usage() {
    let d = tempfile::tempdir().unwrap();
    let mut b = ready(d.path());
    prompt(&mut b, 5, "x");
    let o = b.on_agent_line(r#"{"method":"turn/plan/updated","params":{"threadId":"thr-1","turnId":"turn-1","plan":[{"step":"a","status":"completed"},{"step":"b","status":"inProgress"}]}}"#);
    let u = &client(&o)[0]["params"]["update"];
    assert_eq!(u["entries"][1], json!({"content": "b", "priority": "medium", "status": "in_progress"}));
    let o = b.on_agent_line(r#"{"method":"item/reasoning/summaryTextDelta","params":{"threadId":"thr-1","turnId":"turn-1","itemId":"r","delta":"think","summaryIndex":0}}"#);
    assert_eq!(client(&o)[0]["params"]["update"]["sessionUpdate"], "agent_thought_chunk");
    let o = b.on_agent_line(r#"{"method":"item/reasoning/summaryTextDelta","params":{"threadId":"thr-1","turnId":"turn-1","itemId":"r","delta":"more","summaryIndex":1}}"#);
    assert_eq!(client(&o)[0]["params"]["update"]["content"]["text"], "\n\nmore");
    let o = b.on_agent_line(r#"{"method":"thread/tokenUsage/updated","params":{"threadId":"thr-1","turnId":"turn-1","tokenUsage":{"last":{"totalTokens":10},"total":{"totalTokens":20},"modelContextWindow":1000}}}"#);
    assert_eq!(client(&o)[0]["params"]["update"], json!({"sessionUpdate": "usage_update", "used": 10, "size": 1000}));
}

#[test]
fn unified_diffs() {
    let old = "a\nb\nc\nd\n";
    assert_eq!(apply_unified(old, "@@ -2,2 +2,2 @@\n b\n-c\n+C\n", false).as_deref(), Some("a\nb\nC\nd\n"));
    assert_eq!(apply_unified("a\nb\nC\nd\n", "@@ -2,2 +2,2 @@\n b\n-c\n+C\n", true).as_deref(), Some(old));
    // wrong line numbers: found by search; headers skipped
    assert_eq!(apply_unified(old, "--- a/x\n+++ b/x\n@@ -9,1 +9,1 @@\n-d\n+D\n", false).as_deref(), Some("a\nb\nc\nD\n"));
    // no newline at end
    assert_eq!(apply_unified("x", "@@ -1 +1 @@\n-x\n\\ No newline at end of file\n+y\n\\ No newline at end of file\n", false).as_deref(), Some("y"));
    // new file
    assert_eq!(apply_unified("", "@@ -0,0 +1,2 @@\n+hi\n+there\n", false).as_deref(), Some("hi\nthere\n"));
    // mismatch
    assert_eq!(apply_unified(old, "@@ -1,1 +1,1 @@\n-zzz\n+y\n", false), None);
}

/// Random native lines and client messages: the translator never panics and never
/// answers an approval with anything but decline / cancel unless the client selected an
/// allow option.
#[test]
fn fuzz_never_panics_never_allows() {
    let d = tempfile::tempdir().unwrap();
    let seeds: Vec<String> = vec![
        r#"{"id":1,"method":"item/commandExecution/requestApproval","params":{"threadId":"thr-1","turnId":"turn-1","itemId":"c","startedAtMs":2,"command":"ls"}}"#.into(),
        r#"{"id":"s","method":"item/fileChange/requestApproval","params":{"threadId":"thr-1","turnId":"turn-1","itemId":"f","startedAtMs":2}}"#.into(),
        r#"{"id":2,"method":"applyPatchApproval","params":{"conversationId":"thr-1","callId":"p","fileChanges":{"/x":{"type":"update","unified_diff":"@@ -1 +1 @@\n-a\n+b\n"}}}}"#.into(),
        r#"{"id":3,"method":"execCommandApproval","params":{"conversationId":"thr-1","callId":"e","command":["ls"],"cwd":"/","parsedCmd":[]}}"#.into(),
        r#"{"method":"item/started","params":{"threadId":"thr-1","turnId":"turn-1","item":{"type":"fileChange","id":"f","status":"inProgress","changes":[{"path":"a","kind":{"type":"update"},"diff":"@@\n-x\n+y"}]}}}"#.into(),
        r#"{"method":"item/commandExecution/outputDelta","params":{"threadId":"thr-1","turnId":"turn-1","itemId":"c","delta":"out\n"}}"#.into(),
        r#"{"method":"turn/completed","params":{"threadId":"thr-1","turn":{"id":"turn-1","items":[],"status":"failed","error":{"message":"m"}}}}"#.into(),
        r#"{"method":"item/agentMessage/delta","params":{"threadId":"thr-1","turnId":"turn-1","itemId":"m","delta":"é"}}"#.into(),
        r#"{"method":"serverRequest/resolved","params":{"threadId":"thr-1","requestId":1}}"#.into(),
        r#"{"id":4,"result":{"turn":{"id":"turn-1"}}}"#.into(),
    ];
    let mut rng = crate::util::XorShift::new(0xc0de);
    for round in 0..300 {
        let mut b = ready(d.path());
        prompt(&mut b, 5, "x");
        let mut perm_ids: Vec<Value> = Vec::new();
        for step in 0..60 {
            let mut line = seeds[rng.below(seeds.len())].clone().into_bytes();
            for _ in 0..rng.below(6) {
                if line.is_empty() {
                    break;
                }
                let i = rng.below(line.len());
                match rng.below(3) {
                    0 => line[i] = b"{}[]\":,0a-\\"[rng.below(11)],
                    1 => {
                        line.remove(i);
                    }
                    _ => line.truncate(i),
                }
            }
            let line = String::from_utf8_lossy(&line).into_owned();
            let outs = b.on_agent_line(&line);
            for a in agent(&outs) {
                if let Some(dec) = a.get("result").and_then(|r| r.get("decision")) {
                    assert!(matches!(dec.as_str(), Some("decline" | "cancel" | "abort")) || dec["denied"]["rejection"].is_string(), "round {round} step {step}: allowed without the user: {a} after {line}");
                }
                if let Some(p) = a.get("result").and_then(|r| r.get("permissions")) {
                    assert_eq!(p, &json!({}));
                }
            }
            for c in client(&outs) {
                if c["method"] == "session/request_permission" {
                    perm_ids.push(c["id"].clone());
                }
            }
            // the client answers some prompts with junk / cancelled / reject
            if !perm_ids.is_empty() && rng.below(3) == 0 {
                let id = perm_ids.remove(rng.below(perm_ids.len()));
                let ans = match rng.below(4) {
                    0 => json!({"id": id, "result": {"outcome": {"outcome": "cancelled"}}}),
                    1 => json!({"id": id, "result": {"outcome": {"outcome": "selected", "optionId": "deny"}}}),
                    2 => json!({"id": id, "result": 42}),
                    _ => json!({"id": id, "error": {"code": 1}}),
                };
                for a in agent(&b.on_client(ans)) {
                    let dec = &a["result"]["decision"];
                    assert!(dec == "decline" || dec["denied"]["rejection"].is_string(), "{a}");
                }
            }
            if rng.below(40) == 0 {
                b.on_client(json!({"method": "session/cancel", "params": {"sessionId": "thr-1"}}));
            }
        }
        b.on_agent_exit(None);
    }
    // pure random bytes
    let mut b = ready(d.path());
    for _ in 0..3000 {
        let len = rng.below(200);
        let bytes: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
        let outs = b.on_agent_line(&String::from_utf8_lossy(&bytes));
        assert!(agent(&outs).iter().all(|a| a.get("result").and_then(|r| r.get("decision")).is_none()));
    }
}

/// An argv command keeps its argument boundaries (shell-quoted for display, argv in
/// rawInput).
#[test]
fn argv_commands_keep_their_boundaries() {
    let d = tempfile::tempdir().unwrap();
    let mut b = ready(d.path());
    prompt(&mut b, 5, "x");
    let o = b.on_agent_line(r#"{"id":"x1","method":"execCommandApproval","params":{"conversationId":"thr-1","callId":"c1","command":["rm","-rf","my dir","it's"],"cwd":"/w","parsedCmd":[]}}"#);
    let req = client(&o).into_iter().find(|v| v["method"] == "session/request_permission").unwrap();
    assert_eq!(req["params"]["toolCall"]["title"], "Run rm -rf 'my dir' 'it'\\''s'");
    assert_eq!(req["params"]["toolCall"]["rawInput"]["command"], json!(["rm", "-rf", "my dir", "it's"]));
    assert_eq!(quote_argv(&["".into(), "a b".into(), "x=1".into()]), "'' 'a b' x=1");
}

/// Safety-relevant notifications Ferrum does not act on are shown once.
#[test]
fn safety_notifications_are_shown_once() {
    let d = tempfile::tempdir().unwrap();
    let mut b = ready(d.path());
    let w = r#"{"method":"windows/worldWritableWarning","params":{"extraCount":2,"failedScan":false,"samplePaths":["C:\\Users\\Public"]}}"#;
    let o = b.on_agent_line(w);
    assert!(client(&o)[0]["params"]["update"]["title"].as_str().unwrap().contains("writable by everyone"), "{o:?}");
    assert!(b.on_agent_line(w).is_empty(), "once");
    let r = r#"{"method":"item/autoApprovalReview/started","params":{"threadId":"thr-1","turnId":"t","reviewId":"r","startedAtMs":1,"action":{},"review":{}}}"#;
    assert!(client(&b.on_agent_line(r))[0]["params"]["update"]["title"].as_str().unwrap().contains("auto-review"));
    assert!(b.on_agent_line(r).is_empty());
    // the families Ferrum does not use: ignored and counted
    let before = b.counters.ignored_notifications;
    b.on_agent_line(r#"{"method":"thread/realtime/started","params":{}}"#);
    b.on_agent_line(r#"{"method":"fuzzyFileSearch/sessionUpdated","params":{}}"#);
    b.on_agent_line(r#"{"method":"externalAgentConfig/import/progress","params":{}}"#);
    assert_eq!(b.counters.ignored_notifications, before + 3);
}

/// The diffs of one turn read at most the turn's budget; beyond it the patch is shown
/// as sent, labelled.
#[test]
fn file_reads_have_a_turn_budget() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("big.txt"), "x\n".repeat(2 << 20)).unwrap(); // 4 MiB
    let mut b = ready(d.path());
    prompt(&mut b, 5, "x");
    let (mut read, mut refused) = (0, 0);
    for i in 0..10 {
        let l = json!({"method":"item/started","params":{"threadId":"thr-1","turnId":"turn-1","item":{"type":"fileChange","id":format!("f{i}"),"status":"inProgress",
            "changes":[{"path":"big.txt","kind":{"type":"delete"},"diff":""}]}}});
        let s = client(&b.on_agent_line(&l.to_string()))[0].to_string();
        if s.contains("file not read") {
            refused += 1;
            assert!(s.contains("budget"), "{}", &s[..s.len().min(400)]);
        } else {
            read += 1;
        }
    }
    assert_eq!((read, refused), (8, 2), "32 MiB per turn");
}

/// At completion without a pre-read (first seen completed) the diff is only un-applied
/// from the changed file, never applied to it again.
#[test]
fn completed_changes_are_only_unapplied() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("a.txt"), "a\na\n").unwrap(); // already changed
    let mut b = ready(d.path());
    prompt(&mut b, 5, "x");
    let l = json!({"method":"item/completed","params":{"threadId":"thr-1","turnId":"turn-1","item":{"type":"fileChange","id":"f1","status":"completed",
        "changes":[{"path":"a.txt","kind":{"type":"update","move_path":null},"diff":"@@ -1 +1,2 @@\n a\n+a\n"}]}}});
    let u = client(&b.on_agent_line(&l.to_string()))[0]["params"]["update"].clone();
    assert_eq!(u["content"][0]["oldText"], "a\n");
    assert_eq!(u["content"][0]["newText"], "a\na\n");
    assert!(u.to_string().contains("reconstructed by Ferrum"));
}

/// A mode chosen while a turn runs applies from the next turn/start.
#[test]
fn mode_change_mid_turn_applies_to_the_next_turn_start() {
    let d = tempfile::tempdir().unwrap();
    let mut b = ready(d.path());
    prompt(&mut b, 5, "x");
    b.on_client(json!({"jsonrpc":"2.0","id":9,"method":"session/set_mode","params":{"sessionId":"thr-1","modeId":"read-only"}}));
    b.on_agent_line(r#"{"method":"turn/completed","params":{"threadId":"thr-1","turn":{"id":"turn-1","items":[],"status":"completed"}}}"#);
    let ts = prompt(&mut b, 6, "y");
    assert_eq!(ts["params"]["sandboxPolicy"]["type"], "readOnly");
    assert_eq!(ts["params"]["approvalPolicy"], "on-request");
}

/// A session-wide approval never covers a control file: changes to `.git/hooks`,
/// `.envrc`, agent configuration (or with a write root) get no "for the rest of this
/// session" option, and choosing it anyway is a decline.
#[test]
fn no_session_approval_for_changes_to_control_files() {
    let d = tempfile::tempdir().unwrap();
    let mut b = ready(d.path());
    prompt(&mut b, 5, "edit");
    for (i, rel) in [".git/hooks/pre-commit", ".envrc", ".claude/settings.json", "src/ok.rs"].iter().enumerate() {
        let f = d.path().join(rel);
        let started = json!({"method": "item/started", "params": {"threadId": "thr-1", "turnId": "turn-1", "startedAtMs": 1, "item": {"type": "fileChange", "id": format!("c{i}"), "status": "inProgress",
            "changes": [{"path": f, "kind": {"type": "add"}, "diff": "x\n"}]}}});
        b.on_agent_line(&started.to_string());
        let o = b.on_agent_line(&json!({"id": format!("s{i}"), "method": "item/fileChange/requestApproval", "params": {"threadId": "thr-1", "turnId": "turn-1", "itemId": format!("c{i}"), "startedAtMs": 2}}).to_string());
        let req = client(&o).into_iter().find(|v| v["method"] == "session/request_permission").unwrap();
        let kinds: Vec<&str> = req["params"]["options"].as_array().unwrap().iter().map(|o| o["kind"].as_str().unwrap()).collect();
        if *rel == "src/ok.rs" {
            assert_eq!(kinds, ["allow_once", "allow_always", "reject_once"], "{rel}");
            continue;
        }
        assert_eq!(kinds, ["allow_once", "reject_once"], "{rel}: no session approval");
        let o = b.on_client(json!({"id": req["id"], "result": {"outcome": {"outcome": "selected", "optionId": "allow-session"}}}));
        assert_eq!(agent(&o)[0]["result"]["decision"], "decline", "{rel}");
    }
}

// ---------------------------------------------------------------- the effort picker

fn eff(level: &str) -> Value {
    json!({"reasoningEffort": level, "description": format!("{level} effort")})
}

/// The models of an effort test: `gpt-a` (low / medium / high, default medium), `gpt-b` (low /
/// medium), `gpt-c` (no effort fields at all, as an older Codex lists it).
fn effort_models() -> Value {
    json!([
        {"id": "gpt-a", "model": "gpt-a", "displayName": "A", "hidden": false, "isDefault": true, "supportedReasoningEfforts": [eff("low"), eff("medium"), eff("high")], "defaultReasoningEffort": "medium"},
        {"id": "gpt-b", "model": "gpt-b", "displayName": "B", "hidden": false, "isDefault": false, "supportedReasoningEfforts": [eff("low"), eff("medium")], "defaultReasoningEffort": "low"},
        {"id": "gpt-c", "model": "gpt-c", "displayName": "C", "hidden": false, "isDefault": false}
    ])
}

/// [`ready`] with `thread/start` answering `model` and `model/list` answering `models`;
/// also returns the `config_option_update` the model list produced.
fn ready_models(dir: &Path, model: &str, models: Value) -> (CodexBridge, Value) {
    let mut b = CodexBridge::new(&BridgeOptions::default());
    let init = agent(&b.on_start());
    b.on_agent_line(&json!({"id": init[0]["id"], "result": {"userAgent": "ferrum/0.145.0 (Linux; x86_64) x", "codexHome": "/h", "platformFamily": "unix", "platformOs": "linux"}}).to_string());
    b.on_client(json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": 1}}));
    let o = b.on_client(json!({"jsonrpc": "2.0", "id": 1, "method": "session/new", "params": {"cwd": dir.to_string_lossy(), "mcpServers": []}}));
    let acc = agent(&o).remove(0);
    let o = b.on_agent_line(&json!({"id": acc["id"], "result": {"account": {"type": "apiKey"}, "requiresOpenaiAuth": true}}).to_string());
    let ts = agent(&o).remove(0);
    let o = b.on_agent_line(&json!({"id": ts["id"], "result": {"thread": {"id": "thr-1", "cliVersion": "0.145.0"}, "model": model, "modelProvider": "openai", "cwd": dir}}).to_string());
    let list = agent(&o).into_iter().find(|v| v["method"] == "model/list").expect("model/list asked");
    let o = b.on_agent_line(&json!({"id": list["id"], "result": {"data": models, "nextCursor": null}}).to_string());
    let upd = client(&o).into_iter().find(|v| v["params"]["update"]["sessionUpdate"] == "config_option_update").expect("an options update");
    (b, upd["params"]["update"]["configOptions"].clone())
}

fn effort_option(opts: &Value) -> Option<Value> {
    opts.as_array()?.iter().find(|o| o["id"] == "effort").cloned()
}

fn pick(b: &mut CodexBridge, id: i64, option: &str, value: &str) -> Vec<Value> {
    client(&b.on_client(json!({"jsonrpc": "2.0", "id": id, "method": "session/set_config_option", "params": {"sessionId": "thr-1", "configId": option, "value": value}})))
}

#[test]
fn effort_option_from_the_models_own_list() {
    let d = tempfile::tempdir().unwrap();
    let (_b, opts) = ready_models(d.path(), "gpt-a", effort_models());
    let o = effort_option(&opts).expect("an effort option");
    assert_eq!(o["name"], "Effort");
    assert_eq!(o["currentValue"], "default");
    let vals: Vec<&str> = o["options"].as_array().unwrap().iter().map(|v| v["value"].as_str().unwrap()).collect();
    assert_eq!(vals, ["default", "low", "medium", "high"]);
    assert_eq!(o["options"][0]["name"], "Default");
    assert_eq!(opts[0]["id"], "model", "the model option stays first");
}

#[test]
fn effort_option_absent_without_levels() {
    let d = tempfile::tempdir().unwrap();
    // the current model lists none
    let (_b, opts) = ready_models(d.path(), "gpt-c", effort_models());
    assert_eq!(effort_option(&opts), None);
    assert_eq!(opts.as_array().unwrap().len(), 1);
    // the fields are missing everywhere (an older Codex), or empty
    let plain = json!([{"id": "gpt-a", "model": "gpt-a", "displayName": "A", "hidden": false, "isDefault": true}]);
    let (_b, opts) = ready_models(d.path(), "gpt-a", plain);
    assert_eq!(effort_option(&opts), None);
    let empty = json!([{"id": "gpt-a", "model": "gpt-a", "displayName": "A", "hidden": false, "isDefault": true, "supportedReasoningEfforts": []}]);
    let (_b, opts) = ready_models(d.path(), "gpt-a", empty);
    assert_eq!(effort_option(&opts), None);
}

#[test]
fn a_picked_effort_goes_with_turn_start_and_default_sends_no_field() {
    let d = tempfile::tempdir().unwrap();
    let (mut b, _) = ready_models(d.path(), "gpt-a", effort_models());
    let ts = prompt(&mut b, 5, "x");
    assert!(ts["params"].get("effort").is_none(), "no effort until one is chosen");
    let r = pick(&mut b, 6, "effort", "high");
    assert_eq!(effort_option(&r[0]["result"]["configOptions"]).unwrap()["currentValue"], "high");
    b.on_agent_line(&json!({"method": "turn/completed", "params": {"threadId": "thr-1", "turn": {"id": "turn-1", "items": [], "status": "completed"}}}).to_string());
    let ts = prompt(&mut b, 7, "y");
    assert_eq!(ts["params"]["effort"], "high");
    b.on_agent_line(&json!({"method": "turn/completed", "params": {"threadId": "thr-1", "turn": {"id": "turn-1", "items": [], "status": "completed"}}}).to_string());
    // Default after a pick: never the word "default"; the model's own default level
    // (Codex keeps a level for "subsequent turns")
    pick(&mut b, 8, "effort", "default");
    let ts = prompt(&mut b, 9, "z");
    assert_eq!(ts["params"]["effort"], "medium");
    b.on_agent_line(&json!({"method": "turn/completed", "params": {"threadId": "thr-1", "turn": {"id": "turn-1", "items": [], "status": "completed"}}}).to_string());
    let ts = prompt(&mut b, 10, "w");
    assert!(ts["params"].get("effort").is_none(), "settled on Default: no field");
}

#[test]
fn an_effort_the_model_does_not_list_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let (mut b, _) = ready_models(d.path(), "gpt-b", effort_models());
    let r = pick(&mut b, 5, "effort", "high");
    assert_eq!(r[0]["error"]["code"], codes::INVALID_PARAMS);
    let r = pick(&mut b, 6, "effort", "default");
    assert!(r[0].get("error").is_none());
    let ts = prompt(&mut b, 7, "x");
    assert!(ts["params"].get("effort").is_none());
}

#[test]
fn a_model_change_falls_back_when_the_effort_is_unsupported() {
    let d = tempfile::tempdir().unwrap();
    let (mut b, _) = ready_models(d.path(), "gpt-a", effort_models());
    pick(&mut b, 4, "effort", "high");
    assert_eq!(prompt(&mut b, 5, "w")["params"]["effort"], "high");
    b.on_agent_line(&json!({"method": "turn/completed", "params": {"threadId": "thr-1", "turn": {"id": "turn-1", "items": [], "status": "completed"}}}).to_string());
    let r = pick(&mut b, 6, "model", "gpt-b");
    let o = effort_option(&r[0]["result"]["configOptions"]).expect("gpt-b lists levels");
    assert_eq!(o["currentValue"], "default");
    let vals: Vec<&str> = o["options"].as_array().unwrap().iter().map(|v| v["value"].as_str().unwrap()).collect();
    assert_eq!(vals, ["default", "low", "medium"]);
    // the level is gone, not parked: back on the first model it is Default too
    let back = pick(&mut b, 61, "model", "gpt-a");
    assert_eq!(effort_option(&back[0]["result"]["configOptions"]).unwrap()["currentValue"], "default");
    pick(&mut b, 62, "model", "gpt-b");
    // the first turn after: not `high`; the new model's own default (the old level had been sent)
    let ts = prompt(&mut b, 7, "x");
    assert_ne!(ts["params"]["effort"], "high");
    assert_eq!(ts["params"]["effort"], "low");
    b.on_agent_line(&json!({"method": "turn/completed", "params": {"threadId": "thr-1", "turn": {"id": "turn-1", "items": [], "status": "completed"}}}).to_string());
    // a supported level survives a model change
    pick(&mut b, 8, "effort", "medium");
    let r = pick(&mut b, 9, "model", "gpt-a");
    assert_eq!(effort_option(&r[0]["result"]["configOptions"]).unwrap()["currentValue"], "medium");
    // a model without levels: no option
    let r = pick(&mut b, 10, "model", "gpt-c");
    assert_eq!(effort_option(&r[0]["result"]["configOptions"]), None);
}

/// A model with efforts but no usable `defaultReasoningEffort`: after a level was sent,
/// Default cannot be restored, so the chip stays on the last sent level and one info notice
/// says why; the turn keeps sending that level.
#[test]
fn default_without_a_default_effort_keeps_the_last_sent_level_and_says_so() {
    let d = tempfile::tempdir().unwrap();
    let models = json!([{"id": "gpt-d", "model": "gpt-d", "displayName": "D", "hidden": false, "isDefault": true, "supportedReasoningEfforts": [eff("low"), eff("high")]}]);
    let (mut b, _) = ready_models(d.path(), "gpt-d", models);
    // nothing sent yet: Default is simply no override
    let r = pick(&mut b, 4, "effort", "default");
    assert_eq!(effort_option(&r[0]["result"]["configOptions"]).unwrap()["currentValue"], "default");
    assert!(r.iter().all(|v| v["params"]["update"]["sessionUpdate"] != "notice"));
    pick(&mut b, 5, "effort", "high");
    assert_eq!(prompt(&mut b, 6, "x")["params"]["effort"], "high");
    b.on_agent_line(&json!({"method": "turn/completed", "params": {"threadId": "thr-1", "turn": {"id": "turn-1", "items": [], "status": "completed"}}}).to_string());
    let r = pick(&mut b, 7, "effort", "default");
    let res = r.iter().find(|v| v["id"] == 7).unwrap();
    assert_eq!(effort_option(&res["result"]["configOptions"]).unwrap()["currentValue"], "high");
    let notes: Vec<&Value> = r.iter().filter(|v| v["params"]["update"]["sessionUpdate"] == "notice").collect();
    assert_eq!(notes.len(), 1, "{r:?}");
    assert_eq!(notes[0]["params"]["update"]["severity"], "info");
    assert_eq!(notes[0]["params"]["update"]["title"], "This model reports no default effort, so Default cannot be restored; the effort stays at high.");
    assert_eq!(prompt(&mut b, 8, "y")["params"]["effort"], "high");
}
