//! The notice rows and their links, the locked
//! vault, Vault, Agents, trust and collaboration switching the hub off and on, and every way
//! a chat ends (another chat opened in its place, a new chat, deleted, its session lost). The
//! real `ferrum` in scripted headless mode with the fake `claude` (a process per chat); every
//! HTTP peer is `ferrum_vault::fake_http::FakeServer` on `127.0.0.1`.
#![cfg(unix)]

#[path = "agent_env/mod.rs"]
mod agent_env;
#[path = "agent_vault_env/mod.rs"]
mod agent_vault_env;

use agent_env::{dump, state, turn_done};
use agent_vault_env::*;
use ferrum_vault::fake_http::{Fault, FakeServer, Script};
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn call(name: &str, args: Value, id: u64) -> Value {
    json!({"mcp_call": {"name": name, "arguments": args}, "id": id})
}

fn submit(text: &str) -> String {
    format!("cmd workbench.action.chat.submit {{\"text\": \"{text}\"}}\n")
}

const NEW_CHAT: &str = "cmd workbench.action.chat.newChat\n";

/// A read of `project`'s stage (allowed by rule: no card).
fn read(project: &str, id: u64) -> Value {
    call("fetch", json!({"connection": format!("catalogs/{project}/stage"), "method": "GET", "path": "/prompts"}), id)
}

/// A fake server whose `catalog/stage` and `harbour/stage` want key pair 1; `catalog`
/// answers after 20 s (a call stays in flight), `harbour` after 3 s.
fn server() -> FakeServer {
    server_with(20_000)
}

/// [`server`] with `catalog` answering after `ms`.
fn server_with(ms: u64) -> FakeServer {
    let mut s = Script::default();
    s.keys.insert("catalog/stage".into(), basic(1));
    s.keys.insert("harbour/stage".into(), basic(1));
    s.faults.insert("catalog".into(), Fault { delay_ms: ms, ..Default::default() });
    s.faults.insert("harbour".into(), Fault { delay_ms: 3_000, ..Default::default() });
    FakeServer::start(s).expect("the fake server")
}

/// Claude Code playing `script` (`turns`, `by_text`: two chats' processes share it, their
/// request ids carry their pid), and a vault with `catalogs` (catalog/stage and harbour/stage
/// with key pair 1), on for the folder when `on`.
fn claude_and_vault(mut script: Value, origin: &str, on: bool) -> agent_env::Env {
    script["unique_rids"] = json!(true);
    let e = env_claude(script);
    let (pk, sk) = canary(1);
    let k: &[(&str, &str)] = &[("public_key", &pk), ("secret_key", &sk)];
    let f = folder(&e);
    let switched = [(f.as_str(), "catalogs")];
    seed_vault(&e.cfg, &[catalogs(origin)], &[("catalogs/catalog/stage", k), ("catalogs/harbour/stage", k)], if on { &switched } else { &[] });
    e
}

/// Script lines that write the user settings with Vault `on` and wait until the window has it.
fn vault_switch(e: &agent_env::Env, on: bool) -> String {
    let settings = json!({"ferrum.agent.defaultAgent": "claude-code", "ferrum.features.vault": on});
    format!("write-file {} {settings}\nwait-state 10000 /features/vault/on {on}\n", e.cfg.join("settings.json").display())
}

fn hub_of(a: &Value) -> &Value {
    &a["vault"]["hub"]
}

/// The error code of the tool answer to call `id` (None: a result).
fn error_code(e: &agent_env::Env, id: u64) -> Option<String> {
    let (v, err) = tool_answer(e, &json!(id)).unwrap_or_else(|| panic!("no tool answer to {id}: {:?}", claude_log(e).iter().rev().take(8).collect::<Vec<_>>()));
    err.then(|| v["error"]["code"].as_str().unwrap_or("?").to_string())
}

fn ok_answer(e: &agent_env::Env, id: u64) -> Value {
    let (v, err) = tool_answer(e, &json!(id)).unwrap_or_else(|| panic!("no tool answer to {id}: {:?}", claude_log(e).iter().rev().take(8).collect::<Vec<_>>()));
    assert!(!err, "call {id} failed: {v}");
    v
}

/// The `sdkMcpServers` each `claude` process was told, in start order.
fn told(e: &agent_env::Env) -> Vec<Value> {
    initializes(e).iter().map(|i| i.pointer("/request/sdkMcpServers").cloned().unwrap_or(json!([]))).collect()
}

/// The notice rows painted in the chat on screen.
fn painted_notices(a: &Value) -> Vec<Value> {
    a["agent"]["view"]["forge"]["notices"].as_array().cloned().unwrap_or_default()
}

/// The `Link` extras of every chat (the dump's debug lines).
fn link_rows(a: &Value) -> Vec<String> {
    a["agent"]["extras"].as_object().map(|m| m.values().flat_map(|v| v.as_array().cloned().unwrap_or_default()).filter_map(|x| x.as_str().map(str::to_string)).filter(|x| x.contains("Link {")).collect()).unwrap_or_default()
}

/// Lines of the service's call log of `catalogs` with this outcome.
fn logged(e: &agent_env::Env, outcome: &str) -> usize {
    let log = std::fs::read_to_string(e.cfg.join("vault/log/catalogs.jsonl")).unwrap_or_default();
    log.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|v| v["outcome"] == outcome).count()
}

// ------------------------------------------------------------------ notice rows

#[test]
fn off_for_the_folder_shows_the_notice_once() {
    let srv = server();
    let turns = json!([[call("list_connections", json!({}), 41), call("list_connections", json!({}), 42), {"text": "done"}]]);
    let e = claude_and_vault(json!({ "turns": turns }), &srv.origin(), false);
    let s = format!(
        "{}{OPEN_CLAUDE}{}{}settle\n{}click-at /agent/view/forge/notices/0/link\nsettle\n{}",
        unlock_lines(),
        submit("how many prompts today"),
        turn_done(0),
        dump(&e, "b.json"),
        dump(&e, "a.json")
    );
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    for id in [41, 42] {
        let v = ok_answer(&e, id);
        assert_eq!(v["templates"], json!([]), "{v}");
        assert!(v["off_in_this_folder"].as_u64().unwrap_or(0) > 0, "{v}");
    }
    let b = state(&e, "b.json");
    assert_eq!(hub_of(&b)["notices"], 1, "two calls, one notice: {}", hub_of(&b));
    assert_eq!(link_rows(&b).len(), 1, "{:?}", link_rows(&b));
    let rows = painted_notices(&b);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["text"], "Claude Code asked for your connections. None is turned on for this folder.");
    assert_eq!(rows[0]["label"], "Choose connections...");
    assert_eq!(rows[0]["command"], "vault.open");
    assert_ne!(b["sidebarActive"], "workbench.view.vault", "nothing opened before the click");
    let a = state(&e, "a.json");
    assert_eq!(a["sidebarActive"], "workbench.view.vault", "the link shows the Vault view");
    assert!(a["quickInput"].is_null(), "never the top Quick Pick: {}", a["quickInput"]);
}

/// Review Focus 1: the vault is locked (no unlock first): list and fetch answer `vault_locked`,
/// nothing prompts, the notice row offers Unlock..., and the prompt comes with the click only.
#[test]
fn a_locked_vault_answers_vault_locked_and_shows_unlock() {
    let srv = server();
    let turns = json!([[call("list_connections", json!({}), 41), read("catalog", 42), {"text": "done"}]]);
    let e = claude_and_vault(json!({ "turns": turns }), &srv.origin(), true);
    let s = format!(
        "cmd vault.refresh\nwait-for 15000 /vault/loaded == true\n{OPEN_CLAUDE}{}{}settle\n{}click-at /agent/view/forge/notices/0/link\nwait-for 5000 /quickInput/mode == \"secret\"\n{}key escape\nsettle\n",
        submit("how many prompts today"),
        turn_done(0),
        dump(&e, "b.json"),
        dump(&e, "a.json")
    );
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    for id in [41, 42] {
        assert_eq!(error_code(&e, id).as_deref(), Some("vault_locked"), "call {id}");
    }
    assert!(srv.requests().is_empty(), "nothing was sent");
    let b = state(&e, "b.json");
    assert!(b["quickInput"].is_null(), "the agent's calls prompted: {}", b["quickInput"]);
    assert_eq!(hub_of(&b)["notices"], 1, "{}", hub_of(&b));
    let rows = painted_notices(&b);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["text"], "Claude Code asked for your connections. The vault is locked.");
    assert_eq!(rows[0]["label"], "Unlock...");
    assert_eq!(rows[0]["command"], "vault.unlock");
    assert_eq!(state(&e, "a.json")["quickInput"]["mode"], "secret", "the user's click asks for the passphrase");
}

// ------------------------------------------------------------------ switching off and on

/// A read in flight (the server answers after 3 s) when `end` runs; `b.json` before it,
/// `a.json` after the turn (when `turn`) and the worker's log line (written when the response
/// came: a request on the wire is not interrupted, its result is dropped as cancelled).
fn in_flight_then(end: impl Fn(&agent_env::Env) -> String, turn: bool) -> (FakeServer, agent_env::Env) {
    let srv = server_with(3_000);
    let e = claude_and_vault(json!({ "turns": [[read("catalog", 41), {"text": "after"}]] }), &srv.origin(), true);
    let s = format!(
        "{}{OPEN_CLAUDE}{}wait-for 20000 /vault/hub/calls == 1\n{}{}{}wait 5000\n{}",
        unlock_lines(),
        submit("how many prompts today"),
        dump(&e, "b.json"),
        end(&e),
        if turn { turn_done(0) } else { String::new() },
        dump(&e, "a.json")
    );
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(hub_of(&state(&e, "b.json"))["chatsClosed"], 0);
    (srv, e)
}

/// Review Focus 5: Vault switched off with a read in flight: the agent gets `cancelled`, the
/// app holds no call, the chat is closed in the service before it stops, the request ends
/// cancelled (the call log), nothing more is sent.
#[test]
fn switching_vault_off_ends_calls_and_cards() {
    let (srv, e) = in_flight_then(|e| vault_switch(e, false), true);
    let a = state(&e, "a.json");
    assert_eq!(error_code(&e, 41).as_deref(), Some("cancelled"));
    let h = hub_of(&a);
    assert_eq!((h["calls"].clone(), h["chatsClosed"].clone()), (json!(0), json!(1)), "{h}");
    assert_eq!(h["attached"], json!([]), "{h}");
    assert_eq!(logged(&e, "cancelled"), 1, "the request ended cancelled");
    assert!(srv.requests().len() <= 1, "nothing more was sent");
}

#[test]
fn revoking_trust_ends_calls_and_cards() {
    let (srv, e) = in_flight_then(|_| "cmd workbench.trust.set {\"trusted\": false}\nwait-for 20000 /agent/conns/0 == null\n".into(), false);
    let a = state(&e, "a.json");
    let h = hub_of(&a);
    assert_eq!((h["calls"].clone(), h["chatsClosed"].clone(), h["attached"].clone()), (json!(0), json!(1), json!([])), "{h}");
    assert_eq!(logged(&e, "cancelled"), 1, "the request ended cancelled");
    assert!(srv.requests().len() <= 1, "nothing more was sent");
}

/// Connection running with the hub, Vault switched off, a new chat: its process is told no
/// server (the cell was refilled), and the old chat's process is refused.
#[test]
fn a_chat_started_after_vault_went_off_has_no_ferrum_server() {
    let srv = server();
    let by = json!({"first": [call("list_connections", json!({}), 41), {"text": "a"}], "second": [call("list_connections", json!({}), 42), {"text": "b"}]});
    let e = claude_and_vault(json!({ "by_text": by }), &srv.origin(), true);
    let s = format!("{}{OPEN_CLAUDE}{}{}{}{NEW_CHAT}{}{}{}", unlock_lines(), submit("first"), turn_done(0), vault_switch(&e, false), submit("second"), turn_done(1), dump(&e, "a.json"));
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    ok_answer(&e, 41);
    assert_eq!(told(&e), vec![json!(["ferrum"]), json!([])], "the second process is told nothing");
    let a = state(&e, "a.json");
    assert_eq!(hub_of(&a)["attached"], json!([]), "{}", hub_of(&a));
    assert_eq!(hub_of(&a)["sent"], 1, "{}", hub_of(&a));
}

/// Connection started with Vault off; Vault on; a new chat: its process names `ferrum` and
/// list works.
#[test]
fn turning_vault_on_reaches_the_next_chat() {
    let srv = server();
    let by = json!({"first": [call("list_connections", json!({}), 41), {"text": "a"}], "second": [call("list_connections", json!({}), 42), {"text": "b"}]});
    let e = claude_and_vault(json!({ "by_text": by }), &srv.origin(), true);
    std::fs::write(e.cfg.join("settings.json"), json!({"ferrum.agent.defaultAgent": "claude-code", "ferrum.features.vault": false}).to_string()).unwrap();
    let s = format!("{OPEN_CLAUDE}{}{}{}{}{NEW_CHAT}{}{}{}", submit("first"), turn_done(0), vault_switch(&e, true), unlock_lines(), submit("second"), turn_done(1), dump(&e, "a.json"));
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(told(&e), vec![json!([]), json!(["ferrum"])], "the second process is told the server");
    let v = ok_answer(&e, 42);
    assert_eq!(v["templates"][0]["name"], "catalogs", "{v}");
    let a = state(&e, "a.json");
    assert_eq!(hub_of(&a)["attached"], json!(["claude-code"]), "{}", hub_of(&a));
}

/// Collaboration hosting takes the hub (a running chat's next call is refused, a new chat is
/// told nothing) and gives it back when it ends.
#[test]
fn hosting_a_collaboration_session_takes_the_hub_and_gives_it_back() {
    let srv = server();
    let by = json!({
        "first": [call("list_connections", json!({}), 41), {"text": "a"}],
        "again": [call("list_connections", json!({}), 44), {"text": "a2"}],
        "second": [call("list_connections", json!({}), 42), {"text": "b"}],
        "third": [call("list_connections", json!({}), 43), {"text": "c"}],
    });
    let e = claude_and_vault(json!({ "by_text": by }), &srv.origin(), true);
    let link = e.root.join("link.txt");
    let s = format!(
        "{}{OPEN_CLAUDE}{}{}cmd ferrum.collab.start {{\"linkFile\": \"{}\"}}\nwait-for 20000 /collab/role == \"host\"\n{}{}{}{NEW_CHAT}{}{}cmd ferrum.collab.end\nwait-for 20000 /collab/role != \"host\"\n{NEW_CHAT}{}{}{}",
        unlock_lines(),
        submit("first"),
        turn_done(0),
        link.display(),
        dump(&e, "b.json"),
        submit("again"),
        turn_done(1),
        submit("second"),
        turn_done(2),
        submit("third"),
        turn_done(3),
        dump(&e, "a.json")
    );
    let (code, out) = run_vault_env(&e, &s, &[OVERRIDE, ("FERRUM_TEST_COLLAB", "1")]);
    assert_eq!(code, 0, "{out}");
    ok_answer(&e, 41);
    let r = mcp_response(&e, &json!(44)).unwrap_or_else(|| panic!("no answer to 44"));
    assert_eq!(r.pointer("/response/response/mcp_response/error/message").and_then(Value::as_str), Some("Ferrum's tools are not available in this window"), "{r}");
    ok_answer(&e, 43);
    assert_eq!(told(&e), vec![json!(["ferrum"]), json!([]), json!(["ferrum"])]);
    let b = state(&e, "b.json");
    assert_eq!((hub_of(&b)["servers"].clone(), hub_of(&b)["attached"].clone()), (json!(0), json!([])), "{}", hub_of(&b));
    let a = state(&e, "a.json");
    assert_eq!((hub_of(&a)["sent"].clone(), hub_of(&a)["refused"].clone()), (json!(2), json!(1)), "{}", hub_of(&a));
}

// ------------------------------------------------------------------ the guest

fn spawn(e: &agent_env::Env, cfg: &Path, name: &str, script: &str, args: &[&str]) -> Child {
    let sp = e.root.join(format!("{name}.txt"));
    std::fs::write(&sp, script).unwrap();
    let home = e.root.join(format!("{name}-home"));
    std::fs::create_dir_all(&home).unwrap();
    Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .arg("--no-render")
        .arg("--script")
        .arg(&sp)
        .args(args)
        .env("FERRUM_CONFIG_DIR", cfg)
        .env("FERRUM_STATE_DIR", cfg.join("state"))
        .env("FERRUM_TEST_COLLAB", "1")
        .env("FERRUM_TEST_VAULT_HUB", "1")
        .env("HOME", &home)
        .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()))
        .env("FERRUM_LOG", "warn")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(std::fs::File::create(e.root.join(format!("{name}.err"))).unwrap()))
        .spawn()
        .expect("spawn ferrum")
}

fn finish(mut c: Child, what: &str, e: &agent_env::Env) {
    let deadline = Instant::now() + Duration::from_secs(180);
    let code = loop {
        match c.try_wait() {
            Ok(Some(st)) => break st.code().unwrap_or(-1),
            _ if Instant::now() > deadline => {
                let _ = c.kill();
                let _ = c.wait();
                break -99;
            }
            _ => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    let err = std::fs::read_to_string(e.root.join(format!("{what}.err"))).unwrap_or_default();
    assert_eq!(code, 0, "{what}:\n{}", err.lines().rev().take(40).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n"));
}

/// A collaboration guest window (with the test switch on): no server for its agents, nothing
/// attached, nothing sent, and Claude Code cannot be started to call anyway.
#[test]
fn a_guest_window_has_no_hub() {
    let srv = server();
    let e = claude_and_vault(json!({ "turns": [[call("list_connections", json!({}), 41)]] }), &srv.origin(), true);
    let mut host = std::fs::read_to_string(e.cfg.join("settings.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or(json!({}));
    host["ferrum.collab.userName"] = json!("Sam");
    std::fs::write(e.cfg.join("settings.json"), host.to_string()).unwrap();
    let guest_cfg = e.root.join("guest-cfg");
    std::fs::create_dir_all(&guest_cfg).unwrap();
    std::fs::write(guest_cfg.join("settings.json"), json!({"ferrum.collab.userName": "Guest", "ferrum.agent.defaultAgent": "claude-code"}).to_string()).unwrap();
    let link_file = e.root.join("link.txt");
    let ws = e.ws.to_string_lossy().into_owned();
    let h = spawn(
        &e,
        &e.cfg,
        "host",
        &format!(
            "settle\ncmd ferrum.collab.start {{\"linkFile\": \"{}\"}}\nwait-for 30000 /collab/pending/0/name == \"Guest\"\ncmd ferrum.collab.accept\nwait-for 30000 /collab/participants >= 2\nwait-for 60000 /collab/participants <= 1\n",
            link_file.display()
        ),
        &[&ws],
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    let link = loop {
        if let Ok(l) = std::fs::read_to_string(&link_file)
            && l.ends_with('\n')
        {
            break l.trim().to_string();
        }
        assert!(Instant::now() < deadline, "the host wrote no link");
        std::thread::sleep(Duration::from_millis(20));
    };
    let g = spawn(
        &e,
        &guest_cfg,
        "guest",
        &format!(
            "wait-for 30000 /collab/phase == \"connected\"\nwait-for 30000 /remote/state == \"connected\"\nwait-for 20000 /workspace != null\ncmd workbench.action.chat.open\n{}{}wait 1500\n{}",
            submit("go"),
            "settle\n",
            dump(&e, "g.json")
        ),
        &["--join", &link],
    );
    finish(g, "guest", &e);
    finish(h, "host", &e);
    let g = state(&e, "g.json");
    let hub = hub_of(&g);
    assert_eq!(hub["enabled"], true, "the switch is on: {hub}");
    assert_eq!((hub["servers"].clone(), hub["attached"].clone(), hub["sent"].clone()), (json!(0), json!([]), json!(0)), "{hub}");
    assert!(initializes(&e).is_empty(), "no claude process in the guest window");
    assert!(srv.requests().is_empty());
}

// ------------------------------------------------------------------ every way a chat ends

/// A read in flight in the chat on screen when `end` runs: the agent gets `cancelled`, the
/// chat is closed in the service, the app holds no call.
fn chat_end_with_a_call_in_flight(by: Value, before: &str, end: &str) -> agent_env::Env {
    chat_end_with_a_call_in_flight_after(json!({ "by_text": by }), before, end)
}

/// [`chat_end_with_a_call_in_flight`] with the whole script of the fake (`by_text` is a
/// bare `by_text` map when the value has no `by_text` member).
fn chat_end_with_a_call_in_flight_after(script: Value, before: &str, end: &str) -> agent_env::Env {
    let script = if script.get("by_text").is_some() { script } else { json!({ "by_text": script }) };
    let srv = server();
    let e = claude_and_vault(script, &srv.origin(), true);
    let s = format!(
        "{}{OPEN_CLAUDE}{before}wait-for 20000 /vault/hub/calls == 1\n{}{end}wait-for 20000 /vault/hub/calls == 0\nsettle\n{}",
        unlock_lines(),
        dump(&e, "b.json"),
        dump(&e, "a.json")
    );
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(hub_of(&state(&e, "b.json"))["chatsClosed"], 0);
    let a = state(&e, "a.json");
    assert_eq!(hub_of(&a)["chatsClosed"], 1, "{}", hub_of(&a));
    e
}

/// A new chat on the connection: the chat it replaces ends.
#[test]
fn a_new_chat_ends_the_calls_of_the_chat_it_replaces() {
    let by = json!({"first": [read("catalog", 41), {"text": "after"}]});
    let e = chat_end_with_a_call_in_flight(by, &submit("first"), &format!("{NEW_CHAT}{}", turn_done(0)));
    assert_eq!(error_code(&e, 41).as_deref(), Some("cancelled"));
}

/// Another chat opened in the Chat tab in its place: the chat that left ends.
#[test]
fn opening_another_chat_ends_the_calls_of_the_chat_it_replaces() {
    let by = json!({"first": [{"text": "a"}], "second": [read("catalog", 51), {"text": "after"}]});
    let before = format!("{}{}{NEW_CHAT}{}", submit("first"), turn_done(0), submit("second"));
    let open = "cmd agent.test.history {\"do\": \"open\", \"agent\": \"claude-code\", \"of\": \"previous\"}\n";
    let e = chat_end_with_a_call_in_flight(by, &before, &format!("{open}{}", turn_done(1)));
    assert_eq!(error_code(&e, 51).as_deref(), Some("cancelled"));
    let a = state(&e, "a.json");
    assert_eq!(a["agent"]["conns"][0]["history"].as_array().map(Vec::len), Some(1), "the first chat is on screen again: {}", a["agent"]["conns"][0]);
}

/// Two chats, each with a read in flight: deleting one ends its call only; the other's call
/// completes.
#[test]
fn closing_the_chat_ends_its_calls_only() {
    let srv = server();
    // the first chat's read is in flight when the second chat takes its place (a chat left
    // in the background has its later calls refused, so its call starts first)
    let by = json!({"first": [read("catalog", 41), {"text": "a-after"}], "second": [read("harbour", 51), {"text": "b-after"}]}); // No sleep_ms before 41
    let e = claude_and_vault(json!({ "by_text": by }), &srv.origin(), true);
    let s = format!(
        // b.json is dumped while 41 is the one call, before the New Chat; then 51 is the one call
        "{}{OPEN_CLAUDE}{}wait-for 20000 /vault/hub/calls == 1\n{}{NEW_CHAT}{}wait-for 20000 /vault/hub/calls == 1\nwait-for 20000 /vault/hub/chatsClosed == 1\ncmd agent.test.history {{\"do\": \"delete\", \"agent\": \"claude-code\", \"of\": \"previous\"}}\nwait-for 20000 /vault/hub/calls <= 1\n{}{}{}{}",
        unlock_lines(),
        submit("first"),
        dump(&e, "b.json"), // Moved before the New Chat
        submit("second"),
        dump(&e, "c.json"),
        turn_done(1),
        turn_done(0),
        dump(&e, "a.json")
    );
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(hub_of(&state(&e, "b.json"))["chatsClosed"], 0);
    assert_eq!(error_code(&e, 41).as_deref(), Some("cancelled"), "the deleted chat's call");
    let v = ok_answer(&e, 51);
    assert_eq!(v["status"], 200, "the other chat's call completed: {v}");
    let a = state(&e, "a.json");
    assert_eq!((hub_of(&a)["chatsClosed"].clone(), hub_of(&a)["calls"].clone()), (json!(1), json!(0)), "{}", hub_of(&a));
    assert_eq!(srv.requests().iter().filter(|r| r.target.starts_with("/p/harbour/")).count(), 1);
}

/// The chat's own `claude` process exits with a call in flight: its session is lost, the
/// chat ends in the service.
#[test]
fn losing_the_session_ends_its_chat() {
    let srv = server();
    let mut fetch = read("catalog", 41);
    fetch["nowait"] = json!(true);
    let e = claude_and_vault(json!({ "turns": [[fetch, {"sleep_ms": 3000}, {"exit": 1}]] }), &srv.origin(), true);
    let s = format!("{}{OPEN_CLAUDE}{}wait-for 20000 /vault/hub/sent == 1\n{}{}settle\n{}", unlock_lines(), submit("go"), dump(&e, "b.json"), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(hub_of(&state(&e, "b.json"))["chatsClosed"], 0);
    let a = state(&e, "a.json");
    let t = a["agent"]["conns"][0]["turns"][0].to_string();
    assert!(t.contains("-31004"), "the session's process exited: {t}");
    assert_eq!((hub_of(&a)["chatsClosed"].clone(), hub_of(&a)["calls"].clone()), (json!(1), json!(0)), "{}", hub_of(&a));
}

// ------------------------------------------------------------------ pure

#[test]
fn notice_rows_are_true_and_their_commands_are_ferrums() {
    use ferrum::vault::hub::NoticeKind::*;
    for k in [NothingOn, Locked, NotOpen, NoVault, Failed] {
        let (text, label, command) = k.row();
        assert!(text.starts_with("Claude Code asked for your connections. "), "{k:?}");
        assert!(label.ends_with("...") && label.chars().next().is_some_and(char::is_uppercase), "{k:?}");
        assert!(label.chars().skip(1).all(|c| !c.is_uppercase()), "sentence case: {label}");
        assert!([ferrum::vault::hub::OPEN_VAULT, ferrum::vault::hub::UNLOCK_VAULT].contains(&command), "{k:?}");
    }
    assert!(ferrum::vault::hub::session_lost("Claude Code exited (exit code 1). Send the message again to resume the conversation. (-31004)"));
    assert!(!ferrum::vault::hub::session_lost("Claude Code: (-31004) (-32603)"));
}

// ------------------------------------------------------------------ an ended chat stays ended

/// What a call of a chat that ended in Ferrum is refused with.
const CHAT_ENDED: &str = "this chat was closed in Ferrum; the user can open it again to continue";

fn refused_with(e: &agent_env::Env, id: u64) -> Option<String> {
    let r = mcp_response(e, &json!(id)).unwrap_or_else(|| panic!("no answer to {id}"));
    r.pointer("/response/response/mcp_response/error/message").and_then(Value::as_str).map(str::to_string)
}

/// A live chat deleted while its turn goes on (in the background):
/// its next call is refused and the service gets no `HubCall`.
#[test]
fn a_deleted_chat_whose_turn_goes_on_is_refused() {
    let srv = server();
    let by = json!({"first": [{"sleep_ms": 3000}, call("list_connections", json!({}), 41), {"text": "a"}]});
    let e = claude_and_vault(json!({ "by_text": by }), &srv.origin(), true);
    let s = format!(
        "{}{OPEN_CLAUDE}{}wait-for 20000 /agent/conns/0/turns/0/running == true\n{NEW_CHAT}cmd agent.test.history {{\"do\": \"delete\", \"agent\": \"claude-code\", \"of\": \"previous\"}}\n{}{}",
        unlock_lines(),
        submit("first"),
        turn_done(0),
        dump(&e, "a.json")
    );
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(refused_with(&e, 41).as_deref(), Some(CHAT_ENDED));
    let h = hub_of(&state(&e, "a.json")).clone();
    assert_eq!((h["sent"].clone(), h["refused"].clone()), (json!(0), json!(1)), "{h}");
}

/// A chat left for a new chat has its later calls refused until it is
/// shown again; then they are served.
#[test]
fn a_chat_left_for_a_new_chat_is_refused_until_shown_again() {
    let srv = server();
    let by = json!({
        "first": [{"sleep_ms": 3000}, call("list_connections", json!({}), 41), {"text": "a"}],
        "again": [call("list_connections", json!({}), 42), {"text": "a2"}],
    });
    let e = claude_and_vault(json!({ "by_text": by }), &srv.origin(), true);
    let s = format!(
        "{}{OPEN_CLAUDE}{}wait-for 20000 /agent/conns/0/turns/0/running == true\n{NEW_CHAT}{}cmd agent.test.history {{\"do\": \"open\", \"agent\": \"claude-code\", \"of\": \"previous\"}}\nsettle\n{}{}{}",
        unlock_lines(),
        submit("first"),
        turn_done(0),
        submit("again"),
        turn_done(1),
        dump(&e, "a.json")
    );
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(refused_with(&e, 41).as_deref(), Some(CHAT_ENDED));
    let v = ok_answer(&e, 42);
    assert_eq!(v["templates"][0]["name"], "catalogs", "served once shown again: {v}");
    let h = hub_of(&state(&e, "a.json")).clone();
    assert_eq!((h["sent"].clone(), h["refused"].clone()), (json!(1), json!(1)), "{h}");
}

/// A chat left for a new chat whose process then exits: the runtime keeps its session, so
/// opening it again shows it (its calls are served) and its next message starts a new process.
#[test]
fn an_ended_chat_resumed_in_a_new_process_is_served() {
    let srv = server();
    let by = json!({
        "first": [{"sleep_ms": 3000}, {"exit": 1}],
        "again": [call("list_connections", json!({}), 42), {"text": "a2"}],
    });
    let e = claude_and_vault(json!({ "by_text": by }), &srv.origin(), true);
    let s = format!(
        "{}{OPEN_CLAUDE}{}wait-for 20000 /agent/conns/0/turns/0/running == true\n{NEW_CHAT}{}{}cmd agent.test.history {{\"do\": \"open\", \"agent\": \"claude-code\", \"of\": \"previous\"}}\nsettle\n{}{}{}",
        unlock_lines(),
        submit("first"),
        turn_done(0),
        dump(&e, "b.json"),
        submit("again"),
        turn_done(1),
        dump(&e, "a.json")
    );
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(hub_of(&state(&e, "b.json"))["ended"], 1, "the chat left for a new chat is ended");
    assert_eq!(initializes(&e).len(), 2, "the chat resumed in a new process");
    let v = ok_answer(&e, 42);
    assert_eq!(v["templates"][0]["name"], "catalogs", "served once its session started again: {v}");
    let h = hub_of(&state(&e, "a.json")).clone();
    assert_eq!((h["sent"].clone(), h["refused"].clone(), h["ended"].clone()), (json!(1), json!(0), json!(0)), "{h}");
}

/// Another agent is on screen and a live Claude Code chat is opened from
/// the chat list: the Claude Code chat it replaces on that connection ends.
#[test]
fn opening_a_live_chat_of_another_agent_ends_the_one_it_replaces() {
    let by = json!({"first": [{"text": "a"}], "second": [read("catalog", 51), {"text": "after"}]});
    let before = format!(
        "{}{}{NEW_CHAT}{}wait-for 20000 /vault/hub/calls == 1\nwait-for 60000 /agent/availKind/fake == \"ready\"\ncmd agent.test.welcome {{\"do\": \"pick\", \"agent\": \"fake\"}}\nwait-for 5000 /agent/selected == \"fake\"\n",
        submit("first"),
        turn_done(0),
        submit("second")
    );
    let open = "cmd agent.test.history {\"do\": \"open\", \"agent\": \"claude-code\", \"of\": \"previous\"}\n";
    let e = chat_end_with_a_call_in_flight_after(by, &before, &format!("{open}{}", turn_done(1)));
    assert_eq!(error_code(&e, 51).as_deref(), Some("cancelled"));
    let a = state(&e, "a.json");
    let c = &a["agent"]["conns"][0];
    assert_eq!(c["history"].as_array().map(Vec::len), Some(1), "the replaced chat is in the list: {c}");
}

/// A new session becomes ready while another chat is current on the
/// connection (that chat was opened while the new one was starting): the one it replaces ends.
#[test]
fn a_session_ready_that_replaces_the_current_chat_ends_it() {
    let by = json!({"first": [{"sleep_ms": 1500}, read("catalog", 41), {"text": "a"}], "second": [{"text": "b"}]});
    let before = format!(
        "{}wait-for 20000 /agent/conns/0/turns/0/running == true\n{NEW_CHAT}{}wait-for 5000 /agent/conns/0/creatingSession == true\ncmd agent.test.history {{\"do\": \"open\", \"agent\": \"claude-code\", \"of\": \"previous\"}}\n",
        submit("first"),
        submit("second")
    );
    let e = chat_end_with_a_call_in_flight_after(json!({"by_text": by, "init_delay_ms": 4000}), &before, &turn_done(1));
    assert_eq!(error_code(&e, 41).as_deref(), Some("cancelled"));
}

// ------------------------------------------------------------------ Agent Mode

/// An Agent Mode window on a TRUSTED project folder (`--agent <folder>`, the test switch on):
/// no `ferrum` server is attached or told, the agent's calls are refused, and the fake server
/// receives nothing
#[test]
fn an_agent_mode_window_on_a_trusted_folder_has_no_hub() {
    if agent_env::remote() {
        return;
    }
    let srv = server_with(10);
    let e = claude_and_vault(json!({ "turns": [[call("list_connections", json!({}), 41), read("harbour", 42), {"text": "a"}]] }), &srv.origin(), true);
    let s = format!("{}{OPEN_CLAUDE}{}{}{}", unlock_lines(), submit("first"), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run_vault_agent_mode(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["mode"], "agent", "the window is in Agent Mode");
    let h = hub_of(&a);
    assert_eq!((h["servers"].clone(), h["attached"].clone(), h["sent"].clone()), (json!(0), json!([]), json!(0)), "{h}");
    assert_eq!(told(&e), vec![json!([])], "the process is told no server");
    assert!(srv.requests().is_empty(), "the fake server received nothing");
}

/// A chat with the hub; the window switches to Agent Mode: the connection loses the server
/// (its next call is refused with the reason); back to the IDE: a new chat is told it again.
#[test]
fn switching_to_agent_mode_detaches_and_back_attaches() {
    let srv = server_with(10);
    let by = json!({
        "first": [call("list_connections", json!({}), 41), {"text": "a"}],
        "again": [call("list_connections", json!({}), 42), {"text": "a2"}],
        "third": [call("list_connections", json!({}), 43), {"text": "c"}],
    });
    let e = claude_and_vault(json!({ "by_text": by }), &srv.origin(), true);
    let s = format!(
        "{}{OPEN_CLAUDE}{}{}cmd ferrum.mode.agent\nwait-for 10000 /mode == \"agent\"\n{}{}{}cmd ferrum.mode.openInEditor\nwait-for 10000 /mode == \"ide\"\n{NEW_CHAT}{}{}{}",
        unlock_lines(),
        submit("first"),
        turn_done(0),
        dump(&e, "b.json"),
        submit("again"),
        turn_done(1),
        submit("third"),
        turn_done(2),
        dump(&e, "a.json")
    );
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    ok_answer(&e, 41);
    let r = mcp_response(&e, &json!(42)).unwrap_or_else(|| panic!("no answer to 42"));
    assert_eq!(r.pointer("/response/response/mcp_response/error/message").and_then(Value::as_str), Some(ferrum::vault::hub::IN_AGENT_MODE), "{r}");
    let b = state(&e, "b.json");
    assert_eq!((hub_of(&b)["servers"].clone(), hub_of(&b)["attached"].clone()), (json!(0), json!([])), "{}", hub_of(&b));
    ok_answer(&e, 43);
    let a = state(&e, "a.json");
    assert_eq!(hub_of(&a)["attached"], json!(["claude-code"]), "{}", hub_of(&a));
    assert_eq!(told(&e).last(), Some(&json!(["ferrum"])), "the chat after the switch back is told the server");
}

/// A read in flight when the window switches to Agent Mode ends as Vault-off does: the agent
/// gets `cancelled`, the request ends cancelled, nothing more is sent.
#[test]
fn switching_to_agent_mode_ends_calls_in_flight() {
    let (srv, e) = in_flight_then(|_| "cmd ferrum.mode.agent\nwait-for 10000 /mode == \"agent\"\n".into(), true);
    let a = state(&e, "a.json");
    assert_eq!(error_code(&e, 41).as_deref(), Some("cancelled"));
    let h = hub_of(&a);
    assert_eq!((h["calls"].clone(), h["attached"].clone()), (json!(0), json!([])), "{h}");
    assert_eq!(logged(&e, "cancelled"), 1, "the request ended cancelled");
    assert!(srv.requests().len() <= 1, "nothing more was sent");
}
