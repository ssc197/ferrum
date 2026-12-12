//! The app routes Claude Code's `ferrum` tools to
//! the vault service, for Claude Code only, on because verified (the live check passed; there is no
//! test switch) and off when any other
//! condition fails (here: Claude Code's safe launch off). The real `ferrum` in
//! scripted headless mode with the fake `claude`, the fake ACP agent and the fake `codex`;
//! every HTTP peer is `ferrum_vault::fake_http::FakeServer` on `127.0.0.1`. `HOME` is the
//! test's own directory.
#![cfg(unix)]

#[path = "agent_env/mod.rs"]
mod agent_env;
#[path = "agent_vault_env/mod.rs"]
mod agent_vault_env;

use agent_env::{dump, state, turn_done};
use agent_vault_env::*;
use ferrum_vault::fake_http::{FakeServer, Script};
use serde_json::{Value, json};

const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"how many prompts today\"}\n";
const OPENAPI: &[u8] = include_bytes!("../../ferrum-vault/tests/fixtures/openapi-prompts.json");

fn call(name: &str, args: Value, id: u64) -> Value {
    json!({"mcp_call": {"name": name, "arguments": args}, "id": id})
}

/// A fake server whose `catalog/stage` wants key pair 1 (another pair gets `401`).
fn server() -> FakeServer {
    let mut s = Script::default();
    s.keys.insert("catalog/stage".into(), basic(1));
    FakeServer::start(s).expect("the fake server")
}

/// Claude Code playing `turns`, a vault with `catalogs` (catalog/stage with key pair 1) on
/// for the folder.
fn claude_and_vault(turns: Value, origin: &str) -> agent_env::Env {
    let e = env_claude(json!({ "turns": turns }));
    let (pk, sk) = canary(1);
    seed_vault(&e.cfg, &[catalogs(origin)], &[("catalogs/catalog/stage", &[("public_key", &pk), ("secret_key", &sk)])], &[(&folder(&e), "catalogs")]);
    e
}

/// Unlock, open the chat, send one message, wait for the turn, dump `a.json`.
fn one_turn(e: &agent_env::Env) -> String {
    format!("{}{OPEN_CLAUDE}{SUBMIT}{}{}", unlock_lines(), turn_done(0), dump(e, "a.json"))
}

fn hub_of(a: &Value) -> &Value {
    &a["vault"]["hub"]
}

fn ok_answer(e: &agent_env::Env, id: u64) -> Value {
    let (v, err) = tool_answer(e, &json!(id)).unwrap_or_else(|| panic!("no tool answer to {id}: {:?}", claude_log(e).iter().rev().take(6).collect::<Vec<_>>()));
    assert!(!err, "call {id} failed: {v}");
    v
}

/// No form of key pair 1 in the agent-visible places: the fake claude's log (all it was sent),
/// the dump and the app's output.
fn no_canary(e: &agent_env::Env, out: &str, authorization: Option<&str>) {
    let n = needles(1, authorization);
    let log = std::fs::read(e.root.join("bin/claude.log")).unwrap_or_default();
    assert_eq!(found(&log, &n), None, "the agent was sent a key");
    let d = std::fs::read(e.root.join("a.json")).unwrap_or_default();
    assert_eq!(found(&d, &n), None, "dump-state holds a key");
    assert_eq!(found(out.as_bytes(), &n), None, "the app's output holds a key");
}

// ------------------------------------------------------------------ on because verified

/// With no variable at all the hub is attached: the attachment is
/// verified.
#[test]
fn on_when_verified_without_any_variable() {
    let srv = server();
    let e = claude_and_vault(json!([[{"text": "hi"}]]), &srv.origin());
    let (code, out) = run_vault_env(&e, &one_turn(&e), &[]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let inits = initializes(&e);
    assert!(!inits.is_empty(), "the fake was started: {out}");
    for i in &inits {
        let servers = i.pointer("/request/sdkMcpServers").cloned().unwrap_or(Value::Null);
        assert_eq!(servers, json!(["ferrum", "ferrum_editor"]), "the hub server (then the editor tools' own), with no test switch: {i}");
    }
    assert_eq!(hub_of(&a)["enabled"], true, "{}", hub_of(&a));
    assert_eq!(hub_of(&a)["why"], Value::Null, "{}", hub_of(&a));
}

/// Claude Code's safe launch off (`ferrum.agent.claude.projectSettings`): the project's own
/// settings could add a server or an allow rule.
fn claude_and_vault_unsafe(turns: Value, origin: &str) -> agent_env::Env {
    let e = agent_env::env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code", "ferrum.agent.claude.projectSettings": true}));
    claude_with(&e, json!({ "turns": turns }));
    let (pk, sk) = canary(1);
    seed_vault(&e.cfg, &[catalogs(origin)], &[("catalogs/catalog/stage", &[("public_key", &pk), ("secret_key", &sk)])], &[(&folder(&e), "catalogs")]);
    e
}

/// Verified, but Claude Code's safe launch is not in force: nothing
/// is attached and the hub says why (the Vault view's sentence: `vault_ui` seal tests).
#[test]
fn verified_but_without_the_safe_launch_nothing_is_attached() {
    let srv = server();
    let e = claude_and_vault_unsafe(json!([[{"text": "hi"}]]), &srv.origin());
    let (code, out) = run_vault_env(&e, &one_turn(&e), &[]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let inits = initializes(&e);
    assert!(!inits.is_empty(), "the fake was started: {out}");
    for i in &inits {
        let servers = i.pointer("/request/sdkMcpServers").and_then(Value::as_array).map(Vec::len).unwrap_or(0);
        assert_eq!(servers, 0, "no hub server without the safe launch: {i}");
    }
    let h = hub_of(&a);
    assert_eq!((h["enabled"].clone(), h["servers"].clone(), h["attached"].clone()), (json!(true), json!(0), json!([])), "verified, yet nothing attached: {h}");
    assert_eq!(h["why"], "Ferrum's tools are not available in this window", "{h}");
    assert!(srv.requests().is_empty());
}

/// A tool message that reaches
/// a session without the hub is refused and nothing reaches the service or the network.
#[test]
fn without_the_safe_launch_a_tool_message_is_refused() {
    let srv = server();
    let e = claude_and_vault_unsafe(json!([[call("list_connections", json!({}), 41)]]), &srv.origin());
    let (code, out) = run_vault_env(&e, &one_turn(&e), &[]);
    assert_eq!(code, 0, "{out}");
    let r = mcp_response(&e, &json!(41)).unwrap_or_else(|| panic!("no answer to the call: {out}"));
    let ok = r.pointer("/response/subtype").and_then(Value::as_str) == Some("success");
    let m = r.pointer("/response/response/mcp_response");
    assert!(!ok || m.is_some_and(|m| m.get("error").is_some()), "an error reaches the agent: {r}");
    let a = state(&e, "a.json");
    assert_eq!(hub_of(&a)["sent"], 0, "{}", hub_of(&a));
    assert_eq!(hub_of(&a)["calls"], 0);
    assert!(srv.requests().is_empty());
}

/// The raw `_ferrum/mcp` line of an agent that is not Claude Code.
fn ferrum_mcp(id: u64, session: &str) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": "_ferrum/mcp", "params": {"sessionId": session, "server": "ferrum",
        "message": {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "list_connections", "arguments": {}}}}})
    .to_string()
}

/// Lines of a fake's log that answer request `id`.
fn answers_to(log: &std::path::Path, id: u64) -> Vec<Value> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v.get("id") == Some(&json!(id)) && (v.get("result").is_some() || v.get("error").is_some()))
        .collect()
}

#[test]
fn a_custom_acp_agent_gets_no_hub() {
    let srv = server();
    let turns = json!([[{"raw": ferrum_mcp(900, "sess-1")}, {"sleep_ms": 500}, {"text": "done"}]]);
    let e = agent_env::env(true, "generic", turns);
    let (pk, sk) = canary(1);
    seed_vault(&e.cfg, &[catalogs(&srv.origin())], &[("catalogs/catalog/stage", &[("public_key", &pk), ("secret_key", &sk)])], &[(&folder(&e), "catalogs")]);
    let log = e.root.join("acp.log");
    let l = log.to_string_lossy().into_owned();
    let s = format!("{}{}{SUBMIT}{}{}", unlock_lines(), agent_env::OPEN, turn_done(0), dump(&e, "a.json"));
    let (code, out) = run_vault_env(&e, &s, &[("FAKE_ACP_LOG", &l)]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(hub_of(&a)["enabled"], true, "verified: {}", hub_of(&a));
    let got = answers_to(&log, 900);
    assert!(!got.is_empty() && got.iter().all(|v| v.get("error").is_some()), "refused: {got:?}");
    assert_eq!(hub_of(&a)["sent"], 0, "no HubCall: {}", hub_of(&a));
    assert_eq!(hub_of(&a)["attached"], json!([]));
}

#[test]
fn a_codex_chat_gets_no_hub() {
    let srv = server();
    let e = agent_env::env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "codex"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_ferrum-fake-codex"), bin.join("codex")).unwrap();
    let raw = json!({"id": 900, "method": "_ferrum/mcp", "params": {"sessionId": "x", "server": "ferrum", "message": {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "list_connections", "arguments": {}}}}}).to_string();
    std::fs::write(bin.join("codex.json"), json!({"turns": [[{"raw": raw}, {"text": "done"}]]}).to_string()).unwrap();
    let (pk, sk) = canary(1);
    seed_vault(&e.cfg, &[catalogs(&srv.origin())], &[("catalogs/catalog/stage", &[("public_key", &pk), ("secret_key", &sk)])], &[(&folder(&e), "catalogs")]);
    let log = e.root.join("codex.log");
    let l = log.to_string_lossy().into_owned();
    let s = format!(
        "{}cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/codex == \"ready\"\n{SUBMIT}{}{}",
        unlock_lines(),
        turn_done(0),
        dump(&e, "a.json")
    );
    let (code, out) = run_vault_env(&e, &s, &[("FAKE_CODEX_LOG", &l)]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(hub_of(&a)["enabled"], true, "{}", hub_of(&a));
    let got = answers_to(&log, 900);
    assert!(!got.is_empty() && got.iter().all(|v| v.get("error").is_some()), "never a result: {got:?}");
    assert_eq!(hub_of(&a)["sent"], 0, "no HubCall: {}", hub_of(&a));
    assert_eq!(hub_of(&a)["attached"], json!([]));
    assert!(srv.requests().is_empty());
}

// ------------------------------------------------------------------ the tools through the chat

#[test]
fn list_summary_through_the_chat() {
    let srv = server();
    let e = claude_and_vault(json!([[call("list_connections", json!({}), 41)]]), &srv.origin());
    let (code, out) = run_vault(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let inits = initializes(&e);
    assert!(inits.iter().any(|i| i.pointer("/request/sdkMcpServers") == Some(&json!(["ferrum", "ferrum_editor"]))), "the hub is named: {inits:?}");
    let v = ok_answer(&e, 41);
    assert_eq!(v["off_in_this_folder"], 0, "{v}");
    assert_eq!(v["templates"][0]["name"], "catalogs", "{v}");
    let a = state(&e, "a.json");
    let tr = a["agent"]["conns"][0]["transcript"].to_string();
    assert!(tr.contains("mcp:") && tr.contains("catalogs"), "the answer reached the chat: {tr}");
    let h = hub_of(&a);
    assert_eq!((h["enabled"].clone(), h["sent"].clone(), h["calls"].clone(), h["refused"].clone()), (json!(true), json!(1), json!(0), json!(0)), "{h}");
    assert_eq!(h["attached"], json!(["claude-code"]));
    no_canary(&e, &out, None);
}

#[test]
fn list_filters_and_pages() {
    let srv = server();
    let turns = json!([[
        call("list_connections", json!({"template": "catalogs", "limit": 2}), 41),
        call("list_connections", json!({"project": "harbour"}), 42),
        call("list_connections", json!({"project": "*", "environment": "tst"}), 43),
    ]]);
    let e = env_claude(json!({ "turns": turns }));
    let (pk, sk) = canary(1);
    let k: &[(&str, &str)] = &[("public_key", &pk), ("secret_key", &sk)];
    let refs = ["catalogs/catalog/stage", "catalogs/catalog/tst", "catalogs/harbour/stage", "catalogs/harbour/tst", "catalogs/valley/stage"];
    let keys: Vec<(&str, &[(&str, &str)])> = refs.iter().map(|r| (*r, k)).collect();
    seed_vault(&e.cfg, &[catalogs(&srv.origin())], &keys, &[(&folder(&e), "catalogs")]);
    let (code, out) = run_vault(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let v = ok_answer(&e, 41);
    assert_eq!(v["project_names"], json!(["catalog", "harbour"]), "{v}");
    assert!(v["next_cursor"].is_string(), "a next page: {v}");
    let v = ok_answer(&e, 42);
    let conns: Vec<&str> = v["instances"].as_array().unwrap().iter().filter_map(|r| r["connection"].as_str()).collect();
    assert_eq!(conns, ["catalogs/harbour/stage", "catalogs/harbour/tst"], "{v}");
    let v = ok_answer(&e, 43);
    let conns: Vec<&str> = v["instances"].as_array().unwrap().iter().filter_map(|r| r["connection"].as_str()).collect();
    assert_eq!(conns, ["catalogs/catalog/tst", "catalogs/harbour/tst"], "{v}");
    assert_eq!(hub_of(&state(&e, "a.json"))["sent"], 3);
}

#[test]
fn describe_gives_notes_and_the_index() {
    let srv = server();
    let e = env_claude(json!({ "turns": [[call("describe_connection", json!({"template": "catalogs"}), 41), call("describe_connection", json!({"template": "catalogs", "search": "versions"}), 42)]] }));
    let (pk, sk) = canary(1);
    let f = folder(&e);
    let t = [catalogs(&srv.origin())];
    seed_vault_with(&e.cfg, &Seed { templates: &t, keys: &[("catalogs/catalog/stage", &[("public_key", &pk), ("secret_key", &sk)])], on: &[(&f, "catalogs")], docs: &[("catalogs", OPENAPI)], ..Default::default() });
    let (code, out) = run_vault(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let v = ok_answer(&e, 41);
    assert_eq!(v["notes"], "Call stage first. Never delete.", "{v}");
    let ops: Vec<&str> = v["operations"].as_array().unwrap_or_else(|| panic!("an index: {v}")).iter().filter_map(|o| o["op"].as_str()).collect();
    assert!(ops.contains(&"GET /prompts/{name}"), "{ops:?}");
    let v = ok_answer(&e, 42);
    let ops: Vec<&str> = v["operations"].as_array().unwrap().iter().filter_map(|o| o["op"].as_str()).collect();
    assert_eq!(ops, ["GET /prompts/{name}/versions", "PUT /prompts/{name}/versions"]);
}

#[test]
fn describe_text_is_revealed() {
    let srv = server();
    let e = env_claude(json!({ "turns": [[call("describe_connection", json!({"template": "catalogs"}), 41)]] }));
    let mut t = catalogs(&srv.origin());
    t.notes = "Call stage\u{202e}first.".into();
    let (pk, sk) = canary(1);
    seed_vault(&e.cfg, &[t], &[("catalogs/catalog/stage", &[("public_key", &pk), ("secret_key", &sk)])], &[(&folder(&e), "catalogs")]);
    let (code, out) = run_vault(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let v = ok_answer(&e, 41);
    assert_eq!(v["notes"], "Call stage\\u{202e}first.", "{v}");
    assert!(!v.to_string().contains('\u{202e}'));
}

#[test]
fn list_text_is_revealed() {
    let srv = server();
    let e = env_claude(json!({ "turns": [[call("list_connections", json!({}), 41), call("list_connections", json!({"project": "*"}), 42)]] }));
    let mut t = catalogs(&srv.origin());
    t.description = "Catalog\u{202e}services".into();
    let (pk, sk) = canary(1);
    let f = folder(&e);
    let tt = [t];
    seed_vault_with(&e.cfg, &Seed { templates: &tt, keys: &[("catalogs/catalog/stage", &[("public_key", &pk), ("secret_key", &sk)])], on: &[(&f, "catalogs")], labels: &[("catalogs/catalog/stage", "Coun\u{200b}cil")], ..Default::default() });
    let (code, out) = run_vault(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let v = ok_answer(&e, 41);
    assert_eq!(v["templates"][0]["description"], "Catalog\\u{202e}services", "{v}");
    let v = ok_answer(&e, 42);
    assert_eq!(v["instances"][0]["label"], "Coun\\u{200b}cil", "{v}");
    for id in [41, 42] {
        let r = mcp_response(&e, &json!(id)).unwrap().to_string();
        assert!(!r.contains('\u{202e}') && !r.contains('\u{200b}') && !r.contains("\\u202e") && !r.contains("\\u200b"), "{r}");
    }
}

#[test]
fn a_read_by_rule_answers_how_many_today() {
    let srv = server();
    let fetch = call("fetch", json!({"connection": "catalogs/catalog/stage", "method": "GET", "path": "/prompts", "query": {"since": "today"}}), 41);
    let e = claude_and_vault(json!([[fetch]]), &srv.origin());
    let (code, out) = run_vault(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let v = ok_answer(&e, 41);
    assert_eq!(v["status"], 200, "the key pair was the right one: {v}");
    let got = srv.requests();
    assert_eq!(got.len(), 1, "one request");
    assert!(got[0].target.starts_with("/p/catalog/stage/prompts"), "{}", got[0].target);
    let auth = got[0].header("authorization").map(str::to_string);
    let tr = state(&e, "a.json")["agent"]["conns"][0]["transcript"].to_string();
    assert!(tr.contains("mcp:"), "the answer reached the chat: {tr}");
    let log = std::fs::read_to_string(e.cfg.join("vault/log/catalogs.jsonl")).unwrap_or_default();
    assert!(log.contains("allowed by rule"), "the call log: {log}");
    no_canary(&e, &out, auth.as_deref());
}

/// With FERRUM_LOG=trace the app's log (its stderr, and the
/// Output panel's ring, which holds the same lines) has no form of the key pair a fetch sent. The
/// HTTP client's protocol crate logs the bytes it sends at TRACE; the app's logger keeps every
/// library but Ferrum's own at Warn.
#[test]
fn a_fetch_at_the_trace_log_level_logs_no_key() {
    let srv = server();
    let fetch = call("fetch", json!({"connection": "catalogs/catalog/stage", "method": "GET", "path": "/prompts"}), 41);
    let e = claude_and_vault(json!([[fetch]]), &srv.origin());
    let (code, out) = run_vault_env(&e, &one_turn(&e), &[("FERRUM_LOG", "trace")]);
    assert_eq!(code, 0, "{}", out.len());
    assert_eq!(ok_answer(&e, 41)["status"], 200);
    let got = srv.requests();
    assert_eq!(got.len(), 1, "the key pair was sent");
    let auth = got[0].header("authorization").map(str::to_string);
    assert!(out.contains("TRACE") || out.contains("DEBUG"), "the run logged below info: {} bytes of output", out.len());
    // the app's stderr (every log line; the ring gets the same lines) and the dump (the ring's
    // tail included)
    no_canary(&e, &out, auth.as_deref());
    // a hex dump in rows (16 bytes a row, as an HTTP library's TRACE lines print what it sent)
    // cuts every long form of the key; the hex groups of all lines joined in order undo the cut
    let hex: String = out.split_whitespace().filter(|w| (w.len() == 2 || w.len() == 4) && w.bytes().all(|b| b.is_ascii_hexdigit())).collect();
    assert_eq!(found(hex.as_bytes(), &needles(1, auth.as_deref())), None, "the log holds a hex dump of the key");
    // the encoding-independent check (the hex join above can be broken by interleaved lines):
    // no line of the HTTP library at all
    assert!(!out.contains("ureq"), "a library logged below warn");
}

// ------------------------------------------------------------------ refusals, states, ends

/// A server name that only looks like the hub's (the reserved prefix) never reaches it.
#[test]
fn a_reserved_lookalike_server_is_refused() {
    let srv = server();
    let mut c = call("list_connections", json!({}), 41);
    c["server"] = json!("ferrum__x");
    let e = claude_and_vault(json!([[c]]), &srv.origin());
    let (code, out) = run_vault(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let r = mcp_response(&e, &json!(41)).unwrap_or_else(|| panic!("no answer: {out}"));
    let ok = r.pointer("/response/subtype").and_then(Value::as_str) == Some("success");
    assert!(!ok || r.pointer("/response/response/mcp_response/error").is_some(), "{r}");
    assert_eq!(hub_of(&state(&e, "a.json"))["sent"], 0);
}

/// `vault_locked` says what is true: locked, nothing on for the folder, no
/// vault; and Vault turned off says so. Nothing is ever prompted for.
#[test]
fn vault_locked_says_what_is_true() {
    let srv = server();
    let refreshed = |e: &agent_env::Env| format!("cmd vault.refresh\nwait-for 15000 /vault/loaded == true\n{OPEN_CLAUDE}{SUBMIT}{}{}", turn_done(0), dump(e, "a.json"));
    let list = || env_claude(json!({ "turns": [[call("list_connections", json!({}), 41)]] }));
    // locked, catalogs on for the folder
    let e = claude_and_vault(json!([[call("list_connections", json!({}), 41)]]), &srv.origin());
    let (code, out) = run_vault(&e, &refreshed(&e));
    assert_eq!(code, 0, "{out}");
    let (v, err) = tool_answer(&e, &json!(41)).unwrap();
    assert!(err, "{v}");
    assert_eq!(v["error"], json!({"code": "vault_locked", "message": "the vault is locked; the user can unlock it in Ferrum's Vault view"}));
    assert_eq!(state(&e, "a.json")["quickInput"]["mode"], Value::Null, "no prompt");
    // locked, nothing on for this folder
    let e = list();
    seed_vault(&e.cfg, &[catalogs(&srv.origin())], &[], &[]);
    let (code, out) = run_vault(&e, &refreshed(&e));
    assert_eq!(code, 0, "{out}");
    let (v, _) = tool_answer(&e, &json!(41)).unwrap();
    assert_eq!(v["error"]["message"], "no connection is turned on for this folder; the user can turn one on in Ferrum's Vault view", "{v}");
    // no vault at all
    let e = list();
    let (code, out) = run_vault(&e, &refreshed(&e));
    assert_eq!(code, 0, "{out}");
    let (v, _) = tool_answer(&e, &json!(41)).unwrap();
    assert_eq!(v["error"]["message"], "there is no vault yet; the user can create one in Ferrum's Vault view", "{v}");
    // the service never used in this window: not started by the agent's call
    let e = list();
    let s = format!("{OPEN_CLAUDE}{SUBMIT}{}{}", turn_done(0), dump(&e, "a.json"));
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    let (v, _) = tool_answer(&e, &json!(41)).unwrap();
    assert_eq!(v["error"]["message"], "the vault is not open; the user can open it in Ferrum's Vault view", "{v}");
    assert_eq!(state(&e, "a.json")["vault"]["started"], false, "an agent's call never starts the service");
}

#[test]
fn vault_turned_off_refuses_the_next_call() {
    let srv = server();
    let e = claude_and_vault(json!([[call("list_connections", json!({}), 41)], [call("list_connections", json!({}), 42)]]), &srv.origin());
    let settings = json!({"ferrum.agent.defaultAgent": "claude-code", "ferrum.features.vault": false});
    let s = format!(
        "{}{OPEN_CLAUDE}{SUBMIT}{}write-file {} {}\nwait-state 10000 /features/vault/on false\n{SUBMIT}{}{}",
        unlock_lines(),
        turn_done(0),
        e.cfg.join("settings.json").display(),
        settings,
        turn_done(1),
        dump(&e, "a.json")
    );
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    ok_answer(&e, 41);
    let r = mcp_response(&e, &json!(42)).unwrap_or_else(|| panic!("no answer: {out}"));
    let m = r.pointer("/response/response/mcp_response").cloned().unwrap_or(Value::Null);
    assert_eq!(m.pointer("/error/message").and_then(Value::as_str), Some("Vault is turned off in Ferrum; the user can turn it on in the Extensions view"), "{r}");
    let h = hub_of(&state(&e, "a.json")).clone();
    assert_eq!((h["sent"].clone(), h["refused"].clone()), (json!(1), json!(1)), "{h}");
}

/// Stop closes the chat in the service.
#[test]
fn stop_closes_the_chat() {
    let srv = server();
    let e = claude_and_vault(json!([[call("list_connections", json!({}), 41), {"text": "waiting"}, {"wait_interrupt": []}]]), &srv.origin());
    let s = format!(
        "{}{OPEN_CLAUDE}{SUBMIT}wait-for 20000 /agent/conns/0/transcript contains \"waiting\"\n{}cmd workbench.action.chat.cancel\n{}{}",
        unlock_lines(),
        dump(&e, "b.json"),
        turn_done(0),
        dump(&e, "a.json")
    );
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    ok_answer(&e, 41);
    assert_eq!(hub_of(&state(&e, "b.json"))["chatsClosed"], 0);
    let h = hub_of(&state(&e, "a.json")).clone();
    assert_eq!(h["chatsClosed"], 1, "{h}");
    assert_eq!(h["calls"], 0, "{h}");
}

/// A write needs a card; it is answered `denied` when the user denies it,
/// nothing is sent, and the service lets go of the waiting call at once: 70 writes in a row
/// (more than the service's 64 waiting cards) are each denied, never `rate_limited`.
#[test]
fn write_fetches_are_denied_and_free_their_slot() {
    let srv = server();
    let writes: Vec<Value> = (0..70).map(|i| call("fetch", json!({"connection": "catalogs/catalog/stage", "method": "POST", "path": "/prompts", "body": {"n": i}}), 100 + i)).collect();
    let e = claude_and_vault(json!([writes]), &srv.origin());
    // The user denies each write's card in turn
    let deny_each: String = (1..=70).map(|i| format!("wait-for 20000 /agent/cards >= {i}\ncmd agent.denyPermission {{\"id\": {i}}}\n")).collect(); // changed step
    let s = format!("{}{OPEN_CLAUDE}{SUBMIT}{deny_each}{}{}", unlock_lines(), turn_done(0), dump(&e, "a.json")); // changed step
    let (code, out) = run_vault(&e, &s); // changed step
    assert_eq!(code, 0, "{out}");
    for i in 0..70u64 {
        let (v, err) = tool_answer(&e, &json!(100 + i)).unwrap_or_else(|| panic!("no answer to write {i}"));
        assert!(err, "{v}");
        assert_eq!(v["error"]["code"], "denied", "write {i}: {v}");
        assert_eq!(v["error"]["message"], ferrum::vault::hub::NO_CARDS, "write {i}: {v}");
    }
    assert!(srv.requests().is_empty(), "nothing was sent");
    let h = hub_of(&state(&e, "a.json")).clone();
    assert_eq!((h["sent"].clone(), h["calls"].clone()), (json!(70), json!(0)), "{h}");
}

/// A fake server whose `catalog` answers after 20 s: a read stays in flight.
fn slow_server() -> FakeServer {
    let mut s = Script::default();
    s.keys.insert("catalog/stage".into(), basic(1));
    s.faults.insert("catalog".into(), ferrum_vault::fake_http::Fault { delay_ms: 20_000, ..Default::default() });
    FakeServer::start(s).expect("the fake server")
}

/// A read in flight (allowed by rule, the server slow) when `end` runs; the chat is closed in
/// the service.
fn ended_with_a_call_in_flight(end: &str) -> Value {
    let srv = slow_server();
    let fetch = call("fetch", json!({"connection": "catalogs/catalog/stage", "method": "GET", "path": "/prompts"}), 41);
    let e = claude_and_vault(json!([[fetch]]), &srv.origin());
    let s = format!(
        "{}{OPEN_CLAUDE}{SUBMIT}wait-for 20000 /vault/hub/calls == 1
{}{end}{}",
        unlock_lines(),
        dump(&e, "b.json"),
        dump(&e, "a.json")
    );
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(hub_of(&state(&e, "b.json"))["chatsClosed"], 0);
    hub_of(&state(&e, "a.json")).clone()
}

/// The agent's exit (its connection ends) closes its chat in the service.
#[test]
fn the_agents_exit_closes_a_chat_with_a_call_in_flight() {
    let h = ended_with_a_call_in_flight("cmd agent.test.endConnection\nwait-for 20000 /agent/conns/0/exited != null\nsettle\n");
    assert_eq!(h["chatsClosed"], 1, "{h}");
    assert_eq!((h["calls"].clone(), h["attached"].clone()), (json!(0), json!([])), "{h}");
}

/// Stopping every agent (here: trust revoked) closes the chat in the service.
#[test]
fn stopping_all_agents_closes_a_chat_with_a_call_in_flight() {
    let h = ended_with_a_call_in_flight("cmd workbench.trust.set {\"trusted\": false}\nwait-for 20000 /agent/conns/0 == null\nsettle\n");
    assert_eq!(h["chatsClosed"], 1, "{h}");
    assert_eq!((h["calls"].clone(), h["attached"].clone()), (json!(0), json!([])), "{h}");
}

// ------------------------------------------------------------------ pure agreements

#[test]
fn the_reserved_name_matches_the_bridge() {
    assert_eq!(ferrum_agent::customize::RESERVED_MCP_NAME, ferrum_agent::bridge::claude::hub::RESERVED_SERVER);
    assert_eq!(ferrum_vault::hub::SERVER_NAME, ferrum_agent::bridge::claude::hub::RESERVED_SERVER);
    assert_eq!(ferrum::vault::hub::hub_server().name, ferrum_agent::bridge::claude::hub::RESERVED_SERVER);
}

#[test]
fn the_bridges_handshake_equals_the_hubs() {
    let server = ferrum::vault::hub::hub_server();
    let mut messages: Vec<Value> = ferrum_vault::hub::PROTOCOL_VERSIONS
        .iter()
        .chain(["1999-01-01"].iter())
        .map(|v| json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": v, "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}}))
        .collect();
    messages.push(json!({"jsonrpc": "2.0", "id": "p", "method": "ping"}));
    messages.push(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {}}));
    for m in messages {
        let bridge = ferrum_agent::bridge::claude::hub::local_answer(&server, &m);
        let hub = match ferrum_vault::hub::route(&m) {
            ferrum_vault::hub::Route::Reply(r) => r,
            other => panic!("the hub answers {m} at once: {other:?}"),
        };
        assert_eq!(bridge, Some(hub), "{m}");
    }
}

// ------------------------------------------------------------------ Lock When Idle

/// Mutation's second form ("armed on every routed hub call"): ten `list_connections` of the
/// agent go through the hub while Lock When Idle is set: the app's deadline stays as armed (the
/// same value, the same delay, one arming); its firing then locks.
#[test]
fn a_stream_of_agent_calls_does_not_move_the_apps_deadline() {
    let srv = server();
    let calls: Vec<Value> = (0..10).map(|i| call("list_connections", json!({}), 41 + i)).collect();
    let e = claude_and_vault(json!([calls]), &srv.origin());
    let s = format!(
        "{}cmd vault.test.confirmed {}\nwait-for 15000 /vault/idleLock/arms == 1\nsettle\n{}{OPEN_CLAUDE}{SUBMIT}{}{}fire-timer 11\nwait-for 15000 /vault/file/state == \"locked\"\nsettle\n{}",
        unlock_lines(),
        json!({"command": "vault.lockWhenIdle", "args": {"minutes": 5}}),
        dump(&e, "before.json"),
        turn_done(0),
        dump(&e, "a.json"),
        dump(&e, "locked.json")
    );
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    for i in 0..10 {
        ok_answer(&e, 41 + i);
    }
    let (b, a) = (state(&e, "before.json"), state(&e, "a.json"));
    assert!(hub_of(&a)["sent"].as_u64().unwrap_or(0) >= 10, "the calls went through the hub: {}", hub_of(&a));
    let idle = &b["vault"]["idleLock"];
    assert!(idle["at"].as_u64().is_some() && idle["arms"] == 1, "{idle}");
    let delay = idle["delayMs"].as_u64().unwrap();
    assert!(delay <= 300_000 && delay > 280_000, "{idle}");
    assert_eq!(&a["vault"]["idleLock"], idle, "the agent's calls moved nothing");
    assert!(a["timers"].as_array().is_some_and(|t| t.contains(&json!(11))));
    let l = state(&e, "locked.json");
    assert_eq!(l["vault"]["file"]["state"], "locked");
    assert!(!l["timers"].as_array().is_some_and(|t| t.contains(&json!(11))), "fired once");
    no_canary(&e, &out, None);
}
