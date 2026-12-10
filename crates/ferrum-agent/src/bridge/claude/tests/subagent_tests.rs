//! Subagents: the launching call's marker and state, the task messages, the parent link of
//! a subagent's calls and text, results of cycles Claude Code starts by itself, eviction,
//! stopping one subagent.

use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

/// A ready bridge whose clock the test sets.
fn ready_clock() -> (T, Arc<AtomicU64>) {
    let now = Arc::new(AtomicU64::new(1000));
    let n = now.clone();
    let mut c = cfg();
    c.clock = subagents::Clock(Arc::new(move || n.load(Ordering::SeqCst)));
    (ready_with(c).0, now)
}

fn launch(id: &str, input: Value) -> Value {
    json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":format!("m-{id}"),"content":[{"type":"tool_use","id":id,"name":"Agent","input":input}]}})
}

fn explore(id: &str) -> Value {
    launch(id, json!({"description":"Explore","prompt":"look around","subagent_type":"Explore"}))
}

fn task(subtype: &str, body: Value) -> Value {
    let mut v = json!({"type":"system","subtype":subtype});
    for (k, x) in body.as_object().unwrap() {
        v[k] = x.clone();
    }
    v
}

fn started(task_id: &str, tool_use: &str, background: bool) -> Value {
    task("task_started", json!({"task_id":task_id,"tool_use_id":tool_use,"description":"Explore","subagent_type":"Explore","prompt":"look around","is_backgrounded":background,"task_type":"local_agent"}))
}

fn tool_result(id: &str, text: &str, structured: Option<Value>) -> Value {
    let mut v = json!({"type":"user","parent_tool_use_id":null,"message":{"content":[{"type":"tool_result","tool_use_id":id,"content":text}]}});
    if let Some(s) = structured {
        v["tool_use_result"] = s;
    }
    v
}

const LAUNCH_TEXT: &str = "Async agent launched successfully. agentId: a1 (internal ID - do not mention to user).";

fn async_launched(id: &str) -> Value {
    tool_result(id, LAUNCH_TEXT, Some(json!({"status":"async_launched","agentId":"a1","description":"Explore","prompt":"look around","outputFile":"/tmp/x/a1.output"})))
}

fn marker(u: &Value) -> &Value {
    &u["_meta"]["ferrum"]["subagent"]
}

fn of<'a>(u: &'a [Value], id: &str) -> Vec<&'a Value> {
    u.iter().filter(|x| x["toolCallId"] == id).collect()
}

fn ok_result() -> Value {
    json!({"type":"result","subtype":"success","is_error":false,"stop_reason":"end_turn"})
}

#[test]
fn a_launch_is_marked_and_a_foreground_one_ends_with_its_result() {
    let (mut t, now) = ready_clock();
    t.prompt("x");
    let out = t.cli(explore("task1"));
    let u = updates(&out);
    assert_eq!(u.len(), 1);
    assert_eq!((&u[0]["sessionUpdate"], &u[0]["kind"], &u[0]["title"]), (&json!("tool_call"), &json!("think"), &json!("Subagent: Explore")));
    assert_eq!(
        marker(&u[0]),
        &json!({"state":"running","background":false,"endUnknown":false,"startedMs":1000,"description":"Explore","prompt":"look around","subagentType":"Explore"})
    );
    now.store(1500, Ordering::SeqCst);
    let out = t.cli(tool_result("task1", "found it", Some(json!({"status":"completed","agentId":"a1","content":[{"type":"text","text":"found it"}],"totalToolUseCount":2}))));
    let u = updates(&out);
    assert_eq!(u.len(), 1);
    assert_eq!(u[0]["status"], "completed");
    assert_eq!(u[0]["content"][0]["content"]["text"], "found it");
    assert_eq!((&marker(&u[0])["state"], &marker(&u[0])["endedMs"], &marker(&u[0])["taskId"]), (&json!("done"), &json!(1500), &json!("a1")));
    // no structured result and no task message (an older CLI): the result is the end, as before
    t.cli(launch("task2", json!({"description":"Old","prompt":"p"})));
    let u = updates(&t.cli(tool_result("task2", "done text", None)));
    assert_eq!((&u[0]["status"], &marker(&u[0])["state"]), (&json!("completed"), &json!("done")));
    assert_eq!(u[0]["content"][0]["content"]["text"], "done text");
    // a failed one
    t.cli(launch("task3", json!({"description":"Bad","prompt":"p"})));
    let mut failed = tool_result("task3", "it broke", None);
    failed["message"]["content"][0]["is_error"] = json!(true);
    let u = updates(&t.cli(failed));
    assert_eq!((&u[0]["status"], &marker(&u[0])["state"]), (&json!("failed"), &json!("failed")));
    // the older tool name is a launch too; a tool of another name is not
    let u = updates(&t.cli(json!({"type":"assistant","message":{"id":"m9","content":[
        {"type":"tool_use","id":"task4","name":"Task","input":{"description":"T","prompt":"p"}},
        {"type":"tool_use","id":"r1","name":"Read","input":{"file_path":"/w/a"}}]}})));
    assert_eq!(marker(&u[0])["state"], "running");
    assert!(u[1].get("_meta").is_none(), "{}", u[1]);
}

#[test]
fn a_background_launch_stays_running_and_its_launch_text_never_reaches_the_client() {
    let (mut t, now) = ready_clock();
    let (pid, _) = t.prompt("x");
    t.cli(explore("task1"));
    let u = updates(&t.cli(started("a1", "task1", false)));
    assert_eq!(u.len(), 1, "{u:?}");
    assert_eq!((&u[0]["sessionUpdate"], &u[0]["toolCallId"]), (&json!("tool_call_update"), &json!("task1")));
    assert_eq!((&marker(&u[0])["taskId"], &marker(&u[0])["state"], &marker(&u[0])["background"]), (&json!("a1"), &json!("running"), &json!(false)));
    assert!(u[0].get("status").is_none(), "nothing ended");
    let out = t.cli(async_launched("task1"));
    let u = updates(&out);
    assert_eq!(u.len(), 1);
    assert_eq!(u[0]["status"], "in_progress", "the launching call is not finished");
    assert!(u[0].get("content").is_none() && u[0].get("rawOutput").is_none(), "{}", u[0]);
    assert_eq!((&marker(&u[0])["background"], &marker(&u[0])["state"]), (&json!(true), &json!("running")));
    let all = serde_json::to_string(&values(&out)).unwrap();
    assert!(!all.contains("Async agent launched") && !all.contains("do not mention") && !all.contains("a1.output"), "{all}");
    // the turn ends; the subagent keeps running
    let out = t.cli(ok_result());
    assert_eq!(response(&out, pid)["result"]["stopReason"], "end_turn");
    assert!(of(&updates(&out), "task1").is_empty());
    // progress
    let u = updates(&t.cli(task("task_progress", json!({"task_id":"a1","usage":{"total_tokens":900,"tool_uses":3,"duration_ms":1200},"last_tool_name":"Grep","summary":"Reading the parser"}))));
    assert_eq!(marker(&u[0])["progress"], json!({"toolUses":3,"lastTool":"Grep","summary":"Reading the parser"}));
    assert!(u[0].get("status").is_none());
    // the same progress again: nothing to tell
    assert!(updates(&t.cli(task("task_progress", json!({"task_id":"a1","usage":{"tool_uses":3},"last_tool_name":"Grep","summary":"Reading the parser"})))).is_empty());
    // its end: the notification; the terminal patch after it is a duplicate
    now.store(4000, Ordering::SeqCst);
    let u = updates(&t.cli(task("task_notification", json!({"task_id":"a1","tool_use_id":"task1","status":"completed","summary":"All done","output_file":"/tmp/x/a1.output"}))));
    assert_eq!(u.len(), 1);
    assert_eq!((&u[0]["status"], &marker(&u[0])["state"], &marker(&u[0])["endedMs"]), (&json!("completed"), &json!("done"), &json!(4000)));
    assert!(!u[0].to_string().contains("a1.output"));
    assert!(updates(&t.cli(task("task_updated", json!({"task_id":"a1","patch":{"status":"completed","end_time":5}})))).is_empty());
    assert!(updates(&t.cli(task("task_notification", json!({"task_id":"a1","status":"failed"})))).is_empty(), "the first end stays");
}

#[test]
fn the_terminal_patch_ends_a_background_subagent_when_it_comes_first() {
    for (patch, state, status) in [("completed", "done", "completed"), ("failed", "failed", "failed"), ("killed", "stopped", "failed")] {
        let (mut t, _) = ready_clock();
        t.prompt("x");
        t.cli(explore("task1"));
        t.cli(started("a1", "task1", true));
        t.cli(async_launched("task1"));
        for p in ["pending", "running", "paused", "weird"] {
            let u = updates(&t.cli(task("task_updated", json!({"task_id":"a1","patch":{"status":p}}))));
            assert!(u.is_empty(), "{p}: {u:?}");
        }
        let u = updates(&t.cli(task("task_updated", json!({"task_id":"a1","patch":{"status":patch,"end_time":9}}))));
        assert_eq!((&u[0]["status"], &marker(&u[0])["state"]), (&json!(status), &json!(state)), "{patch}");
        assert!(updates(&t.cli(task("task_notification", json!({"task_id":"a1","status":"completed"})))).is_empty(), "a later notification is ignored");
    }
}

#[test]
fn background_is_known_from_the_task_messages_too() {
    // `is_backgrounded` of the start: a result without a structured status is not the end
    let (mut t, _) = ready_clock();
    t.prompt("x");
    t.cli(explore("task1"));
    let u = updates(&t.cli(started("a1", "task1", true)));
    assert_eq!(marker(&u[0])["background"], true);
    let out = t.cli(tool_result("task1", LAUNCH_TEXT, None));
    let u = updates(&out);
    assert_eq!((&u[0]["status"], &marker(&u[0])["state"]), (&json!("in_progress"), &json!("running")));
    assert!(!serde_json::to_string(&values(&out)).unwrap().contains("Async agent"));
    // a patch moves a running foreground subagent to the background
    let (mut t, _) = ready_clock();
    t.prompt("x");
    t.cli(explore("task1"));
    t.cli(started("a1", "task1", false));
    let u = updates(&t.cli(task("task_updated", json!({"task_id":"a1","patch":{"is_backgrounded":true}}))));
    assert_eq!((&marker(&u[0])["background"], &marker(&u[0])["state"]), (&json!(true), &json!("running")));
    assert!(u[0].get("status").is_none());
    let u = updates(&t.cli(tool_result("task1", "backgrounded", None)));
    assert_eq!(marker(&u[0])["state"], "running");
    // without any task message: the structured status alone, the task id from `agentId`
    let (mut t, _) = ready_clock();
    t.prompt("x");
    t.cli(explore("task1"));
    let u = updates(&t.cli(async_launched("task1")));
    assert_eq!((&marker(&u[0])["background"], &marker(&u[0])["taskId"]), (&json!(true), &json!("a1")));
    let u = updates(&t.cli(task("task_notification", json!({"task_id":"a1","status":"stopped"}))));
    assert_eq!((&u[0]["toolCallId"], &u[0]["status"], &marker(&u[0])["state"]), (&json!("task1"), &json!("failed"), &json!("stopped")));
}

#[test]
fn a_remote_launch_is_in_the_background_with_no_end_to_wait_for() {
    let (mut t, _) = ready_clock();
    t.prompt("x");
    t.cli(explore("task1"));
    let out = t.cli(tool_result("task1", "Remote agent launched (internal).", Some(json!({"status":"remote_launched","sessionUrl":"https://example.invalid/s"}))));
    let u = updates(&out);
    assert_eq!(u[0]["status"], "completed", "the launching call itself is over");
    assert_eq!((&marker(&u[0])["state"], &marker(&u[0])["background"], &marker(&u[0])["endUnknown"]), (&json!("running"), &json!(true), &json!(true)));
    assert!(u[0].get("content").is_none());
    assert!(!serde_json::to_string(&values(&out)).unwrap().contains("Remote agent launched"));
}

#[test]
fn other_task_types_stale_runs_and_malformed_task_messages_change_nothing() {
    let (mut t, _) = ready_clock();
    t.prompt("x");
    let before = t.b.counters.ignored_system;
    // a background shell command is not a subagent
    assert!(t.cli(task("task_started", json!({"task_id":"sh1","tool_use_id":"bash1","description":"npm test","task_type":"local_bash"}))).is_empty());
    assert!(t.cli(task("task_progress", json!({"task_id":"sh1","usage":{"tool_uses":1}}))).is_empty());
    assert!(t.cli(task("task_updated", json!({"task_id":"sh1","patch":{"status":"completed"}}))).is_empty());
    assert!(t.cli(task("task_notification", json!({"task_id":"sh1","tool_use_id":"bash1","status":"completed"}))).is_empty());
    assert!(t.cli(task("task_started", json!({"task_id":"wf1","task_type":"local_workflow"}))).is_empty());
    assert!(t.cli(task("task_started", json!({"task_id":"rm1","task_type":"remote_agent"}))).is_empty());
    assert_eq!(t.b.counters.ignored_system, before + 6);
    // malformed: no id, wrong types, no patch
    for bad in [
        task("task_started", json!({"tool_use_id":"x"})),
        task("task_started", json!({"task_id":7})),
        task("task_progress", json!({"task_id":"nobody","usage":"lots"})),
        task("task_updated", json!({"task_id":"nobody"})),
        task("task_notification", json!({"task_id":{"a":1},"status":["completed"]})),
        task("background_tasks_changed", json!({"tasks":"none"})),
        task("background_tasks_changed", json!({"tasks":[1,{"task_id":"nobody"},null]})),
        task("session_state_changed", json!({"state":"idle"})),
    ] {
        assert!(t.cli(bad.clone()).is_empty(), "{bad}");
    }
    // a task without a task type is a subagent; frames of a run older than the shown one are dropped
    t.cli(explore("task1"));
    let mut s = started("a1", "task1", true);
    s.as_object_mut().unwrap().remove("task_type");
    s["run_id"] = json!("run-1");
    assert_eq!(marker(&updates(&t.cli(s))[0])["taskId"], "a1");
    t.cli(async_launched("task1"));
    // the same agent under a new launching call: a new run
    t.cli(explore("task2"));
    let mut s2 = started("a1", "task2", true);
    s2["run_id"] = json!("run-2");
    let u = updates(&t.cli(s2));
    assert_eq!((&u[0]["toolCallId"], &marker(&u[0])["state"]), (&json!("task1"), &json!("done")), "the earlier call does not stay running");
    assert_eq!((&u[1]["toolCallId"], &marker(&u[1])["state"]), (&json!("task2"), &json!("running")));
    let old = t.b.counters.ignored_system;
    assert!(t.cli(task("task_notification", json!({"task_id":"a1","run_id":"run-1","status":"failed"}))).is_empty(), "the old run's frame");
    assert!(t.cli(task("task_progress", json!({"task_id":"a1","run_id":"run-1","usage":{"tool_uses":9}}))).is_empty());
    assert_eq!(t.b.counters.ignored_system, old + 2);
    let u = updates(&t.cli(task("task_notification", json!({"task_id":"a1","run_id":"run-2","status":"completed"}))));
    assert_eq!((&u[0]["toolCallId"], &marker(&u[0])["state"]), (&json!("task2"), &json!("done")));
    // the list of background tasks marks a listed subagent as in the background, and ends none
    t.cli(explore("task3"));
    t.cli(started("a3", "task3", false));
    let u = updates(&t.cli(task("background_tasks_changed", json!({"tasks":[{"task_id":"a3","task_type":"local_agent"},{"task_id":"sh1","task_type":"local_bash"}]}))));
    assert_eq!((&u[0]["toolCallId"], &marker(&u[0])["background"], &marker(&u[0])["state"]), (&json!("task3"), &json!(true), &json!("running")));
    assert!(updates(&t.cli(task("background_tasks_changed", json!({"tasks":[]})))).is_empty(), "leaving the list is not an end");
}

#[test]
fn the_task_table_is_bounded_and_drops_ended_tasks_first() {
    let (mut t, _) = ready_clock();
    t.prompt("x");
    t.cli(explore("keep"));
    t.cli(started("running-one", "keep", true));
    t.cli(async_launched("keep"));
    for i in 0..600 {
        let id = format!("t{i}");
        t.cli(task("task_started", json!({"task_id":id,"description":"d".repeat(10_000),"prompt":"p".repeat(100_000),"subagent_type":"s".repeat(5000)})));
        t.cli(task("task_updated", json!({"task_id":id,"patch":{"status":"completed"}})));
    }
    let (tasks, launches, bytes) = t.b.subagent_counts(&t.sid);
    assert!(tasks <= subagents::MAX_TASKS && launches <= subagents::MAX_TASKS, "{tasks} {launches}");
    assert!(bytes < subagents::MAX_TASKS * 12_000, "texts are capped: {bytes}");
    // the running one survived every drop
    let u = updates(&t.cli(task("task_notification", json!({"task_id":"running-one","status":"completed"}))));
    assert_eq!((&u[0]["toolCallId"], &marker(&u[0])["state"]), (&json!("keep"), &json!("done")));
}

#[test]
fn a_subagents_calls_and_text_carry_its_launching_call() {
    let (mut t, _) = ready_clock();
    t.prompt("x");
    t.cli(json!({"type":"assistant","message":{"id":"m1","content":[
        {"type":"tool_use","id":"task1","name":"Agent","input":{"description":"One","prompt":"p"}},
        {"type":"tool_use","id":"task2","name":"Agent","input":{"description":"Two","prompt":"p"}}]}}));
    t.cli(started("a1", "task1", false));
    let parent = |u: &Value| u["_meta"]["claudeCode"]["parentToolUseId"].clone();
    // three streams at once: the main agent's and one per subagent
    let start = |mid: &str, p: Value| json!({"type":"stream_event","parent_tool_use_id":p,"event":{"type":"message_start","message":{"id":mid}}});
    let delta = |p: Value, d: Value| json!({"type":"stream_event","parent_tool_use_id":p,"event":{"type":"content_block_delta","index":0,"delta":d}});
    for (mid, p) in [("s1", json!("task1")), ("main1", json!(null)), ("s2", json!("task2"))] {
        assert!(t.cli(start(mid, p)).is_empty());
    }
    let u = updates(&t.cli(delta(json!("task1"), json!({"type":"text_delta","text":"sub one "}))));
    assert_eq!((&u[0]["sessionUpdate"], &u[0]["messageId"], parent(&u[0])), (&json!("agent_message_chunk"), &json!("s1"), json!("task1")));
    let u = updates(&t.cli(delta(json!(null), json!({"type":"text_delta","text":"main "}))));
    assert_eq!((&u[0]["sessionUpdate"], &u[0]["messageId"]), (&json!("agent_message_chunk"), &json!("main1")));
    assert!(u[0].get("_meta").is_none(), "the main agent's text has no parent");
    let u = updates(&t.cli(delta(json!("task2"), json!({"type":"thinking_delta","thinking":"hm"}))));
    assert_eq!((&u[0]["sessionUpdate"], &u[0]["messageId"], parent(&u[0])), (&json!("agent_thought_chunk"), &json!("s2"), json!("task2")));
    // the complete message of subagent one: its streamed text is not sent again, its tool call is
    // a step (no flat mark), and its result names the parent as well
    let out = t.cli(json!({"type":"assistant","parent_tool_use_id":"task1","message":{"id":"s1","content":[
        {"type":"text","text":"sub one "},{"type":"tool_use","id":"sub1","name":"Grep","input":{"pattern":"main"}}]}}));
    let u = updates(&out);
    assert_eq!(u.len(), 1, "{u:?}");
    assert_eq!((&u[0]["toolCallId"], &u[0]["title"], parent(&u[0])), (&json!("sub1"), &json!("Search for main"), json!("task1")));
    let u = updates(&t.cli(json!({"type":"user","parent_tool_use_id":"task1","message":{"content":[{"type":"tool_result","tool_use_id":"sub1","content":"src/main.rs"}]}})));
    assert_eq!((&u[0]["status"], parent(&u[0])), (&json!("completed"), json!("task1")));
    // text that was not streamed is sent whole, as the subagent's message; thinking as its thought
    let u = updates(&t.cli(json!({"type":"assistant","parent_tool_use_id":"task2","message":{"id":"s9","content":[
        {"type":"thinking","thinking":"deep"},{"type":"text","text":"answer two"}]}})));
    assert_eq!((&u[0]["sessionUpdate"], parent(&u[0])), (&json!("agent_thought_chunk"), json!("task2")));
    assert_eq!((&u[1]["sessionUpdate"], &u[1]["content"]["text"], parent(&u[1])), (&json!("agent_message_chunk"), &json!("answer two"), json!("task2")));
    // the main agent's stream was not disturbed by the subagents' messages
    let u = updates(&t.cli(delta(json!(null), json!({"type":"text_delta","text":"agent"}))));
    assert_eq!(u[0]["messageId"], "main1");
    let u = updates(&t.cli(json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"main1","content":[{"type":"text","text":"main agent"}]}})));
    assert!(u.is_empty(), "already streamed: {u:?}");
    // `agent_id` names the subagent when both are present
    let u = updates(&t.cli(json!({"type":"assistant","parent_tool_use_id":"task2","agent_id":"a1","message":{"id":"s10","content":[
        {"type":"tool_use","id":"sub2","name":"Read","input":{"file_path":"/w/a"}}]}})));
    assert_eq!(parent(&u[0]), json!("task1"));
    // an agent id nobody knows: the parent id decides
    let u = updates(&t.cli(json!({"type":"assistant","parent_tool_use_id":"task2","agent_id":"zz","message":{"id":"s11","content":[
        {"type":"tool_use","id":"sub3","name":"Read","input":{"file_path":"/w/b"}}]}})));
    assert_eq!(parent(&u[0]), json!("task2"));
}

#[test]
fn a_parent_that_is_no_known_launch_keeps_the_flat_rows() {
    let (mut t, _) = ready_clock();
    t.prompt("x");
    let out = t.cli(json!({"type":"assistant","parent_tool_use_id":"forked-command-7","message":{"id":"f1","content":[
        {"type":"text","text":"fork says"},{"type":"tool_use","id":"fk1","name":"Grep","input":{"pattern":"main"}}]}}));
    let u = updates(&out);
    assert_eq!(u[0]["sessionUpdate"], "agent_thought_chunk", "shown as a thought");
    assert!(u[0].get("_meta").is_none());
    assert_eq!(u[1]["title"], "\u{21b3} Search for main");
    assert_eq!(u[1]["_meta"]["claudeCode"]["parentToolUseId"], "forked-command-7");
    let u = updates(&t.cli(json!({"type":"stream_event","parent_tool_use_id":"forked-command-7","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"more"}}})));
    assert_eq!(u[0]["sessionUpdate"], "agent_thought_chunk");
    assert!(u[0].get("_meta").is_none());
    // many parents: the stream slots stay bounded
    for i in 0..500 {
        t.cli(json!({"type":"stream_event","parent_tool_use_id":format!("forked-command-{i}"),"event":{"type":"message_start","message":{"id":format!("fm{i}")}}}));
    }
    assert!(t.b.stream_slots(&t.sid) <= subagents::MAX_STREAMS);
}

#[test]
fn a_permission_request_of_a_subagent_gets_its_parent_at_once_or_with_the_tool_use() {
    let (mut t, _) = ready_clock();
    t.prompt("x");
    t.cli(explore("task1"));
    t.cli(started("a1", "task1", false));
    // the subagent is known: the announced call and the request carry the parent
    let out = t.cli(can_use("p1", json!({"tool_use_id":"e1","agent_id":"a1"})));
    let u = updates(&out);
    assert_eq!((&u[0]["toolCallId"], &u[0]["_meta"]["claudeCode"]["parentToolUseId"]), (&json!("e1"), &json!("task1")));
    let req = values(&out).into_iter().find(|v| v["method"] == "session/request_permission").unwrap();
    assert_eq!(req["params"]["toolCall"]["_meta"]["claudeCode"]["parentToolUseId"], "task1");
    assert_eq!(req["params"]["toolCall"]["_meta"]["claudeCode"]["agentId"], "a1");
    // its tool use arrives afterwards: nothing new to say
    let out = t.cli(json!({"type":"assistant","parent_tool_use_id":"task1","message":{"id":"s1","content":[
        {"type":"tool_use","id":"e1","name":"Edit","input":{"file_path":"/w/a.txt","old_string":"hello","new_string":"goodbye"}}]}}));
    assert!(updates(&out).is_empty(), "{out:?}");
    // a request that arrives before the subagent is known: the link follows with the tool use
    t.cli(explore("task9"));
    let out = t.cli(can_use("p2", json!({"tool_use_id":"e2","agent_id":"a9"})));
    let u = updates(&out);
    assert_eq!(u[0]["toolCallId"], "e2");
    assert!(u[0].get("_meta").is_none(), "{}", u[0]);
    t.cli(started("a9", "task9", false));
    let out = t.cli(json!({"type":"assistant","parent_tool_use_id":"task9","message":{"id":"s2","content":[
        {"type":"tool_use","id":"e2","name":"Edit","input":{"file_path":"/w/a.txt","old_string":"hello","new_string":"goodbye"}}]}}));
    let u = updates(&out);
    assert_eq!(u, vec![json!({"sessionUpdate":"tool_call_update","toolCallId":"e2","_meta":{"claudeCode":{"parentToolUseId":"task9"}}})]);
    // and only once
    let out = t.cli(json!({"type":"assistant","parent_tool_use_id":"task9","message":{"id":"s2","content":[
        {"type":"tool_use","id":"e2","name":"Edit","input":{"file_path":"/w/a.txt","old_string":"hello","new_string":"goodbye"}}]}}));
    assert!(updates(&out).is_empty());
}

fn cycle_result() -> Value {
    json!({"type":"result","subtype":"success","is_error":false,"stop_reason":"end_turn","origin":{"kind":"task-notification"}})
}

const NOTIFICATION: &str = "<task-notification>\n<task-id>a1</task-id>\n<status>completed</status>\n<result>found it</result>\n</task-notification>";

#[test]
fn late_rows_and_the_cycle_after_a_background_task_arrive_with_no_turn_open() {
    let (mut t, _) = ready_clock();
    let (pid, _) = t.prompt("x");
    t.cli(explore("task1"));
    t.cli(started("a1", "task1", true));
    t.cli(async_launched("task1"));
    let out = t.cli(ok_result());
    assert_eq!(response(&out, pid)["result"]["stopReason"], "end_turn");
    // the subagent works on: its rows arrive after the turn
    let u = updates(&t.cli(json!({"type":"assistant","parent_tool_use_id":"task1","agent_id":"a1","message":{"id":"s1","content":[
        {"type":"tool_use","id":"late1","name":"Read","input":{"file_path":"/w/a"}}]}})));
    assert_eq!((&u[0]["toolCallId"], &u[0]["_meta"]["claudeCode"]["parentToolUseId"]), (&json!("late1"), &json!("task1")));
    let u = updates(&t.cli(json!({"type":"user","parent_tool_use_id":"task1","message":{"content":[{"type":"tool_result","tool_use_id":"late1","content":"text"}]}})));
    assert_eq!(u[0]["status"], "completed");
    let u = updates(&t.cli(task("task_notification", json!({"task_id":"a1","status":"completed"}))));
    assert_eq!(marker(&u[0])["state"], "done");
    // Claude Code's own cycle: the notification is never a user message, its answer is shown,
    // its result answers nothing
    let out = t.cli(json!({"type":"user","parent_tool_use_id":null,"message":{"role":"user","content":[{"type":"text","text":NOTIFICATION}]}}));
    assert!(out.is_empty(), "{out:?}");
    let out = t.cli(json!({"type":"user","parent_tool_use_id":null,"message":{"role":"user","content":NOTIFICATION}}));
    assert!(out.is_empty(), "{out:?}");
    let u = updates(&t.cli(json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"m5","content":[{"type":"text","text":"The search finished."}]}})));
    assert_eq!((&u[0]["sessionUpdate"], &u[0]["content"]["text"]), (&json!("agent_message_chunk"), &json!("The search finished.")));
    let out = t.cli(cycle_result());
    assert!(out.is_empty(), "{out:?}");
    assert_eq!((t.b.counters.task_cycle_results, t.b.counters.results_without_turn), (1, 0));
    // the next prompt is an ordinary turn
    let (p2, _) = t.prompt("y");
    assert_eq!(response(&t.cli(ok_result()), p2)["result"]["stopReason"], "end_turn");
}

#[test]
fn the_result_of_a_task_notification_cycle_leaves_the_users_turn_open() {
    let (mut t, _) = ready_clock();
    let (p1, _) = t.prompt("x");
    t.cli(explore("task1"));
    t.cli(started("a1", "task1", true));
    t.cli(async_launched("task1"));
    assert_eq!(response(&t.cli(ok_result()), p1)["result"]["stopReason"], "end_turn");
    // the user's next turn is open and running when the background task ends
    let (p2, _) = t.prompt("next");
    t.cli(json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"m7","content":[{"type":"tool_use","id":"r1","name":"Read","input":{"file_path":"/w/a"}}]}}));
    t.cli(task("task_notification", json!({"task_id":"a1","status":"completed"})));
    t.cli(json!({"type":"user","parent_tool_use_id":null,"message":{"role":"user","content":[{"type":"text","text":NOTIFICATION}]}}));
    t.cli(json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"m8","content":[{"type":"text","text":"The search finished."}]}}));
    let out = t.cli(cycle_result());
    assert!(values(&out).iter().all(|v| v.get("id").is_none() || v.get("method").is_some()), "no answer to the user's prompt: {out:?}");
    assert!(lines(&out).is_empty(), "nothing is asked of the CLI for it: {out:?}");
    assert_eq!(t.b.counters.task_cycle_results, 1);
    // the user's turn still takes its own rows and ends with its own result
    let u = updates(&t.cli(json!({"type":"user","parent_tool_use_id":null,"message":{"content":[{"type":"tool_result","tool_use_id":"r1","content":"text"}]}})));
    assert_eq!(u[0]["status"], "completed");
    let out = t.cli(ok_result());
    assert_eq!(response(&out, p2)["result"]["stopReason"], "end_turn");
    assert_eq!(t.b.counters.results_without_turn, 0);
}

/// The cycle's result arrives while the user's turn streams a message: that message's text is
/// not sent a second time when its complete form follows.
#[test]
fn the_result_of_a_task_notification_cycle_keeps_the_open_turns_stream() {
    let (mut t, _) = ready_clock();
    let (p1, _) = t.prompt("x");
    let ev = |e: Value| json!({"type":"stream_event","parent_tool_use_id":null,"event":e});
    t.cli(ev(json!({"type":"message_start","message":{"id":"m1"}})));
    let u = updates(&t.cli(ev(json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}}))));
    assert_eq!(u[0]["content"]["text"], "Hello");
    assert!(t.cli(cycle_result()).is_empty());
    let u = updates(&t.cli(json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"m1","content":[{"type":"text","text":"Hello"}]}})));
    assert!(u.is_empty(), "streamed already: {u:?}");
    assert_eq!(response(&t.cli(ok_result()), p1)["result"]["stopReason"], "end_turn");
}

/// A result that does not say where it comes from is the open turn's, as before; with no
/// turn open it answers nothing.
#[test]
fn a_result_without_an_origin_is_the_open_turns() {
    let (mut t, _) = ready_clock();
    let (p1, _) = t.prompt("x");
    assert_eq!(response(&t.cli(ok_result()), p1)["result"]["stopReason"], "end_turn");
    assert!(t.cli(ok_result()).is_empty());
    assert_eq!((t.b.counters.results_without_turn, t.b.counters.task_cycle_results), (1, 0));
    let (p2, _) = t.prompt("y");
    let mut other = ok_result();
    other["origin"] = json!({"kind":"user"});
    assert_eq!(response(&t.cli(other), p2)["result"]["stopReason"], "end_turn", "another origin is the turn's own");
    let (p3, _) = t.prompt("z");
    let mut odd = ok_result();
    odd["origin"] = json!("task-notification");
    assert_eq!(response(&t.cli(odd), p3)["result"]["stopReason"], "end_turn", "a malformed origin is no evidence");
}

#[test]
fn a_session_with_a_running_subagent_is_not_closed_to_make_room() {
    let mut c = cfg();
    c.max_live_children = 1;
    let (mut t, _) = ready_with(c);
    let first = t.child;
    let (pid, _) = t.prompt("x");
    t.cli(explore("task1"));
    t.cli(started("a1", "task1", true));
    t.cli(async_launched("task1"));
    assert_eq!(response(&t.cli(ok_result()), pid)["result"]["stopReason"], "end_turn");
    // a second session: the first is idle but its subagent runs, so it is not closed
    let (_, out) = t.req("session/new", json!({"cwd":"/w"}));
    assert!(!out.iter().any(|o| matches!(o, ClaudeOut::CloseChild { .. })), "{out:?}");
    let (second, _) = spawns(&out).pop().expect("the new session starts beside it");
    // once the subagent ended the first session is an ordinary idle one again
    t.cli(task("task_notification", json!({"task_id":"a1","status":"completed"})));
    let (_, out) = t.req("session/new", json!({"cwd":"/w"}));
    assert!(out.iter().any(|o| matches!(o, ClaudeOut::CloseChild { child } if *child == first || *child == second)), "{out:?}");
}

#[test]
fn running_subagents_stop_when_their_process_is_gone_or_their_session_closes() {
    // the process exits
    let (mut t, now) = ready_clock();
    t.prompt("x");
    t.cli(explore("bg"));
    t.cli(started("a1", "bg", true));
    t.cli(async_launched("bg"));
    t.cli(explore("fg"));
    t.cli(explore("over"));
    t.cli(tool_result("over", "done", None));
    now.store(7000, Ordering::SeqCst);
    let child = t.child;
    let out = t.b.on_child_exit(child, Some(1));
    let u = updates(&out);
    for id in ["bg", "fg"] {
        let mine = of(&u, id);
        assert_eq!(mine.len(), 1, "{id}: {u:?}");
        assert_eq!((&mine[0]["status"], &marker(mine[0])["state"], &marker(mine[0])["endedMs"]), (&json!("failed"), &json!("stopped"), &json!(7000)), "{id}");
    }
    assert!(of(&u, "over").is_empty(), "an ended one is left alone");
    // the session closes
    let (mut t, _) = ready_clock();
    t.prompt("x");
    t.cli(explore("bg"));
    t.cli(async_launched("bg"));
    t.cli(ok_result());
    let sid = t.sid.clone();
    let (id, out) = t.req("session/close", json!({"sessionId": sid}));
    assert_eq!(response(&out, id)["result"], json!({}));
    let u = updates(&out);
    assert_eq!(marker(of(&u, "bg")[0])["state"], "stopped");
}

#[test]
fn stopping_the_turn_stops_its_foreground_subagents_and_leaves_background_ones() {
    let (mut t, _) = ready_clock();
    let (pid, _) = t.prompt("x");
    t.cli(explore("bg"));
    t.cli(started("a1", "bg", true));
    t.cli(async_launched("bg"));
    t.cli(explore("fg"));
    t.cli(started("a2", "fg", false));
    let sid = t.sid.clone();
    let out = t.client(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId": sid}}));
    let l = lines(&out);
    assert_eq!(l.len(), 1);
    assert_eq!(l[0].1["request"], json!({"subtype":"interrupt"}), "the turn is interrupted as before");
    assert!(updates(&out).is_empty(), "nothing is shown as stopped before the CLI says so");
    let out = t.cli(json!({"type":"result","subtype":"error_during_execution","is_error":true,"errors":["[Request interrupted by user]"]}));
    assert_eq!(response(&out, pid)["result"]["stopReason"], "cancelled");
    let u = updates(&out);
    assert_eq!(marker(of(&u, "fg")[0])["state"], "stopped");
    assert!(of(&u, "bg").is_empty(), "the background subagent is not touched: {u:?}");
    // it ends by its own report
    let u = updates(&t.cli(task("task_notification", json!({"task_id":"a1","status":"completed"}))));
    assert_eq!(marker(&u[0])["state"], "done");
    // a foreground subagent whose failed result arrives while the turn is being stopped is stopped, not failed
    let (mut t, _) = ready_clock();
    t.prompt("x");
    t.cli(explore("fg"));
    let sid = t.sid.clone();
    t.client(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId": sid}}));
    let mut r = tool_result("fg", "[Request interrupted by user]", None);
    r["message"]["content"][0]["is_error"] = json!(true);
    let u = updates(&t.cli(r));
    assert_eq!((&u[0]["status"], &marker(&u[0])["state"]), (&json!("failed"), &json!("stopped")));
}

#[test]
fn one_subagent_is_stopped_by_a_request_and_only_the_cli_ends_it() {
    let (mut t, _) = ready_clock();
    t.prompt("x");
    t.cli(explore("task1"));
    t.cli(started("a1", "task1", true));
    t.cli(async_launched("task1"));
    t.cli(ok_result());
    let sid = t.sid.clone();
    // by task id
    let (id, out) = t.req(crate::subagent::STOP_METHOD, json!({"sessionId": sid, "taskId": "a1"}));
    let l = lines(&out);
    assert_eq!(l.len(), 1, "{out:?}");
    assert_eq!((&l[0].1["type"], &l[0].1["request"]), (&json!("control_request"), &json!({"subtype":"stop_task","task_id":"a1"})));
    assert!(values(&out).is_empty(), "no answer and no state before the CLI's: {out:?}");
    let rid = l[0].1["request_id"].as_str().unwrap().to_string();
    let out = t.cli(json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{}}}));
    assert_eq!(response(&out, id)["result"], json!({}));
    assert!(updates(&out).is_empty(), "accepted is not stopped");
    let u = updates(&t.cli(task("task_notification", json!({"task_id":"a1","status":"stopped"}))));
    assert_eq!((&u[0]["status"], &marker(&u[0])["state"]), (&json!("failed"), &json!("stopped")));
    // ended: an error
    let (id, out) = t.req(crate::subagent::STOP_METHOD, json!({"sessionId": sid, "taskId": "a1"}));
    assert_eq!(response(&out, id)["error"]["code"], code::INVALID_REQUEST);
    assert!(lines(&out).is_empty());
    // unknown task, unknown call, nothing named, unknown session
    for p in [json!({"sessionId": sid, "taskId": "nobody"}), json!({"sessionId": sid, "toolCallId": "nothing"}), json!({"sessionId": sid}), json!({"sessionId": sid, "taskId": 7})] {
        let (id, out) = t.req(crate::subagent::STOP_METHOD, p.clone());
        assert_eq!(response(&out, id)["error"]["code"], code::INVALID_REQUEST, "{p}");
        assert!(lines(&out).is_empty());
    }
    let (id, out) = t.req(crate::subagent::STOP_METHOD, json!({"sessionId": "nope", "taskId": "a1"}));
    assert_eq!(response(&out, id)["error"]["code"], code::RESOURCE_NOT_FOUND);
    // by the launching call's id; the CLI's refusal is the answer
    t.prompt("y");
    t.cli(explore("task2"));
    t.cli(started("a2", "task2", true));
    t.cli(async_launched("task2"));
    let (id, out) = t.req(crate::subagent::STOP_METHOD, json!({"sessionId": sid, "toolCallId": "task2"}));
    let l = lines(&out);
    assert_eq!(l[0].1["request"], json!({"subtype":"stop_task","task_id":"a2"}));
    let rid = l[0].1["request_id"].as_str().unwrap().to_string();
    let out = t.cli(json!({"type":"control_response","response":{"subtype":"error","request_id":rid,"error":"No such task"}}));
    assert!(response(&out, id)["error"]["message"].as_str().unwrap().contains("No such task"));
    assert!(updates(&out).is_empty());
    // a request still unanswered when the process goes is answered
    let (id, _) = t.req(crate::subagent::STOP_METHOD, json!({"sessionId": sid, "taskId": "a2"}));
    let child = t.child;
    let out = t.b.on_child_exit(child, Some(0));
    assert_eq!(response(&out, id)["error"]["code"], code::AGENT_EXITED);
    // no process: an error, nothing is written
    let (id, out) = t.req(crate::subagent::STOP_METHOD, json!({"sessionId": sid, "taskId": "a2"}));
    assert!(response(&out, id)["error"].is_object());
    assert!(lines(&out).is_empty());
}

/// The bridge declares that it stops tasks one by one, so the turn's interrupt leaves
/// background subagents running.
#[test]
fn the_initialize_request_declares_the_per_task_stop() {
    let mut b = ClaudeBridge::new(cfg());
    b.on_client(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}));
    let out = b.on_client(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":"/w"}}));
    let init = lines(&out).pop().unwrap().1;
    assert_eq!(init["request"], json!({"subtype":"initialize","perTaskStopAffordance":true}));
}

/// A prompt written while a cycle Claude Code started by itself runs may be taken into that
/// cycle: its one result then ends the user's turn (also when the turn is being stopped).
#[test]
fn a_prompt_written_while_a_task_cycle_runs_ends_with_that_cycles_result() {
    let (mut t, _) = ready_clock();
    let (p1, _) = t.prompt("x");
    t.cli(explore("task1"));
    t.cli(started("a1", "task1", true));
    t.cli(async_launched("task1"));
    assert_eq!(response(&t.cli(ok_result()), p1)["result"]["stopReason"], "end_turn");
    // the background task ends: Claude Code starts its own cycle
    t.cli(task("task_notification", json!({"task_id":"a1","status":"completed"})));
    t.cli(json!({"type":"user","parent_tool_use_id":null,"message":{"role":"user","content":[{"type":"text","text":NOTIFICATION}]}}));
    let (p2, _) = t.prompt("next");
    t.cli(json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"m8","content":[{"type":"text","text":"Both done."}]}}));
    let out = t.cli(cycle_result());
    assert_eq!(response(&out, p2)["result"]["stopReason"], "end_turn", "{out:?}");
    // a cycle seen only by its output (no task end before it), stopped while it runs
    let sid = t.sid.clone();
    t.cli(json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"m9","content":[{"type":"text","text":"More."}]}}));
    let (p3, _) = t.prompt("again");
    t.client(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId": sid}}));
    let mut r = cycle_result();
    r["subtype"] = json!("error_during_execution");
    r["is_error"] = json!(true);
    let out = t.cli(r);
    assert_eq!(response(&out, p3)["result"]["stopReason"], "cancelled", "{out:?}");
    // the next turn opened with no cycle running waits for its own result
    let (p4, _) = t.prompt("y");
    assert!(values(&t.cli(cycle_result())).iter().all(|v| v.get("id").is_none() || v.get("method").is_some()));
    assert_eq!(response(&t.cli(ok_result()), p4)["result"]["stopReason"], "end_turn");
}

/// A launch asked for in the background is not stopped with its turn before Claude Code says
/// anything about it; one the bridge stopped itself takes the CLI's later end.
#[test]
fn a_background_launch_survives_a_stopped_turn_and_a_cli_end_replaces_an_inferred_stop() {
    let (mut t, _) = ready_clock();
    let (p1, _) = t.prompt("x");
    let u = updates(&t.cli(launch("bg", json!({"description":"Explore","prompt":"look","run_in_background":true}))));
    assert_eq!(marker(&u[0])["background"], true, "the input's flag is the first hint");
    // a launch with a running task that did not say how it runs, and no result yet
    t.cli(explore("pending"));
    t.cli(task("task_started", json!({"task_id":"a2","tool_use_id":"pending","description":"Explore","task_type":"local_agent"})));
    // a plain foreground one
    t.cli(explore("fg"));
    let sid = t.sid.clone();
    t.client(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId": sid}}));
    let out = t.cli(json!({"type":"result","subtype":"error_during_execution","is_error":true,"errors":["[Request interrupted by user]"]}));
    assert_eq!(response(&out, p1)["result"]["stopReason"], "cancelled");
    let u = updates(&out);
    assert!(of(&u, "bg").is_empty() && of(&u, "pending").is_empty(), "{u:?}");
    assert_eq!(marker(of(&u, "fg")[0])["state"], "stopped");
    // the session still counts as busy: a subagent runs
    assert!(t.b.sessions.get(&sid).unwrap().subs.any_running());
    // the CLI's end replaces the stop the bridge inferred for "fg"
    t.cli(started("a3", "fg", false));
    let u = updates(&t.cli(task("task_updated", json!({"task_id":"a3","patch":{"status":"completed"}}))));
    assert_eq!(marker(of(&u, "fg")[0])["state"], "done", "{u:?}");
    // a CLI-reported end stays the first
    let u = updates(&t.cli(task("task_notification", json!({"task_id":"a3","status":"failed"}))));
    assert!(of(&u, "fg").is_empty(), "{u:?}");
}

/// Subagent text that fills its stream bookkeeping never turns off the main agent's dedupe.
#[test]
fn many_streamed_subagent_messages_leave_the_main_agents_dedupe_working() {
    let (mut t, _) = ready_clock();
    let (p1, _) = t.prompt("x");
    t.cli(explore("bg"));
    t.cli(started("a1", "bg", true));
    t.cli(async_launched("bg"));
    let sub = |e: Value| json!({"type":"stream_event","parent_tool_use_id":"bg","agent_id":"a1","event":e});
    for i in 0..1100 {
        t.cli(sub(json!({"type":"message_start","message":{"id":format!("s{i}")}})));
        t.cli(sub(json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"x"}})));
    }
    let main = |e: Value| json!({"type":"stream_event","parent_tool_use_id":null,"event":e});
    t.cli(main(json!({"type":"message_start","message":{"id":"m1"}})));
    t.cli(main(json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}})));
    let u = updates(&t.cli(json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"m1","content":[{"type":"text","text":"Hello"}]}})));
    assert!(u.is_empty(), "streamed already: {u:?}");
    // the subagent's own latest message is deduped too
    t.cli(sub(json!({"type":"message_start","message":{"id":"last"}})));
    t.cli(sub(json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Bye"}})));
    let u = updates(&t.cli(json!({"type":"assistant","parent_tool_use_id":"bg","agent_id":"a1","message":{"id":"last","content":[{"type":"text","text":"Bye"}]}})));
    assert!(u.is_empty(), "streamed already: {u:?}");
    assert_eq!(response(&t.cli(ok_result()), p1)["result"]["stopReason"], "end_turn");
}

/// A foreground task with no known launching call (a forked command) does not keep its
/// session from being closed to make room.
#[test]
fn a_foreground_task_without_a_launching_call_does_not_hold_the_session() {
    let mut c = cfg();
    c.max_live_children = 1;
    let (mut t, _) = ready_with(c);
    let first = t.child;
    let (pid, _) = t.prompt("x");
    t.cli(started("f1", "forked-command-1", false));
    assert_eq!(response(&t.cli(ok_result()), pid)["result"]["stopReason"], "end_turn");
    let (_, out) = t.req("session/new", json!({"cwd":"/w"}));
    assert!(out.iter().any(|o| matches!(o, ClaudeOut::CloseChild { child } if *child == first)), "{out:?}");
}
