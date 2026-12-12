//! The agents' `open_file` tool (the `ferrum_editor` server): the real `ferrum` in scripted
//! headless mode and the fake `claude` (its `mcp_call` step on the `ferrum_editor` server).
//!
//! The tool is attached whatever the Vault's state, beside the Vault's own `ferrum` server whose
//! tools stay as they are; a call opens the file as an editor tab (read-only outside the
//! project folder) or, in Agent Mode, in the side pane; missing files, folders, Ferrum's own
//! data folder (the vault's directory) and a sixth call in one turn are refused; the setting off
//! takes the tool away.
#![cfg(unix)]

#[path = "agent_env/mod.rs"]
mod agent_env;
#[path = "agent_vault_env/mod.rs"]
mod agent_vault_env;

use agent_env::{dump, state, turn_done};
use agent_vault_env::*;
use serde_json::{Value, json};

const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"open it within Ferrum\"}\n";

/// A trusted workspace whose default agent is Claude Code playing `turns`, with `extra` user
/// settings.
fn claude(turns: Value, extra: Value) -> agent_env::Env {
    let mut s = json!({"ferrum.agent.defaultAgent": "claude-code"});
    if let (Some(m), Some(x)) = (s.as_object_mut(), extra.as_object()) {
        for (k, v) in x {
            m.insert(k.clone(), v.clone());
        }
    }
    let e = agent_env::env_with(true, "generic", json!([]), s);
    claude_with(&e, json!({ "turns": turns, "unique_rids": true }));
    std::fs::create_dir_all(e.ws.join("data")).unwrap();
    std::fs::write(e.ws.join("data/out.json"), "{\n  \"a\": 1,\n  \"b\": 2,\n  \"c\": 3\n}\n").unwrap();
    e
}

/// An `open_file` call of the fake, with the CLI's own tool use `tu<id>` first.
fn open(args: Value, id: u64) -> Value {
    json!({"mcp_call": {"name": "open_file", "arguments": args}, "server": "ferrum_editor", "id": id, "tool_use": format!("tu{id}"), "quiet": true})
}

/// Open the chat, send one message, wait for its turn, dump `a.json`.
fn one_turn(e: &agent_env::Env) -> String {
    format!("{OPEN_CLAUDE}{SUBMIT}{}settle\n{}", turn_done(0), dump(e, "a.json"))
}

fn ok(e: &agent_env::Env, script: &str) -> Value {
    let (code, out) = run_vault(e, script);
    assert_eq!(code, 0, "{out}");
    state(e, "a.json")
}

/// The `sdkMcpServers` each `claude` process was told, in start order.
fn told(e: &agent_env::Env) -> Vec<Value> {
    initializes(e).iter().map(|i| i.pointer("/request/sdkMcpServers").cloned().unwrap_or(json!([]))).collect()
}

/// The `tools/list` answer the fake got for `server` during its handshake.
fn listed(e: &agent_env::Env, server: &str) -> Option<Value> {
    let log = claude_log(e);
    let rids: Vec<Value> = log.iter().filter_map(|v| v.get("mcp_sent")).filter(|s| s.get("server").and_then(Value::as_str) == Some(server)).filter_map(|s| s.get("rid").cloned()).collect();
    log.iter()
        .filter_map(|v| v.get("in"))
        .filter(|v| v.get("type").and_then(Value::as_str) == Some("control_response") && v.pointer("/response/request_id").is_some_and(|r| rids.contains(r)))
        .filter_map(|v| v.pointer("/response/response/mcp_response/result/tools").cloned())
        .next()
}

/// The chat's tool rows: (title, status).
fn rows(a: &Value) -> Vec<(String, String)> {
    a["agent"]["conns"][0]["transcript"].as_array().cloned().unwrap_or_default().iter().filter(|t| t.get("tool").is_some()).map(|t| (t["title"].as_str().unwrap_or("").to_string(), t["status"].as_str().unwrap_or("").to_string())).collect()
}

fn code_of(e: &agent_env::Env, id: u64) -> Option<String> {
    let (body, is_error) = tool_answer(e, &json!(id))?;
    is_error.then(|| body["error"]["code"].as_str().unwrap_or("").to_string())
}

// ------------------------------------------------------------------ attached

#[test]
fn the_tool_is_listed_with_the_vault_off() {
    let e = claude(json!([[{"text": "hi"}]]), json!({"ferrum.features.vault": false}));
    ok(&e, &one_turn(&e));
    assert_eq!(told(&e), vec![json!(["ferrum_editor"])], "only the editor tools: the Vault is off");
    let tools = listed(&e, "ferrum_editor").expect("the handshake listed the tools");
    assert_eq!(tools, ferrum_agent::editor_tools::tools_list()["tools"]);
    assert!(listed(&e, "ferrum").is_none(), "no Vault server was told");
}

#[test]
fn beside_the_vault_its_tools_are_unchanged() {
    let e = claude(json!([[{"text": "hi"}]]), json!({}));
    ok(&e, &one_turn(&e));
    assert_eq!(told(&e), vec![json!(["ferrum", "ferrum_editor"])]);
    assert_eq!(listed(&e, "ferrum").expect("the Vault's handshake"), ferrum_vault::hub::tools_list()["tools"], "the Vault's tools as before");
    assert_eq!(listed(&e, "ferrum_editor").expect("the editor tools' handshake"), ferrum_agent::editor_tools::tools_list()["tools"]);
}

#[test]
fn the_setting_off_takes_the_tool_away() {
    let e = claude(json!([[open(json!({"path": "data/out.json"}), 41), {"text": "done"}]]), json!({"ferrum.agent.openFileTool": false}));
    let a = ok(&e, &one_turn(&e));
    assert_eq!(told(&e), vec![json!(["ferrum"])], "the Vault's server only");
    assert!(listed(&e, "ferrum_editor").is_none());
    // a call that reaches Ferrum anyway is refused and opens nothing
    assert!(tool_answer(&e, &json!(41)).is_none_or(|(_, err)| err), "refused");
    assert!(a["active"].is_null() || a["active"]["path"].is_null(), "no tab: {}", a["active"]);
}

// ------------------------------------------------------------------ opening

#[test]
fn a_call_opens_the_file_in_a_tab_at_its_line() {
    let e = claude(json!([[open(json!({"path": "data/out.json", "line": 3}), 41), {"text": "done"}]]), json!({"ferrum.features.vault": false}));
    let a = ok(&e, &format!("{OPEN_CLAUDE}{SUBMIT}{}settle\nwait-for 15000 /active/loaded == true\nsettle\n{}", turn_done(0), dump(&e, "a.json")));
    let (body, err) = tool_answer(&e, &json!(41)).expect("answered");
    assert!(!err, "{body}");
    assert_eq!(body["readOnly"], false, "{body}");
    assert_eq!(body["in"], "editor", "{body}");
    assert!(a["active"]["path"].as_str().unwrap_or("").ends_with("data/out.json"), "{}", a["active"]);
    assert!(a["active"]["readOnly"].is_null(), "inside the project folder: editable");
    assert_eq!(a["active"]["cursors"][0]["line"], 3, "{}", a["active"]["cursors"]);
    assert_ne!(a["focus"], "editor", "the keyboard stays where it was");
    assert_eq!(rows(&a), vec![("Opened out.json".to_string(), "Completed".to_string())]);
    // the file is not changed
    assert_eq!(std::fs::read_to_string(e.ws.join("data/out.json")).unwrap(), "{\n  \"a\": 1,\n  \"b\": 2,\n  \"c\": 3\n}\n");
}

#[test]
fn a_file_outside_the_project_folder_opens_read_only() {
    let e = claude(json!([[open(json!({"path": "$OUTSIDE"}), 41), {"text": "done"}]]), json!({"ferrum.features.vault": false}));
    let outside = e.root.join("elsewhere/saved.json");
    std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
    std::fs::write(&outside, "{\"saved\": true}\n").unwrap();
    let script = std::fs::read_to_string(e.root.join("bin/claude.json")).unwrap().replace("$OUTSIDE", &outside.to_string_lossy());
    std::fs::write(e.root.join("bin/claude.json"), script).unwrap();
    let a = ok(&e, &format!("{OPEN_CLAUDE}{SUBMIT}{}settle\nwait-for 15000 /active/loaded == true\nsettle\n{}", turn_done(0), dump(&e, "a.json")));
    let (body, err) = tool_answer(&e, &json!(41)).expect("answered");
    assert!(!err, "{body}");
    assert_eq!(body["readOnly"], true, "{body}");
    assert_eq!(a["active"]["path"].as_str(), Some(outside.to_string_lossy().as_ref()), "{}", a["active"]);
    assert!(a["active"]["readOnly"].is_string(), "read-only: {}", a["active"]);
}

#[test]
fn missing_folders_and_ferrums_own_data_are_refused() {
    let e = claude(
        json!([[
            open(json!({"path": "data/missing.json"}), 41),
            open(json!({"path": "data"}), 42),
            open(json!({"path": "$VAULT"}), 43),
            open(json!({"path": "../cfg/settings.json"}), 44),
            open(json!({"path": "data/linked.bin"}), 45),
            {"text": "done"}
        ]]),
        json!({"ferrum.features.vault": false}),
    );
    let vault = e.cfg.join("vault/vault.bin");
    std::fs::create_dir_all(vault.parent().unwrap()).unwrap();
    std::fs::write(&vault, b"not a real vault").unwrap();
    // the vault's file under another name inside the project (a hard link)
    std::fs::hard_link(&vault, e.ws.join("data/linked.bin")).unwrap();
    let script = std::fs::read_to_string(e.root.join("bin/claude.json")).unwrap().replace("$VAULT", &vault.to_string_lossy());
    std::fs::write(e.root.join("bin/claude.json"), script).unwrap();
    let a = ok(&e, &one_turn(&e));
    assert_eq!(code_of(&e, 41).as_deref(), Some("not_found"));
    assert_eq!(code_of(&e, 42).as_deref(), Some("is_directory"));
    assert_eq!(code_of(&e, 43).as_deref(), Some("not_allowed"));
    assert_eq!(code_of(&e, 44).as_deref(), Some("bad_path"));
    assert_eq!(code_of(&e, 45).as_deref(), Some("not_allowed"), "a hard link to the vault's file");
    assert!(a["active"].is_null() || a["active"]["path"].is_null(), "nothing opened: {}", a["active"]);
    let r = rows(&a);
    assert_eq!(r.len(), 5, "{r:?}");
    assert!(r.iter().all(|(t, s)| t.starts_with("Could not open") && s == "Failed"), "{r:?}");
    // the vault file's bytes never reached the agent
    let log = std::fs::read_to_string(e.root.join("bin/claude.log")).unwrap_or_default();
    assert!(!log.contains("not a real vault"));
}

#[test]
#[cfg(target_os = "linux")]
fn process_and_device_files_are_refused() {
    let e = claude(
        json!([[
            open(json!({"path": "/proc/self/environ"}), 41),
            open(json!({"path": "data/env"}), 42),
            open(json!({"path": "/dev/null"}), 43),
            open(json!({"path": "/sys/kernel/mm/transparent_hugepage/enabled"}), 44),
            {"text": "done"}
        ]]),
        json!({"ferrum.features.vault": false}),
    );
    // a link inside the project to Ferrum's own environment
    std::os::unix::fs::symlink("/proc/self/environ", e.ws.join("data/env")).unwrap();
    let a = ok(&e, &one_turn(&e));
    for id in 41..=44 {
        assert_eq!(code_of(&e, id).as_deref(), Some("not_a_file"), "call {id}");
    }
    assert!(a["active"].is_null() || a["active"]["path"].is_null(), "nothing opened: {}", a["active"]);
}

#[test]
fn the_answer_carries_no_text_of_the_file() {
    let e = claude(json!([[open(json!({"path": "data/out.json"}), 41), {"text": "done"}]]), json!({"ferrum.features.vault": false}));
    ok(&e, &format!("{OPEN_CLAUDE}{SUBMIT}{}settle\nwait-for 15000 /active/loaded == true\nsettle\n{}", turn_done(0), dump(&e, "a.json")));
    let (body, err) = tool_answer(&e, &json!(41)).expect("answered");
    assert!(!err, "{body}");
    let keys: Vec<&String> = body.as_object().expect("an object").keys().collect();
    assert_eq!(keys.len(), 3, "opened, readOnly, in: {body}");
    assert!(!body.to_string().contains("\"b\""), "{body}");
    // nothing of the file in anything the agent got back
    let log = std::fs::read_to_string(e.root.join("bin/claude.log")).expect("the fake's log");
    assert!(log.contains("opened"), "the log holds the answer");
    assert!(!log.contains("\\\"b\\\": 2") && !log.contains("\"b\": 2"), "the file's text reached the agent");
}

#[test]
fn a_sixth_open_in_one_turn_is_refused() {
    let calls: Vec<Value> = (41..=46).map(|id| open(json!({"path": "data/out.json"}), id)).chain([json!({"text": "done"})]).collect();
    let e = claude(json!([calls]), json!({"ferrum.features.vault": false}));
    ok(&e, &one_turn(&e));
    for id in 41..=45 {
        assert_eq!(code_of(&e, id), None, "call {id} opened");
    }
    assert_eq!(code_of(&e, 46).as_deref(), Some("rate_limited"));
}

// ------------------------------------------------------------------ Agent Mode

#[test]
fn in_agent_mode_the_file_opens_in_the_side_pane_read_only() {
    let e = claude(json!([[open(json!({"path": "data/out.json", "line": 2}), 41), {"text": "done"}]]), json!({"ferrum.features.vault": false}));
    let s = format!("{OPEN_CLAUDE}{SUBMIT}{}settle\n{}", turn_done(0), dump(&e, "a.json"));
    let (code, out) = run_vault_agent_mode(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["mode"], "agent");
    let (body, err) = tool_answer(&e, &json!(41)).expect("answered");
    assert!(!err, "{body}");
    assert_eq!(body["in"], "pane", "{body}");
    let p = &a["agentMode"]["pane"];
    assert_eq!(p["kind"], "doc", "{p}");
    assert_eq!(p["title"], "out.json", "{p}");
    assert_eq!(p["readOnly"], true, "{p}");
    assert_eq!(p["line"], 2, "{p}");
    assert!(p["file"].as_str().unwrap_or("").ends_with("data/out.json"), "{p}");
    assert!(p["text"].as_str().unwrap_or("").contains("\"b\": 2"), "{p}");
    assert!(a["active"].is_null() || a["active"]["path"].is_null(), "no editor tab in Agent Mode: {}", a["active"]);
}
