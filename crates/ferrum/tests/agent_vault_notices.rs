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

const NEW_CHAT: &str = "cmd workbench.action.chat.newChat {\"agent\": \"claude-code\"}\n"; // Names the agent it gets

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
    assert_eq!(rows[0]["text"], "Claude Code asked for your keys. None is on for this folder.");
    assert_eq!(rows[0]["label"], "Choose keys...");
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
    assert_eq!(rows[0]["text"], "Claude Code asked for your keys. The vault is locked.");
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
    // The new chat names its agent and waits for the settings rewrite's re-detection (a named agent that is not ready shows its step)
    let s = format!("{}{OPEN_CLAUDE}{}{}{}wait-for 15000 /agent/availKind/claude-code == \"ready\"\ncmd workbench.action.chat.newChat {{\"agent\": \"claude-code\"}}\n{}{}{}", unlock_lines(), submit("first"), turn_done(0), vault_switch(&e, false), submit("second"), turn_done(1), dump(&e, "a.json"));
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    ok_answer(&e, 41);
    assert_eq!(told(&e), vec![json!(["ferrum", "ferrum_editor"]), json!(["ferrum_editor"])], "the second process is told no Vault server");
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
    assert_eq!(told(&e), vec![json!(["ferrum_editor"]), json!(["ferrum", "ferrum_editor"])], "the second process is told the server");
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
    let (code, out) = run_vault_env(&e, &s, &[("FERRUM_TEST_COLLAB", "1")]);
    assert_eq!(code, 0, "{out}");
    ok_answer(&e, 41);
    let r = mcp_response(&e, &json!(44)).unwrap_or_else(|| panic!("no answer to 44"));
    assert_eq!(r.pointer("/response/response/mcp_response/error/message").and_then(Value::as_str), Some("Ferrum's tools are not available in this window"), "{r}");
    ok_answer(&e, 43);
    assert_eq!(told(&e), vec![json!(["ferrum", "ferrum_editor"]), json!([]), json!(["ferrum", "ferrum_editor"])]);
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

/// A collaboration guest window (the hub verified): no server for its agents, nothing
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
    assert_eq!(hub["enabled"], true, "verified: {hub}");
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
    let by = json!({"first": [read("catalog", 41), {"text": "a-after"}], "second": [read("harbour", 51), {"text": "b-after"}]}); // no sleep_ms before 41
    let e = claude_and_vault(json!({ "by_text": by }), &srv.origin(), true);
    let s = format!(
        // b.json is dumped while 41 is the one call, before the New Chat; then 51 is the one call
        "{}{OPEN_CLAUDE}{}wait-for 20000 /vault/hub/calls == 1\n{}{NEW_CHAT}{}wait-for 20000 /vault/hub/calls == 1\nwait-for 20000 /vault/hub/chatsClosed == 1\ncmd agent.test.history {{\"do\": \"delete\", \"agent\": \"claude-code\", \"of\": \"previous\"}}\nwait-for 20000 /vault/hub/calls <= 1\n{}{}{}{}",
        unlock_lines(),
        submit("first"),
        dump(&e, "b.json"),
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
        assert!(text.starts_with("Claude Code asked for your keys. "), "{k:?}");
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
/// receives nothing.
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
    assert_eq!(told(&e), vec![json!(["ferrum_editor"])], "the process is told no Vault server (the editor tools' server is its own)");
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
    assert_eq!(told(&e).last(), Some(&json!(["ferrum", "ferrum_editor"])), "the chat after the switch back is told the server");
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

// ------------------------------------------------------------------ Vault in Agent Mode

/// What a waiting card of an Agent Mode window says when Vault in Agent Mode went off.
const AGENT_MODE_OFF_LABEL: &str = "Cancelled (Vault was turned off for Agent Mode)";
/// The question the row's switch asks before it turns the choice on.
const TURN_ON_QUESTION: &str = "Let Agent Mode chats use the Vault?";
/// Why a scratch chat has no hub (`vault::hub::IN_SCRATCH`).
const IN_SCRATCH: &str = "chats without a project cannot use Ferrum's tools";
/// The scratch folder's switch reason and details line.
const SCRATCH_SENTENCE: &str = "Chats without a project cannot use keys.";
/// A write that was being sent when its call ended in Ferrum (`vault::hub::MAY_HAVE_BEEN_SENT`).
const MAY_HAVE_BEEN_SENT: &str = "the call ended in Ferrum while its request was being sent; it may have been applied, so check before sending it again";
/// Shows the Vault view (Agent Mode: its page) and waits for the row's switch.
const SHOW_VAULT: &str = "cmd workbench.view.vault\nwait-for 15000 /vault/agentMode/switch != null\nsettle\n";
/// The row's own switch clicked, then the question answered Turn On by a focus move after its
/// input guard.
const TURN_ON: &str = "click-at /vault/agentMode/switch\nwait-for 5000 /modal != null\nadvance 500\ntype agent mode\nadvance 500\nkey tab\nkey enter\nwait-for 15000 /vault/agentMode/on == true\nsettle\n"; // (the phrase is typed first, then the guard it restarts)
/// The phrase the question asks to be typed before Turn On answers.
const PHRASE_LINE: &str = "Type agent mode to turn it on.";
const OFF_BY_COMMAND: &str = "cmd vault.setAgentMode {\"on\": false}\nwait-for 15000 /vault/agentMode/on == false\n";
const STOP: &str = "cmd workbench.action.chat.cancel\n";

/// A write of catalog's stage (a card asks first).
fn write(id: u64) -> Value {
    call("fetch", json!({"connection": "catalogs/catalog/stage", "method": "POST", "path": "/prompts", "body": {"name": "a"}}), id)
}

/// The step sent without waiting for its answer.
fn nowait(mut v: Value) -> Value {
    v["nowait"] = json!(true);
    v["quiet"] = json!(true);
    v
}

/// `HOME` and `USERPROFILE` in the test's directory, and `more`.
fn vars<'a>(home: &'a str, more: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut v = vec![("HOME", home), ("USERPROFILE", home)];
    v.extend_from_slice(more);
    v
}

fn home_of(e: &agent_env::Env) -> String {
    let h = e.root.join("home");
    std::fs::create_dir_all(&h).unwrap();
    h.to_string_lossy().into_owned()
}

/// Vault in Agent Mode turned on in the seeded vault through the service's own command (the
/// sealed copy, then `connections.json`), as the user's Turn On would.
fn seed_agent_mode_on(e: &agent_env::Env) {
    use ferrum_vault::service::{Command as Vc, Event, Service, ServiceConfig};
    let config = ServiceConfig {
        config_dir: e.cfg.clone(),
        keystore: std::sync::Arc::new(ferrum_vault::keystore::MemoryKeyStore::unavailable("no keyring in the tests")),
        clock: std::sync::Arc::new(ferrum_vault::engine::SystemClock::new()),
        wall: std::sync::Arc::new(std::time::SystemTime::now), // (the new ServiceConfig member wall)
        kdf: ferrum_vault::vault_file::KdfParams { m_kib: 64, t: 1, p: 1 },
        protection_switch: false, // (the new ServiceConfig member; no switch here)
        os_roots: false,
        version: "test".into(),
        user_key: None,
    };
    let (s, rx) = Service::start(config, std::sync::Arc::new(|| {}));
    for c in [Vc::Load, Vc::Unlock { passphrase: ferrum_vault::secret::SecretValue::from_str_copy(PASS) }, Vc::SetAgentMode { on: true }] {
        let id = s.send(c);
        loop {
            match rx.recv_timeout(Duration::from_secs(60)).expect("no event within 60 s") {
                Event::Finished { id: got, result } if got == id => {
                    if let Err(f) = result {
                        panic!("a seeding command failed: {}", f.message);
                    }
                    break;
                }
                _ => {}
            }
        }
    }
    drop(s);
}

/// `connections.json` of the test's vault.
fn connections_path(e: &agent_env::Env) -> std::path::PathBuf {
    e.cfg.join(ferrum_vault::store::DIR_NAME).join("connections.json")
}

fn file_agent_mode(e: &agent_env::Env) -> bool {
    let c: Value = serde_json::from_str(&std::fs::read_to_string(connections_path(e)).unwrap_or_default()).unwrap_or(Value::Null);
    c["agent_mode"] == json!(true)
}

fn agent_mode_of(a: &Value) -> &Value {
    &a["vault"]["agentMode"]
}

fn card(a: &Value, i: usize) -> &Value {
    &a["agent"]["cards"][i]
}

fn error_of(e: &agent_env::Env, id: u64) -> (String, String) {
    let (v, err) = tool_answer(e, &json!(id)).unwrap_or_else(|| panic!("no tool answer to {id}: {:?}", claude_log(e).iter().rev().take(8).collect::<Vec<_>>()));
    assert!(err, "call {id} was not refused: {v}");
    (v["error"]["code"].as_str().unwrap_or("?").to_string(), v["error"]["message"].as_str().unwrap_or("?").to_string())
}

/// An Agent Mode window on a trusted project folder: no hub while Vault in Agent Mode is off
/// (before the vault opened in this run too); the row's switch and the dialog's Turn On attach
/// it, and a read allowed by rule runs; turning it off detaches it and a waiting card ends,
/// saying why.
#[test]
fn agent_mode_on_a_trusted_folder_attaches_only_when_turned_on() {
    if agent_env::remote() {
        return;
    }
    let srv = server_with(10);
    let e = claude_and_vault(json!({ "turns": [[read("harbour", 41), write(42), {"text": "a"}]] }), &srv.origin(), true);
    let s = format!(
        "settle\n{}{}{}{SHOW_VAULT}{TURN_ON}{}{OPEN_CLAUDE}{}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{}{OFF_BY_COMMAND}wait-for 20000 /vault/hub/waiting == 0\nsettle\n{}{}{}",
        dump(&e, "b0.json"),
        unlock_lines(),
        dump(&e, "b1.json"),
        dump(&e, "c.json"),
        submit("first"),
        dump(&e, "d.json"),
        dump(&e, "o.json"),
        turn_done(0),
        dump(&e, "a.json")
    );
    let (code, out) = run_vault_agent_mode(&e, &s);
    // the first step (written before anything else ran)
    let b0 = state(&e, "b0.json");
    assert_eq!(b0["mode"], "agent", "the window is in Agent Mode");
    assert_eq!(hub_of(&b0)["servers"], 0, "no hub before the choice is known: {}", hub_of(&b0));
    assert_eq!(code, 0, "{out}");
    let b1 = state(&e, "b1.json");
    assert_eq!(hub_of(&b1)["servers"], 0, "no hub while the choice is off: {}", hub_of(&b1));
    assert_eq!((agent_mode_of(&b1)["on"].clone(), agent_mode_of(&b1)["seen"].clone()), (json!(false), json!(false)), "{}", agent_mode_of(&b1));
    let c = state(&e, "c.json");
    assert_eq!(c["modal"], Value::Null, "{}", c["modal"]);
    assert_eq!((agent_mode_of(&c)["on"].clone(), agent_mode_of(&c)["seen"].clone()), (json!(true), json!(true)), "{}", agent_mode_of(&c));
    assert_eq!(hub_of(&c)["servers"], 1, "turned on: {}", hub_of(&c));
    let v = ok_answer(&e, 41);
    assert_eq!(v["status"], 200, "the read allowed by rule ran: {v}");
    assert_eq!(told(&e), vec![json!(["ferrum", "ferrum_editor"])], "the chat's process is told the server");
    let d = state(&e, "d.json");
    assert_eq!(hub_of(&d)["waiting"], 1, "{}", hub_of(&d));
    let o = state(&e, "o.json");
    assert_eq!((hub_of(&o)["servers"].clone(), hub_of(&o)["attached"].clone()), (json!(0), json!([])), "turned off: {}", hub_of(&o));
    assert_eq!(card(&o, 0)["answer"], AGENT_MODE_OFF_LABEL, "{}", card(&o, 0));
    assert_eq!(error_of(&e, 42).0, "cancelled");
    assert!(!file_agent_mode(&e), "the file says off");
    assert!(srv.requests().iter().all(|r| !r.target.starts_with("/p/catalog/")), "the write was never sent");
}

/// `connections.json` written by another program with `"agent_mode": true`, and a settings.json
/// key of the same name: the vault opens with the drift row, Agent Mode gets no hub, and the fake
/// server receives nothing.
#[test]
fn a_settings_or_file_edit_does_not_turn_agent_mode_on() {
    if agent_env::remote() {
        return;
    }
    let srv = server_with(10);
    let e = claude_and_vault(json!({ "turns": [[call("list_connections", json!({}), 41), read("harbour", 42), {"text": "a"}]] }), &srv.origin(), true);
    let mut c: Value = serde_json::from_str(&std::fs::read_to_string(connections_path(&e)).unwrap()).unwrap();
    c["agent_mode"] = json!(true);
    std::fs::write(connections_path(&e), c.to_string()).unwrap();
    let settings = json!({"ferrum.agent.defaultAgent": "claude-code", "agent_mode": true, "ferrum.vault.agentMode": true, "vault.agentMode": true});
    std::fs::write(e.cfg.join("settings.json"), settings.to_string()).unwrap();
    let s = format!("{}wait-for 15000 /vault/drift/0 != null\n{OPEN_CLAUDE}{}{}{}", unlock_lines(), submit("first"), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run_vault_agent_mode(&e, &s);
    assert_eq!(code, 0, "{out}");
    // the service's own check alone keeps this
    assert!(srv.requests().is_empty(), "the fake server received nothing: {:?}", srv.requests().iter().map(|r| r.target.clone()).collect::<Vec<_>>());
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["drift"][0]["what"], "Vault in Agent Mode", "the drift row: {}", a["vault"]["drift"]);
    assert_eq!((agent_mode_of(&a)["on"].clone(), agent_mode_of(&a)["seen"].clone()), (json!(false), json!(false)), "{}", agent_mode_of(&a));
    let h = hub_of(&a);
    assert_eq!((h["servers"].clone(), h["attached"].clone(), h["sent"].clone()), (json!(0), json!([]), json!(0)), "{h}");
    assert_eq!(told(&e), vec![json!(["ferrum_editor"])], "the process is told no Vault server (the editor tools' server is its own)");
}

/// Vault in Agent Mode on, a chat without a project (its scratch folder): no hub, the template's
/// switch is disabled with the scratch sentence, nothing reaches the service.
#[test]
fn a_scratch_chat_never_gets_the_hub() {
    if agent_env::remote() {
        return;
    }
    let srv = server_with(10);
    let e = claude_and_vault(json!({ "turns": [[call("list_connections", json!({}), 41), read("harbour", 42), {"text": "a"}]] }), &srv.origin(), true);
    seed_agent_mode_on(&e);
    let root = e.root.join("scratch");
    let xdg = e.root.join("xdg");
    let select = "cmd vault.test.select {\"key\": \"t:catalogs\"}\nwait-for 5000 /vault/tree/selected == \"t:catalogs\"\nsettle\n";
    let s = format!(
        "{}{}cmd ferrum.agentMode.test.newChatNoProject\n{OPEN_CLAUDE}{}{}cmd workbench.view.vault\nwait-for 15000 /vault/tree/painted > 0\n{select}{}",
        unlock_lines(),
        dump(&e, "b.json"),
        submit("first"),
        turn_done(0),
        dump(&e, "a.json")
    );
    let home = home_of(&e);
    let (root_s, xdg_s) = (p_of(&root), p_of(&xdg));
    let (code, out) = agent_env::run_local_env(&e, &s, &[], &vars(&home, &[("FERRUM_SCRATCH_DIR", &root_s), ("XDG_DATA_HOME", &xdg_s)]));
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert_eq!(agent_mode_of(&b)["on"], true, "the choice is on in this run: {}", agent_mode_of(&b));
    let a = state(&e, "a.json");
    assert_eq!(a["agentMode"]["project"]["scratch"], true, "a scratch chat: {}", a["agentMode"]["project"]);
    let h = hub_of(&a);
    assert_eq!((h["servers"].clone(), h["attached"].clone(), h["sent"].clone()), (json!(0), json!([]), json!(0)), "{h}");
    assert_eq!(h["why"], IN_SCRATCH, "{h}");
    assert_eq!(a["vault"]["folder"]["switch"], "scratch", "{}", a["vault"]["folder"]);
    let rows = a["vault"]["tree"]["list"].as_array().cloned().unwrap_or_default();
    let t = rows.iter().find(|r| r["key"] == "t:catalogs").expect("the template row");
    assert_eq!((t["switch"]["enabled"].clone(), t["switch"]["reason"].clone()), (json!(false), json!(SCRATCH_SENTENCE)), "{t}");
    // under the key's card, or as a detail line where there is no card
    assert!(rows.iter().any(|r| matches!(r["kind"].as_str(), Some("Detail" | "CardText")) && r["text"] == SCRATCH_SENTENCE), "the view says it: {rows:?}");
    assert_eq!(told(&e), vec![json!(["ferrum_editor"])], "the process is told no Vault server (the editor tools' server is its own)");
    assert!(srv.requests().is_empty());
}

fn p_of(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Keybindings the agent could write: `vault.setAgentMode` with `{"on": true}`, through
/// `vault.test.confirmed` with `"confirmed": true`, and with no argument. None raises the
/// question, and Left, Left, Enter after them answers nothing: the choice stays off.
#[test]
fn a_bound_set_agent_mode_never_asks() {
    let srv = server_with(10);
    let e = claude_and_vault(json!({ "turns": [] }), &srv.origin(), true);
    let b = json!([
        {"key": "left", "command": "vault.setAgentMode", "args": {"on": true}},
        {"key": "ctrl+alt+k", "command": "vault.test.confirmed", "args": {"command": "vault.setAgentMode", "args": {"on": true, "confirmed": true}}},
        {"key": "ctrl+alt+j", "command": "vault.setAgentMode"}
    ]);
    std::fs::write(e.cfg.join("keybindings.json"), b.to_string()).unwrap();
    let s = format!(
        "{}settle\nkey left\nwait 300\nsettle\n{}key ctrl+alt+k\nwait 300\nsettle\n{}key ctrl+alt+j\nwait 300\nsettle\n{}advance 500\nkey left\nkey left\nkey enter\nwait 300\nsettle\n{}",
        unlock_lines(),
        dump(&e, "k1.json"),
        dump(&e, "k2.json"),
        dump(&e, "k3.json"),
        dump(&e, "a.json")
    );
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    for n in ["k1.json", "k2.json", "k3.json", "a.json"] {
        let x = state(&e, n);
        assert_eq!(x["modal"], Value::Null, "{n}: no question: {}", x["modal"]);
        assert_eq!(agent_mode_of(&x)["on"], false, "{n}: {}", agent_mode_of(&x));
    }
    assert_eq!(state(&e, "k1.json")["sidebarActive"], "workbench.view.vault", "the command shows the Vault view");
    assert!(agent_mode_of(&state(&e, "k1.json"))["row"].is_array(), "with the row in view: {}", agent_mode_of(&state(&e, "k1.json")));
    assert!(!file_agent_mode(&e), "nothing written");
}

/// `vault.open` selects the first connection row (Space there never asks about Agent Mode); a
/// click on the row's own switch asks, and so does Space on the row.
#[test]
fn the_choice_is_turned_on_only_from_its_row() {
    let srv = server_with(10);
    let e = claude_and_vault(json!({ "turns": [] }), &srv.origin(), true);
    let s = format!(
        "{}{SHOW_VAULT}click-at /vault/agentMode/row\nsettle\n{}cmd vault.open\nwait-for 15000 /vault/tree/selected != null\nsettle\nkey space\nwait 300\nsettle\n{}click-at /vault/agentMode/switch\nwait-for 5000 /modal != null\nsettle\n{}advance 500\nkey escape\nwait-for 5000 /modal == null\nclick-at /vault/agentMode/row\nsettle\nkey space\nwait-for 5000 /modal != null\nsettle\n{}",
        unlock_lines(),
        dump(&e, "r.json"),
        dump(&e, "o.json"),
        dump(&e, "q.json"),
        dump(&e, "k.json")
    );
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    let r = state(&e, "r.json");
    assert_eq!(r["modal"], Value::Null, "a click on the row (not its switch) asks nothing");
    assert_eq!(agent_mode_of(&r)["selected"], true, "{}", agent_mode_of(&r));
    let o = state(&e, "o.json");
    assert_eq!(o["vault"]["tree"]["selected"], "t:catalogs", "vault.open selects the first connection row");
    assert_eq!(agent_mode_of(&o)["selected"], false, "{}", agent_mode_of(&o));
    assert_eq!(o["modal"], Value::Null, "Space there asks nothing about Agent Mode: {}", o["modal"]);
    assert_eq!(agent_mode_of(&o)["on"], false);
    let q = state(&e, "q.json");
    assert_eq!(q["modal"]["message"], TURN_ON_QUESTION, "{}", q["modal"]);
    assert_eq!(q["modal"]["buttons"], json!(["Turn On", "Cancel"]));
    assert_eq!(q["modal"]["default"], "Cancel");
    let k = state(&e, "k.json");
    assert_eq!((k["modal"]["message"].clone(), agent_mode_of(&k)["selected"].clone()), (json!(TURN_ON_QUESTION), json!(true)), "Space on the row asks: {}", k["modal"]);
}

/// Driven by the row's switch: nothing changes until the dialog's Turn On after its guard;
/// Enter on the default cancels.
#[test]
fn the_choice_needs_the_dialog_not_arguments() {
    let srv = server_with(10);
    let e = claude_and_vault(json!({ "turns": [] }), &srv.origin(), true);
    let s = format!(
        "{}{SHOW_VAULT}click-at /vault/agentMode/switch\nwait-for 5000 /modal != null\nsettle\n{}advance 500\nkey enter\nwait-for 5000 /modal == null\nsettle\n{}{TURN_ON}{}",
        unlock_lines(),
        dump(&e, "q.json"),
        dump(&e, "c.json"),
        dump(&e, "t.json")
    );
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = state(&e, "q.json");
    assert_eq!(q["modal"]["message"], TURN_ON_QUESTION);
    assert!(q["modal"]["detail"].as_str().is_some_and(|d| d.contains("Chats without a project never use the Vault.")), "{}", q["modal"]);
    assert_eq!(agent_mode_of(&q)["on"], false, "the question alone changes nothing");
    let c = state(&e, "c.json");
    assert_eq!(agent_mode_of(&c)["on"], false, "Enter on the default cancels: {}", agent_mode_of(&c));
    let t = state(&e, "t.json");
    assert_eq!(agent_mode_of(&t)["on"], true, "{}", agent_mode_of(&t));
    assert!(!t["toasts"].to_string().contains("still off"), "the answer and the row agree: {}", t["toasts"]);
    assert!(file_agent_mode(&e), "the file says on");
}

/// Vault in Agent Mode turned off in an Agent Mode window: an allowed write being sent is answered
/// `connection_lost` (it may have been applied), a waiting card ends saying why.
#[test]
fn turning_agent_mode_off_ends_calls_in_flight() {
    if agent_env::remote() {
        return;
    }
    let srv = server();
    let e = claude_and_vault(json!({ "turns": [[nowait(write(41)), nowait(write(42)), {"wait_interrupt": []}]] }), &srv.origin(), true);
    seed_agent_mode_on(&e);
    let s = format!(
        "{}{OPEN_CLAUDE}{}wait-for 20000 /vault/hub/waiting == 2\nwait-for 20000 /agent/cards >= 2\nsettle\nwait 100\nadvance 500\ncmd agent.test.answer {{\"id\": 1, \"option\": 1}}\nwait-for 20000 /vault/hub/waiting == 1\nwait 1000\nsettle\n{}{OFF_BY_COMMAND}wait-for 20000 /vault/hub/calls == 0\nsettle\n{}{STOP}{}",
        unlock_lines(),
        submit("first"),
        dump(&e, "b.json"),
        dump(&e, "a.json"),
        turn_done(0)
    );
    let (code, out) = run_vault_agent_mode(&e, &s);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert_eq!((hub_of(&b)["calls"].clone(), hub_of(&b)["waiting"].clone()), (json!(2), json!(1)), "one running, one waiting: {}", hub_of(&b));
    assert_eq!(error_of(&e, 41), ("connection_lost".into(), MAY_HAVE_BEEN_SENT.into()));
    assert_eq!(error_of(&e, 42).0, "cancelled");
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 1)["answer"], AGENT_MODE_OFF_LABEL, "{}", card(&a, 1));
    assert_eq!((hub_of(&a)["attached"].clone(), hub_of(&a)["servers"].clone()), (json!([]), json!(0)), "{}", hub_of(&a));
}

/// A call made by the editor window waits on a card; the window enters Agent Mode with Vault in
/// Agent Mode on, then the choice goes off: the card has ended and the service was told to let
/// the call go (the service holds it as an editor window's).
#[test]
fn a_call_made_before_the_switch_ends_when_the_choice_goes_off() {
    if agent_env::remote() {
        return;
    }
    let srv = server_with(10);
    let e = claude_and_vault(json!({ "turns": [[nowait(write(41)), {"wait_interrupt": []}]] }), &srv.origin(), true);
    seed_agent_mode_on(&e);
    let s = format!(
        "{}{OPEN_CLAUDE}{}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{}cmd ferrum.mode.agent\nwait-for 10000 /mode == \"agent\"\nsettle\n{}{OFF_BY_COMMAND}settle\n{}{STOP}{}",
        unlock_lines(),
        submit("first"),
        dump(&e, "b.json"),
        dump(&e, "s.json"),
        dump(&e, "a.json"),
        turn_done(0)
    );
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert_eq!((hub_of(&b)["waiting"].clone(), hub_of(&b)["cancels"].clone()), (json!(1), json!(0)), "{}", hub_of(&b));
    let s = state(&e, "s.json");
    assert_eq!(s["mode"], "agent");
    assert_eq!(hub_of(&s)["servers"], 1, "the choice is on: {}", hub_of(&s));
    let a = state(&e, "a.json");
    assert!(card(&a, 0)["answer"].is_string(), "the card ended: {}", card(&a, 0));
    let h = hub_of(&a);
    assert_eq!((h["calls"].clone(), h["waiting"].clone(), h["cancels"].clone()), (json!(0), json!(0), json!(1)), "the service let the call go: {h}");
    assert_eq!(error_of(&e, 41).0, "cancelled");
    assert!(srv.requests().is_empty());
}

/// Agent Mode with the choice on, the Vault page shown when a write arrives: the toast says so;
/// back in the chat the card's guard starts again.
#[test]
fn a_card_parked_while_the_vault_page_is_shown_is_armed_again() {
    if agent_env::remote() {
        return;
    }
    let srv = server_with(10);
    let e = claude_and_vault(json!({ "turns": [[{"sleep_ms": 1500}, nowait(write(41)), {"wait_interrupt": []}]] }), &srv.origin(), true);
    seed_agent_mode_on(&e);
    let s = format!(
        "{}{OPEN_CLAUDE}{}{SHOW_VAULT}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\nwait 100\nadvance 500\nsettle\n{}click-toast Show Request\nsettle\n{}wait 100\nadvance 500\nsettle\n{}{STOP}{}",
        unlock_lines(),
        submit("first"),
        dump(&e, "p.json"),
        dump(&e, "r.json"),
        dump(&e, "g.json"),
        turn_done(0)
    );
    let (code, out) = run_vault_agent_mode(&e, &s);
    assert_eq!(code, 0, "{out}");
    let p = state(&e, "p.json");
    assert_eq!(p["agentMode"]["page"], "vault", "{}", p["agentMode"]);
    let toasts = p["toasts"].to_string();
    assert!(toasts.contains("is waiting for you"), "the toast: {toasts}");
    let r = state(&e, "r.json");
    assert_ne!(r["agentMode"]["page"], "vault", "back in the chat");
    let cards = r["agent"]["view"]["cards"].as_array().cloned().unwrap_or_default();
    assert_eq!(cards.first().map(|c| c["guarded"].clone()), Some(json!(true)), "armed anew on its return: {cards:?}");
    let g = state(&e, "g.json");
    let cards = g["agent"]["view"]["cards"].as_array().cloned().unwrap_or_default();
    assert_eq!(cards.first().map(|c| c["guarded"].clone()), Some(json!(false)), "{cards:?}");
}

// ------------------------------------------------------------------ The Agent Mode question

/// The question as the dump shows it: (Turn On enabled, the field's text).
fn question(x: &Value) -> (Value, Value) {
    (x["modal"]["enabled"][0].clone(), x["modal"]["field"]["text"].clone())
}

/// A key binding the agent wrote runs `vault.open`; then keys a user types while
/// editing (Up, Space, then Tab and Enter, or several Tabs, or Space) after the dialog's guard.
/// Turn On stays disabled without the typed phrase: nothing turns the choice on.
#[test]
fn a_bound_vault_open_and_ordinary_keys_never_turn_it_on() {
    let srv = server_with(10);
    let e = claude_and_vault(json!({ "turns": [] }), &srv.origin(), true);
    std::fs::write(e.cfg.join("keybindings.json"), json!([{"key": "ctrl+alt+x", "command": "vault.open"}]).to_string()).unwrap();
    let chain = |tail: &str| format!("key ctrl+alt+x\nwait-for 15000 /vault/tree/selected != null\nsettle\nkey up\nsettle\nkey space\nwait-for 5000 /modal != null\nsettle\nadvance 500\n{tail}wait 300\nsettle\n");
    let close = "advance 500\nkey escape\nwait-for 5000 /modal == null\nsettle\n";
    let s = format!(
        "{}{}{}{close}{}{}{close}{}{}{close}{}",
        unlock_lines(),
        chain("key tab\nkey enter\n"),
        dump(&e, "a.json"),
        chain("key tab\nkey tab\nkey tab\nkey enter\n"),
        dump(&e, "b.json"),
        chain("key tab\nkey space\n"),
        dump(&e, "c.json"),
        dump(&e, "z.json")
    );
    let (code, out) = run_vault(&e, &s);
    for n in ["a.json", "b.json", "c.json", "z.json"] {
        let x = state(&e, n);
        assert_eq!(agent_mode_of(&x)["on"], false, "{n}: {}", agent_mode_of(&x));
        if !x["modal"].is_null() {
            assert_eq!(x["modal"]["message"], TURN_ON_QUESTION, "{n}");
            assert_eq!(x["modal"]["enabled"][0], false, "{n}: Turn On waits for the phrase: {}", x["modal"]);
        }
    }
    assert!(!file_agent_mode(&e), "connections.json never says on");
    assert_eq!(code, 0, "{out}");
}

/// Turn On is enabled only while the field holds exactly
/// `agent mode` (as typed: no other case, no extra space); every typed character starts the
/// guard again, so an Enter right after the last character answers nothing; after the guard,
/// Enter on Turn On turns the choice on.
#[test]
fn the_typed_phrase_gates_turn_on() {
    let srv = server_with(10);
    let e = claude_and_vault(json!({ "turns": [] }), &srv.origin(), true);
    let s = format!(
        "{}{SHOW_VAULT}click-at /vault/agentMode/switch\nwait-for 5000 /modal != null\nsettle\n{}advance 500\ntype agent mod\nsettle\n{}type e\nsettle\n{}type x\nsettle\n{}key backspace\nsettle\n{}key tab\nkey enter\nwait 100\nsettle\n{}advance 500\nkey enter\nwait-for 15000 /vault/agentMode/on == true\nsettle\n{}",
        unlock_lines(),
        dump(&e, "f0.json"),
        dump(&e, "f1.json"),
        dump(&e, "f2.json"),
        dump(&e, "f3.json"),
        dump(&e, "f4.json"),
        dump(&e, "g.json"),
        dump(&e, "on.json")
    );
    let (code, out) = run_vault(&e, &s);
    let f0 = state(&e, "f0.json");
    assert_eq!(f0["modal"]["field"]["line"], PHRASE_LINE, "{}", f0["modal"]);
    assert_eq!(question(&f0), (json!(false), json!("")));
    assert_eq!(question(&state(&e, "f1.json")), (json!(false), json!("agent mod")), "one character short");
    assert_eq!(question(&state(&e, "f2.json")), (json!(true), json!("agent mode")));
    assert_eq!(question(&state(&e, "f3.json")), (json!(false), json!("agent modex")), "an extra character");
    assert_eq!(question(&state(&e, "f4.json")), (json!(true), json!("agent mode")));
    let g = state(&e, "g.json");
    assert_eq!(g["modal"]["message"], TURN_ON_QUESTION, "Enter inside the guard the typing restarted answers nothing: {}", g["modal"]);
    assert_eq!(agent_mode_of(&g)["on"], false);
    assert_eq!(code, 0, "{out}");
    assert_eq!(agent_mode_of(&state(&e, "on.json"))["on"], true);
    assert!(file_agent_mode(&e));
}

/// Another case or a space around the phrase is not the phrase.
#[test]
fn only_the_exact_phrase_enables_turn_on() {
    let srv = server_with(10);
    let e = claude_and_vault(json!({ "turns": [] }), &srv.origin(), true);
    let open = "click-at /vault/agentMode/switch\nwait-for 5000 /modal != null\nsettle\nadvance 500\n";
    let close = "advance 500\nkey escape\nwait-for 5000 /modal == null\nsettle\n";
    let s = format!(
        "{}{SHOW_VAULT}{open}type Agent mode\nsettle\n{}{close}{open}key space\ntype agent mode\nsettle\n{}{close}{open}type agent mode\nkey space\nsettle\n{}{close}{open}type agentmode\nsettle\n{}{close}",
        unlock_lines(),
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        dump(&e, "c.json"),
        dump(&e, "d.json")
    );
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    for (n, typed) in [("a.json", "Agent mode"), ("b.json", " agent mode"), ("c.json", "agent mode "), ("d.json", "agentmode")] {
        assert_eq!(question(&state(&e, n)), (json!(false), json!(typed)), "{n}");
    }
}

/// Nothing but the user's own key presses types into the field: key bindings (which do not run
/// while a dialog is open), the `type` command, a paste (Ctrl+V and a bound paste) and committed
/// input-method text all leave it empty.
#[test]
fn nothing_but_key_presses_types_the_phrase() {
    let srv = server_with(10);
    let e = claude_and_vault(json!({ "turns": [] }), &srv.origin(), true);
    let b = json!([
        {"key": "ctrl+alt+t", "command": "type", "args": {"text": "agent mode"}},
        {"key": "ctrl+alt+v", "command": "editor.action.clipboardPasteAction"},
        {"key": "ctrl+alt+o", "command": "vault.setAgentMode", "args": {"on": true}}
    ]);
    std::fs::write(e.cfg.join("keybindings.json"), b.to_string()).unwrap();
    let s = format!(
        "{}{SHOW_VAULT}click-at /vault/agentMode/switch\nwait-for 5000 /modal != null\nsettle\nadvance 500\nkey ctrl+alt+t\nkey ctrl+alt+v\nkey ctrl+alt+o\nkey ctrl+v\ntext agent mode\ncmd type {{\"text\": \"agent mode\"}}\nwait 300\nsettle\n{}",
        unlock_lines(),
        dump(&e, "a.json")
    );
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["modal"]["message"], TURN_ON_QUESTION);
    assert_eq!(question(&a), (json!(false), json!("")), "{}", a["modal"]);
    assert_eq!(agent_mode_of(&a)["on"], false);
}

/// Vault in Agent Mode on, a call the editor window made waits on a card; the window
/// enters Agent Mode: the card ends saying so, the agent is answered `cancelled`, the service is
/// told to let the call go (it holds it as an editor window's), and the hub stays attached.
#[test]
fn entering_agent_mode_with_the_choice_on_ends_the_editor_windows_calls() {
    if agent_env::remote() {
        return;
    }
    let srv = server_with(10);
    let e = claude_and_vault(json!({ "turns": [[nowait(write(41)), {"wait_interrupt": []}]] }), &srv.origin(), true);
    seed_agent_mode_on(&e);
    let s = format!(
        "{}{OPEN_CLAUDE}{}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{}cmd ferrum.mode.agent\nwait-for 10000 /mode == \"agent\"\nsettle\n{}{STOP}{}",
        unlock_lines(),
        submit("first"),
        dump(&e, "b.json"),
        dump(&e, "s.json"),
        turn_done(0)
    );
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert_eq!((hub_of(&b)["waiting"].clone(), hub_of(&b)["cancels"].clone()), (json!(1), json!(0)), "{}", hub_of(&b));
    let s = state(&e, "s.json");
    assert_eq!(s["mode"], "agent");
    assert_eq!(agent_mode_of(&s)["on"], true, "the choice is still on: {}", agent_mode_of(&s));
    assert_eq!(card(&s, 0)["answer"], ferrum::vault::hub::AGENT_MODE_LABEL, "{}", card(&s, 0));
    let h = hub_of(&s);
    assert_eq!((h["servers"].clone(), h["calls"].clone(), h["waiting"].clone(), h["cancels"].clone()), (json!(1), json!(0), json!(0), json!(1)), "one HubCancel for the one call: {h}");
    assert_eq!(error_of(&e, 41), ("cancelled".into(), "the window switched to Agent Mode in Ferrum; nothing was sent".into()));
    assert!(srv.requests().is_empty());
}
