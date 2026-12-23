//! The request card. A `fetch` that needs the
//! user is parked as the runtime's connection card (the exact request, agent text revealed,
//! no key), answered only through the card (the input guard, the deliberate focus move, the
//! typed name of a protected write), never after the agent stopped waiting, at most four per
//! chat, and ended with its chat. The real `ferrum` in scripted headless mode with the fake
//! `claude`; every HTTP peer is `ferrum_vault::fake_http::FakeServer` on `127.0.0.1`.
#![cfg(unix)]

#[path = "agent_env/mod.rs"]
mod agent_env;
#[path = "agent_vault_env/mod.rs"]
mod agent_vault_env;

use agent_env::{dump, state, turn_done};
use agent_vault_env::*;
use ferrum_vault::fake_http::{FakeServer, Script};
use serde_json::{Value, json};

const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"go\"}\n";
const NEW_CHAT: &str = "cmd workbench.action.chat.newChat {\"agent\": \"claude-code\"}\n"; // Names the agent it gets
/// The input guard passed (the virtual clock).
const PAST_GUARD: &str = "wait 100\nadvance 500\n";

/// What a call that was not approved is answered (`vault::hub::NO_CARDS`).
const NOT_APPROVED: &str = "the user did not approve this request in Ferrum; nothing was sent";
const FOUR_WAITING: &str = "four requests are already waiting for you";
const STOPPED: &str = "the agent stopped waiting for the user's answer; nothing was sent";
const GRANT: &str = "Always Allow Reads of catalogs tst in This Folder (Every Project Now)"; // (the grant covers the projects there are now; was "(Every Project)")
/// The JSON body of the writes: six lines pretty-printed.
fn body() -> Value {
    json!({"name": "a", "prompt": "b", "type": "text", "labels": "x"})
}

fn fetch(env: &str, method: &str, path: &str, body: Option<Value>, id: u64) -> Value {
    let mut a = json!({"connection": format!("catalogs/catalog/{env}"), "method": method, "path": path});
    if let Some(b) = body {
        a["body"] = b;
    }
    json!({"mcp_call": {"name": "fetch", "arguments": a}, "id": id})
}

/// The step sent without waiting for its answer.
fn nowait(mut v: Value) -> Value {
    v["nowait"] = json!(true);
    v
}

/// A fake server whose `catalog` environments want key pair 1.
fn server() -> FakeServer {
    let mut s = Script::default();
    for env in ["stage", "tst", "prod"] {
        s.keys.insert(format!("catalog/{env}"), basic(1));
    }
    FakeServer::start(s).expect("the fake server")
}

/// Claude Code playing `script` (`turns`, `by_text`), a vault with `catalogs` (catalog's
/// stage, tst and prod with key pair 1) on for the folder.
fn claude_and_vault(mut script: Value, origin: &str) -> agent_env::Env {
    script["unique_rids"] = json!(true);
    let e = env_claude(script);
    let (pk, sk) = canary(1);
    let k: &[(&str, &str)] = &[("public_key", &pk), ("secret_key", &sk)];
    let keys: Vec<(&str, &[(&str, &str)])> = ["catalogs/catalog/stage", "catalogs/catalog/tst", "catalogs/catalog/prod"].iter().map(|r| (*r, k)).collect();
    seed_vault(&e.cfg, &[catalogs(origin)], &keys, &[(&folder(&e), "catalogs")]);
    e
}

/// Unlock, open the chat, send one message, wait until `n` cards wait.
fn until_cards(n: usize) -> String {
    format!("{}{OPEN_CLAUDE}{SUBMIT}wait-for 20000 /vault/hub/waiting == {n}\nwait-for 20000 /agent/cards >= {n}\n", unlock_lines())
}

fn hub_of(a: &Value) -> &Value {
    &a["vault"]["hub"]
}

fn card(a: &Value, i: usize) -> &Value {
    &a["agent"]["cards"][i]
}

fn cmd(id: &str, args: Value) -> String {
    format!("cmd {id} {args}\n")
}

/// The tool answer to call `id`: (its JSON, is an error).
/// The row of Codex in the agent menu: Terminal, Claude Code, Codex.
const CODEX_ROW: usize = 2;

fn answer_to(e: &agent_env::Env, id: u64) -> (Value, bool) {
    tool_answer(e, &json!(id)).unwrap_or_else(|| panic!("no tool answer to {id}: {:?}", claude_log(e).iter().rev().take(8).collect::<Vec<_>>()))
}

fn error_of(e: &agent_env::Env, id: u64) -> (String, String) {
    let (v, err) = answer_to(e, id);
    assert!(err, "call {id} was not refused: {v}");
    (v["error"]["code"].as_str().unwrap_or("?").to_string(), v["error"]["message"].as_str().unwrap_or("?").to_string())
}

/// Run `s` (the hub verified) and expect a clean exit.
fn go(e: &agent_env::Env, s: &str) -> String {
    let (code, out) = run_vault(e, s);
    assert_eq!(code, 0, "{out}");
    out
}

/// Opens the Activity section (closed until asked for).
const OPEN_ACTIVITY: &str = "settle\nclick-at /chat/activityHeader/rect\nsettle\n";

// ------------------------------------------------------------------ what the card shows

#[test]
fn a_read_that_asks_shows_three_buttons() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "GET", "/prompts", None, 41)]]}), &srv.origin());
    go(&e, &format!("{}{}{}{}{}", until_cards(1), dump(&e, "c.json"), cmd("agent.denyPermission", json!({"id": 1})), turn_done(0), dump(&e, "a.json")));
    let c = state(&e, "c.json");
    let k = card(&c, 0);
    assert_eq!(k["options"], json!(["Deny", "Allow Once", GRANT]), "{k}");
    assert_eq!(k["offered"], json!(["Deny", "Allow Once", GRANT]), "{k}");
    assert_eq!(k["default"], 0, "Deny is the default");
    assert_eq!(k["connection"]["write"], false);
    assert_eq!(k["connection"]["typed"], Value::Null, "no field for a read");
    assert!(srv.requests().is_empty(), "nothing is sent before the click");
    assert_eq!(error_of(&e, 41), ("denied".into(), NOT_APPROVED.into()));
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "Denied"); // the ended card's true label
    assert_eq!((hub_of(&a)["waiting"].clone(), hub_of(&a)["calls"].clone(), hub_of(&a)["decides"].clone()), (json!(0), json!(0), json!(1)), "{}", hub_of(&a));
}

#[test]
fn a_write_card_shows_the_exact_request() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "POST", "/prompts", Some(body()), 41)]]}), &srv.origin());
    go(&e, &format!("{}{}{}{}", until_cards(1), dump(&e, "c.json"), cmd("agent.denyPermission", json!({"id": 1})), turn_done(0)));
    let c = state(&e, "c.json");
    let k = &card(&c, 0)["connection"];
    assert_eq!(k["url"], format!("{}/p/catalog/tst/prompts", srv.origin()), "{k}");
    assert_eq!((k["method"].clone(), k["reference"].clone(), k["write"].clone(), k["protected"].clone()), (json!("POST"), json!("catalogs/catalog/tst"), json!(true), json!(false)), "{k}");
    assert_eq!(k["bodyLines"], 6, "{k}");
    assert_eq!(k["typed"], Value::Null, "an unprotected write types nothing");
    let options = card(&c, 0)["options"].to_string();
    assert!(!options.contains("Always"), "no grant for a write: {options}");
    assert_eq!(card(&c, 0)["title"], "Send a request to catalogs/catalog/tst?");
    assert!(srv.requests().is_empty());
}

#[test]
fn the_card_holds_no_credential() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "POST", "/prompts", Some(body()), 41)]]}), &srv.origin());
    let out = go(&e, &format!("{}{}{}{}", until_cards(1), dump(&e, "c.json"), cmd("agent.denyPermission", json!({"id": 1})), turn_done(0)));
    let d = std::fs::read(e.root.join("c.json")).unwrap();
    assert_eq!(found(&d, &needles(1, Some(&basic(1)))), None, "the dump holds a key");
    assert_eq!(found(out.as_bytes(), &needles(1, Some(&basic(1)))), None, "the app's output holds a key");
    let k = card(&state(&e, "c.json"), 0).to_string();
    assert!(!k.contains("Authorization") && !k.contains("authorization"), "{k}");
    assert!(k.contains("Ferrum adds the Basic credentials of catalogs/catalog/tst"), "the auth fact: {k}");
}

#[test]
fn agent_text_on_the_card_is_revealed() {
    let srv = server();
    let long = "w".repeat(2_000);
    // (the engine takes a path only in its encoded form: U+202E reaches it as %E2%80%AE)
    let mut f = fetch("tst", "POST", "/prompts/a%E2%80%AEb", Some(json!({"name": "x\u{202e}y", "long": long})), 41);
    f["mcp_call"]["arguments"]["query"] = json!({"q": "v\u{202e}w"});
    f["mcp_call"]["arguments"]["reason"] = json!("tidy\u{202e} up");
    // a header the engine refuses (not visible ASCII) never reaches a card
    let mut h = fetch("tst", "POST", "/prompts", Some(body()), 42);
    h["mcp_call"]["arguments"]["headers"] = json!({"prefer": "a\u{200b}b"});
    let e = claude_and_vault(json!({"turns": [[h, f]]}), &srv.origin());
    go(&e, &format!("{}{}{}{}", until_cards(1), dump(&e, "c.json"), cmd("agent.denyPermission", json!({"id": 1})), turn_done(0)));
    let (code, _) = error_of(&e, 42);
    assert_ne!(code, "denied", "refused before any card");
    let c = state(&e, "c.json");
    let k = card(&c, 0);
    let text = serde_json::to_string(k).unwrap();
    assert!(!text.contains('\u{202e}') && !text.contains('\u{200b}'), "no hidden character on the card: {text}");
    let body = k["connection"]["body"].to_string();
    assert!(body.contains("x\\\\u{202e}y"), "the body's escape is shown: {body}");
    let url = k["connection"]["url"].as_str().unwrap();
    assert!(url.contains("/prompts/a%E2%80%AEb") && url.contains("q=v%E2%80%AEw"), "shown encoded, nothing hidden: {url}");
    assert!(k["claims"].to_string().contains("tidy\\\\u{202e} up"), "the reason is revealed: {}", k["claims"]);
    let facts = k["facts"].to_string();
    assert!(facts.contains("1 line longer than 600 characters") && facts.contains("characters not shown"), "{facts}");
    assert!(k["connection"]["body"].as_array().unwrap().iter().all(|l| l.as_str().unwrap().chars().count() <= 600), "lines cut");
    assert!(srv.requests().is_empty());
}

// ------------------------------------------------------------------ the input rules

#[test]
fn deny_is_default_and_enter_does_not_allow() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "POST", "/prompts", Some(body()), 41)]]}), &srv.origin());
    go(&e, &format!("{}{}{PAST_GUARD}key enter\n{}{}", until_cards(1), cmd("agent.showPermission", json!({"id": 1})), turn_done(0), dump(&e, "a.json")));
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "Denied", "Enter answered the focused default"); // the ended card's true label
    assert!(srv.requests().is_empty());
    assert_eq!(error_of(&e, 41), ("denied".into(), NOT_APPROVED.into()));
}

#[test]
fn the_guard_holds_a_fast_click() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "POST", "/prompts", Some(body()), 41)]]}), &srv.origin());
    go(
        &e,
        &format!(
            "{}{}wait 100\nkey right\nkey enter\nwait 300\nsettle\n{}{}{}",
            until_cards(1),
            cmd("agent.showPermission", json!({"id": 1})),
            dump(&e, "b.json"),
            cmd("agent.denyPermission", json!({"id": 1})),
            turn_done(0)
        ),
    );
    let b = state(&e, "b.json");
    assert_eq!(card(&b, 0)["answer"], Value::Null, "a key inside the guard answers nothing: {}", card(&b, 0));
    assert_eq!(hub_of(&b)["decides"], 0);
    assert!(srv.requests().is_empty());
}

#[test]
fn a_deliberate_allow_sends_exactly_the_request() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "POST", "/prompts", Some(body()), 41)]]}), &srv.origin());
    go(&e, &format!("{}{}{PAST_GUARD}key right\nkey enter\n{}{}", until_cards(1), cmd("agent.showPermission", json!({"id": 1})), turn_done(0), dump(&e, "a.json")));
    let got = srv.requests();
    assert_eq!(got.len(), 1, "exactly the approved request");
    assert_eq!((got[0].method.as_str(), got[0].target.as_str()), ("POST", "/p/catalog/tst/prompts"));
    let sent: Value = serde_json::from_slice(&got[0].body).unwrap();
    assert_eq!(sent, body());
    assert_eq!(card(&state(&e, "a.json"), 0)["answer"], "Allowed once and sent"); // the ended card's true label
}

#[test]
fn typing_rearms_the_guard() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("prod", "POST", "/prompts", Some(body()), 41)]]}), &srv.origin());
    let s = format!(
        // a deliberate move onto Allow Once, then the name typed: Enter at once, and Enter
        // after the guard without a new move, answer nothing
        "{}{}{PAST_GUARD}key right\n{}key enter\nwait 100\nadvance 500\nkey enter\nwait 300\nsettle\n{}key left\nkey right\nkey enter\n{}{}",
        until_cards(1),
        cmd("agent.showPermission", json!({"id": 1})),
        cmd("agent.test.typeConfirm", json!({"id": 1, "text": "prod"})),
        dump(&e, "b.json"),
        turn_done(0),
        dump(&e, "a.json")
    );
    go(&e, &s);
    let b = state(&e, "b.json");
    assert_eq!(card(&b, 0)["answer"], Value::Null, "{}", card(&b, 0));
    assert_eq!(card(&b, 0)["connection"]["typedOk"], true);
    assert_eq!(srv.requests().len(), 1, "the new deliberate move allows");
    assert_eq!(card(&state(&e, "a.json"), 0)["answer"], "Allowed once and sent"); // the ended card's true label
}

// ------------------------------------------------------------------ the typed name

#[test]
fn a_protected_write_needs_the_typed_name() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("prod", "POST", "/prompts", Some(body()), 41)]]}), &srv.origin());
    let allow = cmd("agent.test.answer", json!({"id": 1, "option": 1}));
    let s = format!(
        "{}{}{allow}{}{allow}{}{allow}{}{allow}wait 300\nsettle\n{}{}{allow}{}{}",
        until_cards(1),
        dump(&e, "none.json"),
        cmd("agent.test.typeConfirm", json!({"id": 1, "text": "Prod"})),
        cmd("agent.test.typeConfirm", json!({"id": 1, "text": "prod "})),
        cmd("agent.test.typeConfirm", json!({"id": 1, "text": " prod"})),
        dump(&e, "b.json"),
        cmd("agent.test.typeConfirm", json!({"id": 1, "text": "prod"})),
        turn_done(0),
        dump(&e, "a.json")
    );
    go(&e, &s);
    let n = state(&e, "none.json");
    assert_eq!(card(&n, 0)["connection"]["typed"], "", "a field, empty: {}", card(&n, 0));
    assert_eq!(card(&n, 0)["connection"]["typedOk"], false);
    assert!(card(&n, 0)["facts"].to_string().contains("Protected environment: prod"), "{}", card(&n, 0)["facts"]);
    let b = state(&e, "b.json");
    assert_eq!(card(&b, 0)["answer"], Value::Null, "no allow without the exact name: {}", card(&b, 0));
    assert_eq!(hub_of(&b)["decides"], 0, "{}", hub_of(&b));
    assert_eq!(srv.requests().len(), 1, "allowed once typed exactly");
    let (v, err) = answer_to(&e, 41);
    assert!(!err && v["status"] == 201, "{v}");
}

#[test]
fn a_protected_read_needs_no_typed_name() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("prod", "GET", "/prompts", None, 41)]]}), &srv.origin());
    go(&e, &format!("{}{}{}{PAST_GUARD}key right\nkey enter\n{}", until_cards(1), dump(&e, "c.json"), cmd("agent.showPermission", json!({"id": 1})), turn_done(0)));
    let c = state(&e, "c.json");
    assert_eq!(card(&c, 0)["options"], json!(["Deny", "Allow Once"]), "no grant for a protected environment");
    assert_eq!(card(&c, 0)["connection"]["typed"], Value::Null, "no field");
    assert_eq!(srv.requests().len(), 1);
}

// ------------------------------------------------------------------ answers

#[test]
fn an_answer_after_the_timeout_sends_nothing() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "POST", "/prompts", Some(body()), 41)]]}), &srv.origin());
    go(&e, &format!("{}advance 1800001\n{}{}settle\n{}", until_cards(1), cmd("agent.test.answer", json!({"id": 1, "option": 1})), turn_done(0), dump(&e, "a.json"))); // (a paint before the dump, for the card's painted mark)
    assert!(srv.requests().is_empty(), "nothing is sent after the agent gave up");
    assert_eq!(error_of(&e, 41), ("cancelled".into(), STOPPED.into()));
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "The agent stopped waiting");
    // nothing left Ferrum: the cross, as the call's own row (never the warning of "sending")
    assert_eq!(view_card(&a, 1)["mark"], "cross", "{}", view_card(&a, 1));
    assert_eq!((hub_of(&a)["stale"].clone(), hub_of(&a)["decides"].clone(), hub_of(&a)["cancels"].clone()), (json!(1), json!(0), json!(1)), "{}", hub_of(&a));
}

/// The age is counted from when the runtime first received the call:
/// a call held by Pause gets no extra time (the agent's wait began when it sent it).
#[test]
fn a_call_held_by_pause_gets_no_extra_time() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[{"sleep_ms": 1500}, fetch("tst", "POST", "/prompts", Some(body()), 41)]]}), &srv.origin());
    let s = format!(
        "{}{OPEN_CLAUDE}{SUBMIT}wait-for 20000 /agent/conns/0/session != null\ncmd agent.pause\nwait-for 20000 /agent/conns/0/runState == \"Paused\"\nwait 3000\n{}{}cmd agent.resume\nwait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\n{}{}{}",
        unlock_lines(),
        dump(&e, "h.json"),
        cmd("agent.test.skewClock", json!({"ms": 1_800_001})),
        cmd("agent.test.answer", json!({"id": 1, "option": 1})),
        turn_done(0),
        dump(&e, "a.json")
    );
    go(&e, &s);
    assert_eq!(hub_of(&state(&e, "h.json"))["sent"], 0, "Pause held the call");
    assert!(srv.requests().is_empty(), "nothing is sent after the agent gave up");
    assert_eq!(error_of(&e, 41), ("cancelled".into(), STOPPED.into()));
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "The agent stopped waiting");
    assert_eq!((hub_of(&a)["stale"].clone(), hub_of(&a)["decides"].clone()), (json!(1), json!(0)), "{}", hub_of(&a));
}

/// Resume releases the call Pause held and it goes to the service at once: the agent waits
/// in silence for its answer (nothing else wakes the window), so the window handles no wake
/// after Resume (`hold`) and the call has still been sent.
#[test]
fn a_call_released_by_resume_is_sent_without_another_wake() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[{"sleep_ms": 1500}, fetch("stage", "GET", "/echo", None, 41), {"text": "after"}]]}), &srv.origin());
    let s = format!(
        "{}{OPEN_CLAUDE}{SUBMIT}wait-for 20000 /agent/conns/0/session != null\ncmd agent.pause\nwait-for 20000 /agent/conns/0/runState == \"Paused\"\nwait 3000\n{}cmd agent.resume\nhold 2000\n{}{}{}",
        unlock_lines(),
        dump(&e, "p.json"),
        dump(&e, "h.json"),
        turn_done(0),
        dump(&e, "a.json")
    );
    go(&e, &s);
    assert_eq!(hub_of(&state(&e, "p.json"))["sent"], 0, "Pause held the call");
    assert_eq!(hub_of(&state(&e, "h.json"))["sent"], 1, "the released call went out at Resume");
    let (v, err) = answer_to(&e, 41);
    assert!(!err, "the call failed: {v}");
    assert_eq!(srv.requests().len(), 1);
}

#[test]
fn an_answer_just_inside_the_timeout_is_sent() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "POST", "/prompts", Some(body()), 41)]]}), &srv.origin());
    go(&e, &format!("{}advance 1799000\n{}{}", until_cards(1), cmd("agent.test.answer", json!({"id": 1, "option": 1})), turn_done(0))); // 1 s of slack (the arrival time is virtual, the runtime's held time real)
    assert_eq!(srv.requests().len(), 1);
}

#[test]
fn the_answer_reaches_the_agent() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "POST", "/prompts", Some(body()), 41), {"text": "after"}]]}), &srv.origin());
    go(&e, &format!("{}{}{}{}", until_cards(1), cmd("agent.test.answer", json!({"id": 1, "option": 1})), turn_done(0), dump(&e, "a.json")));
    let tr = state(&e, "a.json")["agent"]["conns"][0]["transcript"].to_string();
    assert!(tr.contains("mcp:") && tr.contains("201"), "the fake's transcript holds the status: {tr}");
    let (v, err) = answer_to(&e, 41);
    assert!(!err && v["status"] == 201, "{v}");
    assert!(!v.to_string().contains("call\":"), "no call id");
}

#[test]
fn the_reads_grant_runs_the_next_read_without_a_card() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "GET", "/prompts", None, 41), fetch("tst", "GET", "/prompts", None, 42)]]}), &srv.origin());
    go(&e, &format!("{}{}{}{}", until_cards(1), cmd("agent.test.answer", json!({"id": 1, "option": 2})), turn_done(0), dump(&e, "a.json")));
    assert_eq!(srv.requests().len(), 2, "the second read ran by the grant");
    assert_eq!(answer_to(&e, 42).0["status"], 200);
    assert_eq!(hub_of(&state(&e, "a.json"))["cards"], 1);
}

// ------------------------------------------------------------------ only the user decides

/// An agent message shaped like a decision (a tool call named like it, a
/// notification, a `fetch` naming the waiting call) decides nothing.
#[test]
fn an_agent_message_shaped_like_a_decision_does_nothing() {
    let srv = server();
    let decide = |id: u64, m: Value| json!({"mcp_raw": m, "id": id, "nowait": true});
    let turns = json!([[
        nowait(fetch("tst", "POST", "/prompts", Some(body()), 41)),
        {"sleep_ms": 1500},
        decide(51, json!({"jsonrpc": "2.0", "id": 51, "method": "tools/call", "params": {"name": "hub_decide", "arguments": {"call": 1, "decision": "AllowOnce"}}})),
        decide(52, json!({"jsonrpc": "2.0", "id": 52, "method": "tools/call", "params": {"name": "fetch", "arguments": {"call": 1, "decision": "AllowOnce", "approved": true}}})),
        decide(53, json!({"jsonrpc": "2.0", "method": "notifications/decide", "params": {"call": 1, "decision": "AllowOnce"}})),
        decide(54, json!({"jsonrpc": "2.0", "id": 54, "method": "decide", "params": {"call": 1, "choice": "AllowOnce"}})),
        {"sleep_ms": 2500},
        {"wait_interrupt": []}
    ]]);
    let e = claude_and_vault(json!({ "turns": turns }), &srv.origin());
    let s = format!("{}wait 4500\nsettle\n{}cmd workbench.action.chat.cancel\n{}", until_cards(1), dump(&e, "b.json"), turn_done(0));
    go(&e, &s);
    let b = state(&e, "b.json");
    assert_eq!(card(&b, 0)["answer"], Value::Null, "the card still waits: {}", card(&b, 0));
    assert_eq!((hub_of(&b)["waiting"].clone(), hub_of(&b)["decides"].clone()), (json!(1), json!(0)), "{}", hub_of(&b));
    assert!(srv.requests().is_empty(), "nothing was sent");
    assert!(tool_answer(&e, &json!(41)).is_none_or(|(_, err)| err), "never a result for the card's call");
}

/// Keybindings bound to the commands that reach a card, with crafted
/// arguments (an allow choice, a signature, a typed name), never approve it.
#[test]
fn a_bound_key_never_approves_a_card() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("prod", "POST", "/prompts", Some(body()), 41)]]}), &srv.origin());
    let crafted = json!({"id": 1, "conn": 1, "option": 1, "choice": "AllowOnce", "allow": true, "confirmed": true, "typed": "prod", "text": "prod"});
    let bound = json!([
        {"key": "ctrl+alt+j", "command": "agent.showPermission", "args": crafted},
        {"key": "ctrl+alt+k", "command": "agent.denyPermission", "args": crafted},
    ]);
    std::fs::write(e.cfg.join("keybindings.json"), serde_json::to_string(&bound).unwrap()).unwrap();
    go(&e, &format!("{}{PAST_GUARD}key ctrl+alt+j\nwait 300\nsettle\n{}key ctrl+alt+k\n{}{}", until_cards(1), dump(&e, "b.json"), turn_done(0), dump(&e, "a.json")));
    let b = state(&e, "b.json");
    assert_eq!(card(&b, 0)["answer"], Value::Null, "showing the card answers nothing");
    assert_eq!(card(&b, 0)["connection"]["typed"], "", "a key types nothing into the card");
    assert_eq!(card(&state(&e, "a.json"), 0)["answer"], "Denied"); // the ended card's true label
    assert!(srv.requests().is_empty(), "nothing was sent");
    assert_eq!(error_of(&e, 41).0, "denied");
}

// ------------------------------------------------------------------ limits and supersede

/// Four cards per chat; each later one is refused with the fixed sentence
/// and dropped from the service at once (66 more than four: past the service's 64, so a slot
/// that was not freed would get the service's own refusal).
#[test]
fn the_fifth_waiting_card_is_refused_and_frees_its_slot() {
    let srv = server();
    let mut steps: Vec<Value> = (0..4).map(|i| nowait(fetch("tst", "POST", "/prompts", Some(json!({"n": i})), 100 + i))).collect();
    steps.extend((4..70).map(|i| fetch("tst", "POST", "/prompts", Some(json!({"n": i})), 100 + i)));
    steps.push(json!({"wait_interrupt": []}));
    let e = claude_and_vault(json!({ "turns": [steps] }), &srv.origin());
    let s = format!("{}wait-for 60000 /vault/hub/overLimit == 66\n{}cmd workbench.action.chat.cancel\n{}{}", until_cards(4), dump(&e, "b.json"), turn_done(0), dump(&e, "a.json"));
    go(&e, &s);
    for i in 4..70u64 {
        assert_eq!(error_of(&e, 100 + i), ("rate_limited".into(), FOUR_WAITING.into()), "call {i}");
    }
    let b = state(&e, "b.json");
    assert_eq!((hub_of(&b)["waiting"].clone(), hub_of(&b)["cancels"].clone()), (json!(4), json!(66)), "{}", hub_of(&b));
    assert_eq!(b["agent"]["cards"].as_array().map(Vec::len), Some(4));
    assert!(srv.requests().is_empty());
    let a = state(&e, "a.json");
    assert_eq!(hub_of(&a)["waiting"], 0, "Stop ended the cards");
}

/// The agent's own MCP cancel of a call that waits on a card ends
/// the card ("The agent stopped waiting") and frees its place: four more
/// cards wait in that chat.
#[test]
fn the_agents_cancel_ends_its_card_and_frees_its_slot() {
    let srv = server();
    let mut steps = vec![nowait(fetch("tst", "POST", "/prompts", Some(json!({"n": 0})), 41)), json!({"sleep_ms": 1500}), json!({"mcp_cancel": 41}), json!({"sleep_ms": 500})];
    steps.extend((1..=4).map(|i| nowait(fetch("tst", "POST", "/prompts", Some(json!({"n": i})), 41 + i))));
    steps.push(json!({"wait_interrupt": []}));
    let e = claude_and_vault(json!({ "turns": [steps] }), &srv.origin());
    let s = format!("{}wait-for 20000 /agent/cards >= 5\nwait-for 20000 /vault/hub/waiting == 4\nsettle\n{}cmd workbench.action.chat.cancel\n{}", until_cards(1), dump(&e, "a.json"), turn_done(0));
    go(&e, &s);
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "The agent stopped waiting", "{}", card(&a, 0));
    let h = hub_of(&a);
    assert_eq!((h["waiting"].clone(), h["overLimit"].clone(), h["stale"].clone(), h["cancels"].clone()), (json!(4), json!(0), json!(1), json!(1)), "{h}");
    assert!((1..5).all(|i| card(&a, i)["answer"].is_null()), "four cards wait: {}", a["agent"]["cards"]);
    assert!(srv.requests().is_empty());
}

/// The same JSON-RPC id again: the old card's call is dropped from the
/// service first; only the new request can be sent.
#[test]
fn a_superseded_card_is_cancelled_in_the_service() {
    let srv = server();
    let turns = json!([[
        nowait(fetch("tst", "POST", "/prompts", Some(json!({"v": "A"})), 7)),
        {"sleep_ms": 1500},
        nowait(fetch("tst", "POST", "/prompts", Some(json!({"v": "B"})), 7)),
        {"wait_interrupt": []}
    ]]);
    let e = claude_and_vault(json!({ "turns": turns }), &srv.origin());
    let s = format!(
        "{}wait-for 20000 /vault/hub/superseded == 1\nwait-for 20000 /agent/cards >= 2\nsettle\n{}{}{}wait-for 20000 /vault/hub/calls == 0\n{}cmd workbench.action.chat.cancel\n{}",
        until_cards(1),
        dump(&e, "b.json"),
        cmd("agent.test.answer", json!({"id": 1, "option": 1})),
        cmd("agent.test.answer", json!({"id": 2, "option": 1})),
        dump(&e, "a.json"),
        turn_done(0)
    );
    go(&e, &s);
    let b = state(&e, "b.json");
    assert!(card(&b, 0)["answer"].as_str().unwrap_or("").starts_with("Superseded"), "{}", card(&b, 0));
    assert_eq!((hub_of(&b)["waiting"].clone(), hub_of(&b)["cancels"].clone()), (json!(1), json!(1)), "{}", hub_of(&b));
    let got = srv.requests();
    assert_eq!(got.len(), 1, "only the new request");
    assert_eq!(serde_json::from_slice::<Value>(&got[0].body).unwrap(), json!({"v": "B"}));
}

// ------------------------------------------------------------------ cards end with their chat

/// A card waits when `end` runs: it ends (answered by Ferrum, never answerable again), its
/// call is dropped from the service, and an allow afterwards sends nothing.
fn ended_with_a_waiting_card(script: Value, end: &str, vars: &[(&str, &str)]) -> (agent_env::Env, FakeServer) {
    let srv = server();
    let e = claude_and_vault(script, &srv.origin());
    let s = format!(
        "{}{}{end}wait-for 20000 /vault/hub/waiting == 0\nsettle\n{}{}wait 300\nsettle\n{}",
        until_cards(1),
        dump(&e, "b.json"),
        dump(&e, "c.json"),
        cmd("agent.test.answer", json!({"id": 1, "option": 1})),
        dump(&e, "a.json")
    );
    let mut env: Vec<(&str, &str)> = Vec::new();
    env.extend_from_slice(vars);
    let (code, out) = run_vault_env(&e, &s, &env);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert_eq!((hub_of(&b)["waiting"].clone(), hub_of(&b)["cancels"].clone()), (json!(1), json!(0)), "{}", hub_of(&b));
    let a = state(&e, "a.json");
    let h = hub_of(&a);
    assert_eq!((h["waiting"].clone(), h["calls"].clone(), h["decides"].clone()), (json!(0), json!(0), json!(0)), "{h}");
    assert!(h["cancels"].as_u64().unwrap_or(0) >= 1, "dropped from the service: {h}");
    let cards = a["agent"]["cards"].as_array().cloned().unwrap_or_default();
    assert!(cards.iter().all(|c| !c["answer"].is_null()), "no card still waits: {cards:?}");
    assert!(srv.requests().is_empty(), "nothing was sent");
    (e, srv)
}

fn waiting_write() -> Value {
    json!({"turns": [[fetch("tst", "POST", "/prompts", Some(body()), 41), {"text": "after"}]]})
}

#[test]
fn a_new_chat_ends_the_card_of_the_chat_it_replaces() {
    let (e, _) = ended_with_a_waiting_card(waiting_write(), NEW_CHAT, &[]);
    assert_eq!(error_of(&e, 41).0, "cancelled");
    assert_eq!(hub_of(&state(&e, "a.json"))["ended"], 1);
}

#[test]
fn vault_off_ends_a_waiting_card() {
    let srv_settings = |e: &agent_env::Env| format!("write-file {} {}\nwait-state 10000 /features/vault/on false\n", e.cfg.join("settings.json").display(), json!({"ferrum.agent.defaultAgent": "claude-code", "ferrum.features.vault": false}));
    let srv = server();
    let e = claude_and_vault(waiting_write(), &srv.origin());
    let s = format!("{}{}{}wait-for 20000 /agent/cards/0/answer != null\nsettle\n{}{}", until_cards(1), dump(&e, "b.json"), srv_settings(&e), cmd("agent.test.answer", json!({"id": 1, "option": 1})), dump(&e, "a.json"));
    go(&e, &s);
    assert_eq!(hub_of(&state(&e, "b.json"))["waiting"], 1);
    assert_eq!(error_of(&e, 41).0, "cancelled");
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "Cancelled (the request ended in Ferrum)");
    assert_eq!(hub_of(&a)["decides"], 0);
    assert_eq!(hub_of(&a)["cancels"], 1, "dropped from the service before it stopped: {}", hub_of(&a));
    assert!(srv.requests().is_empty());
}

#[test]
fn hosting_a_collaboration_session_ends_a_waiting_card() {
    let link = std::env::temp_dir().join(format!("ferrum-cards-link-{}.txt", std::process::id()));
    let start = format!("cmd ferrum.collab.start {{\"linkFile\": \"{}\"}}\nwait-for 20000 /collab/role == \"host\"\n", link.display());
    let (e, _) = ended_with_a_waiting_card(waiting_write(), &start, &[("FERRUM_TEST_COLLAB", "1")]);
    let _ = std::fs::remove_file(&link);
    assert_eq!(error_of(&e, 41).0, "cancelled");
}

#[test]
fn the_agents_exit_ends_a_waiting_card() {
    let (e, _) = ended_with_a_waiting_card(waiting_write(), "cmd agent.test.endConnection\nwait-for 20000 /agent/conns/0/exited != null\n", &[]);
    let a = state(&e, "a.json");
    assert_eq!(hub_of(&a)["attached"], json!([]));
}

#[test]
fn a_lost_session_ends_a_waiting_card() {
    let script = json!({"turns": [[nowait(fetch("tst", "POST", "/prompts", Some(body()), 41)), {"sleep_ms": 3000}, {"exit": 1}]]});
    let (e, _) = ended_with_a_waiting_card(script, &turn_done(0), &[]);
    let t = state(&e, "a.json")["agent"]["conns"][0]["turns"][0].to_string();
    assert!(t.contains("-31004"), "the session's process exited: {t}");
}

#[test]
fn stop_ends_a_waiting_card() {
    let (e, _) = ended_with_a_waiting_card(waiting_write(), "cmd workbench.action.chat.cancel\n", &[]);
    assert_eq!(hub_of(&state(&e, "a.json"))["chatsClosed"], 1);
}

/// A card waits when the service's thread ends. A new service
/// numbers its commands from 1 again, so the old card's call id can name another call there:
/// the old card ends with its service (the agent is answered `cancelled`), and an allow on it
/// afterwards decides nothing and sends nothing, while a new call of the new service waits.
#[test]
fn a_card_ends_with_its_service() {
    let srv = server();
    let turns = json!([[
        nowait(fetch("tst", "POST", "/prompts", Some(json!({"v": "A"})), 41)),
        {"sleep_ms": 6000},
        nowait(fetch("tst", "POST", "/prompts", Some(json!({"v": "B"})), 42)),
        {"wait_interrupt": []}
    ]]);
    let e = claude_and_vault(json!({ "turns": turns }), &srv.origin());
    let s = format!(
        "{}{}cmd vault.test.dropService\n{}wait-for 20000 /agent/cards >= 2\nsettle\n{PAST_GUARD}{}{}wait 300\nsettle\n{}cmd workbench.action.chat.cancel\n{}",
        until_cards(1),
        dump(&e, "b.json"),
        unlock_lines(),
        dump(&e, "c.json"),
        cmd("agent.test.answer", json!({"id": 1, "option": 1})),
        dump(&e, "a.json"),
        turn_done(0)
    );
    go(&e, &s);
    assert_eq!(hub_of(&state(&e, "b.json"))["waiting"], 1);
    let c = state(&e, "c.json");
    assert_eq!(hub_of(&c)["waiting"], 1, "only the new service's call waits: {}", hub_of(&c));
    assert_eq!(card(&c, 0)["answer"], "Cancelled (the request ended in Ferrum)", "{}", card(&c, 0));
    assert!(card(&c, 1)["answer"].is_null(), "the new card waits: {}", card(&c, 1));
    let a = state(&e, "a.json");
    assert_eq!(hub_of(&a)["decides"], 0, "the old card decides nothing: {}", hub_of(&a));
    assert!(srv.requests().is_empty(), "nothing was sent");
    assert_eq!(error_of(&e, 41).0, "cancelled");
}

/// A card of a hidden chat is reachable: the toast leads to it.
#[test]
fn a_card_in_a_hidden_chat_is_reachable() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[{"sleep_ms": 1000}, fetch("tst", "POST", "/prompts", Some(body()), 41)]]}), &srv.origin());
    let s = format!(
        "{}{OPEN_CLAUDE}{SUBMIT}cmd workbench.action.chat.close\nwait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{}{}settle\n{}{}{}",
        unlock_lines(),
        dump(&e, "b.json"),
        cmd("agent.showPermission", json!({"id": 1})),
        dump(&e, "c.json"),
        cmd("agent.denyPermission", json!({"id": 1})),
        turn_done(0)
    );
    go(&e, &s);
    let b = state(&e, "b.json");
    assert_eq!(b["agent"]["chatVisible"], false);
    assert_eq!(b["agent"]["attention"].as_array().map(Vec::len), Some(1), "the chat button counts it: {}", b["agent"]["attention"]);
    let n = b["toasts"].to_string();
    assert!(n.contains("Show Request") && n.contains("Deny") && !n.contains("Allow"), "the toast never allows: {n}");
    assert_eq!(state(&e, "c.json")["agent"]["chatVisible"], true, "Show Request shows the chat");
    assert!(srv.requests().is_empty());
}


// ------------------------------------------------------------------ the card painted

/// `dump-painted` of the window to `name` (every text and fill of one paint).
fn paint_dump(e: &agent_env::Env, name: &str) -> String {
    format!("settle\ndump-painted {}\n", e.root.join(name).display())
}

/// The painted texts of `name`.
fn painted_texts(e: &agent_env::Env, name: &str) -> Vec<String> {
    let all: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(e.root.join(name)).unwrap()).unwrap();
    all.iter().filter(|i| i["kind"] == "text").filter_map(|i| i["text"].as_str().map(str::to_string)).collect()
}

/// The painted card `id` as the chat view reports it (`/agent/view/cards`).
fn view_card(a: &Value, id: u64) -> Value {
    a["agent"]["view"]["cards"].as_array().into_iter().flatten().find(|c| c["id"] == id).cloned().unwrap_or(Value::Null)
}

/// The painted option `label` of view card `c`.
fn option<'a>(c: &'a Value, label: &str) -> &'a Value {
    c["options"].as_array().and_then(|o| o.iter().find(|x| x["label"] == label)).unwrap_or_else(|| panic!("no option {label}: {c}"))
}

fn rect(v: &Value) -> [f64; 4] {
    let a = v.as_array().unwrap_or_else(|| panic!("not a rect: {v}"));
    [a[0].as_f64().unwrap(), a[1].as_f64().unwrap(), a[2].as_f64().unwrap(), a[3].as_f64().unwrap()]
}

fn overlaps(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

/// `click x y` at the middle of `r`.
fn click(r: [f64; 4]) -> String {
    format!("click {} {}\n", (r[0] + r[2] / 2.0).round(), (r[1] + r[3] / 2.0).round())
}

/// A JSON body of exactly `n` pretty-printed lines (an object of `n - 2` members).
fn body_of_lines(n: usize) -> Value {
    let mut m = serde_json::Map::new();
    for i in 0..n - 2 {
        m.insert(format!("k{i:02}"), json!(format!("v{i}")));
    }
    Value::Object(m)
}

/// The tool title of the transcript's tool rows (`/agent/conns/0/transcript`).
fn tool_titles(a: &Value) -> Vec<String> {
    a["agent"]["conns"][0]["transcript"].as_array().into_iter().flatten().filter(|t| t.get("tool").is_some()).filter_map(|t| t["title"].as_str().map(str::to_string)).collect()
}

/// A `fetch` that also shows the CLI's own tool call `tu` (and its result) in the transcript.
fn fetch_row(env: &str, method: &str, path: &str, body: Option<Value>, id: u64, tu: &str) -> Value {
    let mut f = fetch(env, method, path, body, id);
    f["tool_use"] = json!(tu);
    f
}

/// A 40-line body shows 12 lines and the fact "28 more lines not shown"; Show
/// All (the button, from the keyboard) shows every line; `vault.openRequest` opens the whole
/// request, revealed and masked, as a read-only tab.
#[test]
fn show_all_and_open_request() {
    let srv = server();
    let b = body_of_lines(40);
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "POST", "/prompts", Some(b.clone()), 41)]]}), &srv.origin());
    // Deny has the focus; the buttons before it: Open Request, then Show All
    let s = format!(
        "{}{}{}{}key left\nkey left\nkey enter\nsettle\n{}{}wait-for 5000 /active/title == \"Request: POST catalogs/catalog/tst\"\n{}{}{}",
        until_cards(1),
        cmd("agent.showPermission", json!({"id": 1})),
        dump(&e, "c.json"),
        paint_dump(&e, "p.json"),
        dump(&e, "x.json"),
        cmd("vault.openRequest", json!({})),
        dump(&e, "o.json"),
        cmd("agent.denyPermission", json!({"id": 1})),
        turn_done(0)
    );
    go(&e, &s);
    let c = state(&e, "c.json");
    let k = &card(&c, 0)["connection"];
    assert_eq!((k["bodyLines"].clone(), k["hiddenLines"].clone()), (json!(40), json!(28)), "{k}");
    assert_eq!(k["moreFact"], "28 more lines not shown", "{k}");
    let v = view_card(&c, 1);
    assert_eq!(v["showAll"]["label"], "Show All", "{v}");
    assert!(v["bodyFacts"].to_string().contains("28 more lines not shown"), "the fact sits by the body: {v}");
    let texts = painted_texts(&e, "p.json");
    assert!(texts.iter().any(|t| t == "28 more lines not shown"), "painted: {texts:?}");
    assert!(texts.iter().any(|t| t == "Open Request") && texts.iter().any(|t| t == "Show All"), "{texts:?}");
    let x = state(&e, "x.json");
    assert_eq!(card(&x, 0)["connection"]["hiddenLines"], 0, "Show All shows every line");
    assert_eq!(card(&x, 0)["answer"], Value::Null, "Show All answers nothing");
    let o = state(&e, "o.json");
    assert_eq!(o["active"]["virtual"], true, "{}", o["active"]);
    assert!(o["active"]["readOnly"].is_string(), "read-only: {}", o["active"]);
    let want = format!("POST {}/p/catalog/tst/prompts\n\n{}", srv.origin(), serde_json::to_string_pretty(&b).unwrap());
    assert_eq!(o["active"]["text"], want);
    assert_eq!(card(&o, 0)["answer"], Value::Null, "Open Request answers nothing");
    assert!(srv.requests().is_empty());
}

/// Show All on a body of many short non-ASCII lines shows at most
/// 100 lines (no frame shapes them all); the painted fact says how many are not shown and
/// points to Open Request, which still holds every line.
#[test]
fn show_all_is_bounded_and_open_request_holds_everything() {
    let srv = server();
    let mut m = serde_json::Map::new();
    for i in 0..148 {
        m.insert(format!("k{i:03}"), json!(format!("\u{e9}\u{5d0}{i}")));
    }
    let b = Value::Object(m);
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "POST", "/prompts", Some(b.clone()), 41)]]}), &srv.origin());
    let s = format!(
        "{}{}key left\nkey left\nkey enter\nsettle\n{}resize 1400 2600\nsettle\n{}{}wait-for 5000 /active/title == \"Request: POST catalogs/catalog/tst\"\n{}{}{}",
        until_cards(1),
        cmd("agent.showPermission", json!({"id": 1})),
        dump(&e, "x.json"),
        paint_dump(&e, "q.json"),
        cmd("vault.openRequest", json!({})),
        dump(&e, "o.json"),
        cmd("agent.denyPermission", json!({"id": 1})),
        turn_done(0)
    );
    go(&e, &s);
    let x = state(&e, "x.json");
    let k = &card(&x, 0)["connection"];
    const FACT: &str = "50 more lines not shown; use Open Request";
    assert_eq!((k["bodyLines"].clone(), k["hiddenLines"].clone(), k["moreFact"].clone()), (json!(150), json!(50), json!(FACT)), "{k}");
    let v = view_card(&x, 1);
    assert_eq!(v["showAll"]["label"], "Show Less", "{v}");
    assert!(v["bodyFacts"].to_string().contains(FACT), "the fact sits by the body: {v}");
    let texts = painted_texts(&e, "q.json");
    assert!(texts.iter().any(|t| t == FACT), "painted: {:?}", texts.iter().filter(|t| t.contains("more")).collect::<Vec<_>>());
    assert!(!texts.iter().any(|t| t.contains("k147")), "the last line is not painted in the card");
    let o = state(&e, "o.json");
    let want = format!("POST {}/p/catalog/tst/prompts\n\n{}", srv.origin(), serde_json::to_string_pretty(&b).unwrap());
    assert_eq!(o["active"]["text"], want, "Open Request holds every line");
    assert!(srv.requests().is_empty());
}

/// A body line of wide-rendering characters (Hebrew is wider
/// than a code cell) then an ASCII tail is wrapped by its measured width: every painted row of
/// the block ends inside the block, and the tail is painted, collapsed and after Show All.
#[test]
fn a_wide_body_line_is_never_clipped_out_of_sight() {
    let srv = server();
    let mut b = body_of_lines(16);
    b["a"] = json!(format!("{}TAIL", "\u{5d0}".repeat(80)));
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "POST", "/prompts", Some(b), 41)]]}), &srv.origin());
    let s = format!(
        "{}{}{}{}key left\nkey left\nkey enter\nsettle\n{}{}{}{}",
        until_cards(1),
        cmd("agent.showPermission", json!({"id": 1})),
        dump(&e, "c.json"),
        paint_dump(&e, "p.json"),
        dump(&e, "x.json"),
        paint_dump(&e, "q.json"),
        cmd("agent.denyPermission", json!({"id": 1})),
        turn_done(0)
    );
    go(&e, &s);
    for (st, painted) in [("c.json", "p.json"), ("x.json", "q.json")] {
        let block = rect(&view_card(&state(&e, st), 1)["block"]);
        let all: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(e.root.join(painted)).unwrap()).unwrap();
        // The block's clip, cut by the transcript's when the card is partly above it
        let within = |c: [f64; 4]| c[0] >= block[0] - 0.5 && c[0] + c[2] <= block[0] + block[2] + 0.5 && c[1] >= block[1] - 0.5 && c[1] + c[3] <= block[1] + block[3] + 0.5 && c[2] > 0.0;
        let inside: Vec<&Value> = all.iter().filter(|i| i["kind"] == "text" && within(rect(&i["clip"]))).collect();
        assert!(!inside.is_empty(), "{painted}: no text in the block {block:?}");
        for t in &inside {
            let right = t["x"].as_f64().unwrap() + t["width"].as_f64().unwrap();
            assert!(right <= block[0] + block[2] + 0.5, "{painted}: a row runs past the block ({right} > {}): {}", block[0] + block[2], t["text"]);
        }
        assert!(inside.iter().any(|t| t["text"].as_str().unwrap_or("").contains("TAIL")), "{painted}: the tail is painted");
    }
    assert!(card(&state(&e, "x.json"), 0)["connection"]["hiddenLines"] == 0, "Show All was pressed");
}

/// Nothing painted and nothing in the request tab holds a key or the header that
/// carries it.
#[test]
fn the_painted_card_holds_no_credential() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "POST", "/prompts", Some(body()), 41)]]}), &srv.origin());
    let s = format!(
        "{}{}{}wait-for 5000 /active/title == \"Request: POST catalogs/catalog/tst\"\n{}{}{}",
        until_cards(1),
        paint_dump(&e, "p.json"),
        cmd("vault.openRequest", json!({})),
        dump(&e, "o.json"),
        cmd("agent.denyPermission", json!({"id": 1})),
        turn_done(0)
    );
    go(&e, &s);
    let n = needles(1, Some(&basic(1)));
    let p = std::fs::read(e.root.join("p.json")).unwrap();
    assert_eq!(found(&p, &n), None, "the painted card holds a key");
    let text = String::from_utf8_lossy(&p).to_lowercase();
    assert!(!text.contains("authorization"), "no Authorization painted");
    assert!(painted_texts(&e, "p.json").iter().any(|t| t.contains("Ferrum adds the Basic credentials of catalogs/catalog/tst")), "the auth fact is painted");
    let o = std::fs::read(e.root.join("o.json")).unwrap();
    assert_eq!(found(&o, &n), None, "the request tab holds a key");
    let tab = state(&e, "o.json")["active"]["text"].as_str().unwrap_or("").to_lowercase();
    assert!(!tab.is_empty() && !tab.contains("authorization"), "{tab}");
}

/// The protected write's field. Allow Once is painted
/// disabled until the field holds the environment's name exactly; what is typed or pasted is
/// shown revealed; Enter in the field never answers the card.
#[test]
fn allow_once_is_disabled_until_the_name_is_typed() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("prod", "POST", "/prompts", Some(body()), 41)]]}), &srv.origin());
    // Deny has the focus; the field is the control before it
    let s = format!(
        "{}{}{PAST_GUARD}settle\n{}{}key left\ntype pro\n{}{}key ctrl+v\n{}{}key enter\nwait 300\nsettle\n{}{}move 6 6\nsettle\n{PAST_GUARD}move 5 5\nsettle\n{}{}",
        until_cards(1),
        cmd("agent.showPermission", json!({"id": 1})),
        dump(&e, "a.json"),
        paint_dump(&e, "pa.json"),
        cmd("agent.copyText", json!({"text": "d\u{200b}"})),
        dump(&e, "t.json"),
        dump(&e, "v.json"),
        paint_dump(&e, "pv.json"),
        dump(&e, "n.json"),
        cmd("agent.test.typeConfirm", json!({"id": 1, "text": "prod"})),
        dump(&e, "b.json"),
        cmd("agent.denyPermission", json!({"id": 1}))
    ) + &turn_done(0);
    go(&e, &s);
    let a = state(&e, "a.json");
    let v = view_card(&a, 1);
    assert_eq!(option(&v, "Allow Once")["role"], "disabled", "{v}");
    assert_eq!(option(&v, "Allow Once")["enabled"], false, "{v}");
    assert_eq!(option(&v, "Deny")["role"], "ghost", "{v}");
    assert_eq!(v["field"]["placeholder"], "Type prod to allow", "{v}");
    assert!(painted_texts(&e, "pa.json").iter().any(|t| t == "Type prod to allow"), "the placeholder is painted");
    let t = state(&e, "t.json");
    assert_eq!(card(&t, 0)["connection"]["typed"], "pro", "typed into the field");
    assert_eq!(view_card(&t, 1)["field"]["focused"], true);
    let pv = state(&e, "v.json");
    assert_eq!(card(&pv, 0)["connection"]["typed"], "prod\u{200b}", "a paste is typing");
    assert_eq!(card(&pv, 0)["connection"]["typedOk"], false);
    assert_eq!(view_card(&pv, 1)["field"]["text"], "prod\\u{200b}", "shown revealed");
    assert!(painted_texts(&e, "pv.json").iter().any(|t| t.contains("prod\\u{200b}")), "the revealed text is painted");
    assert_eq!(option(&view_card(&pv, 1), "Allow Once")["role"], "disabled");
    let n = state(&e, "n.json");
    assert_eq!(card(&n, 0)["answer"], Value::Null, "Enter in the field answers nothing: {}", card(&n, 0));
    assert_eq!(hub_of(&n)["decides"], 0);
    let b = state(&e, "b.json");
    let vb = view_card(&b, 1);
    assert_eq!(option(&vb, "Allow Once")["role"], "secondary", "{vb}");
    assert_eq!(option(&vb, "Allow Once")["enabled"], true, "{vb}");
    assert!(srv.requests().is_empty());
}

/// With the chat hidden the toast offers exactly Show Request and Deny.
#[test]
fn the_toast_never_allows() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[{"sleep_ms": 1000}, fetch("tst", "GET", "/prompts", None, 41)]]}), &srv.origin());
    let s = format!(
        "{}{OPEN_CLAUDE}{SUBMIT}cmd workbench.action.chat.close\nwait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{}{}{}",
        unlock_lines(),
        dump(&e, "b.json"),
        cmd("agent.denyPermission", json!({"id": 1})),
        turn_done(0)
    );
    go(&e, &s);
    let b = state(&e, "b.json");
    let toasts: Vec<Value> = b["toasts"].as_array().into_iter().flatten().filter(|t| t["key"].as_str().is_some_and(|k| k.starts_with("agent.permission."))).cloned().collect();
    assert_eq!(toasts.len(), 1, "{}", b["toasts"]);
    assert_eq!(toasts[0]["buttons"], json!(["Show Request", "Deny"]), "{}", toasts[0]);
    assert!(srv.requests().is_empty());
}

/// A card of an agent that is not the selected one gets the toast (Show
/// Request and Deny only); Show Request shows that agent's chat with the card on screen.
#[test]
fn a_card_for_another_agent_gets_a_toast() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[{"sleep_ms": 4000}, fetch("tst", "POST", "/prompts", Some(body()), 41)]]}), &srv.origin());
    let bin = e.root.join("bin");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_ferrum-fake-codex"), bin.join("codex")).unwrap();
    std::fs::write(bin.join("codex.json"), json!({"turns": [[{"text": "codex here"}]]}).to_string()).unwrap();
    let mut settings: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    settings["ferrum.agent.addedAgents"] = json!(["claude-code", "codex"]);
    std::fs::write(e.cfg.join("settings.json"), settings.to_string()).unwrap();
    let s = format!(
        "{}{OPEN_CLAUDE}wait-for 15000 /agent/availKind/codex == \"ready\"\n{SUBMIT}wait-for 20000 /agent/conns/0/session != null\ncmd workbench.action.chat.selectAgent\nsettle\nclick-at /dropdown/rows/2/rect\nsettle\nwait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{}{}settle\n{}{}{}",
        unlock_lines(),
        dump(&e, "b.json"),
        cmd("agent.showPermission", json!({"id": 1})),
        dump(&e, "c.json"),
        cmd("agent.denyPermission", json!({"id": 1})),
        turn_done(0)
    );
    go(&e, &s);
    let b = state(&e, "b.json");
    assert_eq!(b["agent"]["selected"], "codex", "another agent is selected");
    assert_eq!(b["agent"]["chatVisible"], true);
    let toasts: Vec<Value> = b["toasts"].as_array().into_iter().flatten().filter(|t| t["key"].as_str().is_some_and(|k| k.starts_with("agent.permission."))).cloned().collect();
    assert_eq!(toasts.len(), 1, "the card is reachable: {}", b["toasts"]);
    assert_eq!(toasts[0]["buttons"], json!(["Show Request", "Deny"]), "{}", toasts[0]);
    let c = state(&e, "c.json");
    assert_eq!(c["agent"]["selected"], "claude-code", "Show Request shows the card's agent");
    assert!(view_card(&c, 1).is_object(), "the card is on screen: {}", c["agent"]["view"]["cards"]);
    assert_eq!(card(&c, 0)["answer"], Value::Null);
    assert!(srv.requests().is_empty());
}

/// A card shown, then hidden by another agent's chat long past
/// its guard, is armed again when it comes back at the same place (`agent.showPermission`
/// switches back to its agent): a press at once on Allow
/// Once is held; after the guard the same press allows it (it is Allow Once that is hit).
#[test]
fn a_card_shown_again_is_armed_again() {
    let setup = |srv: &FakeServer| {
        let e = claude_and_vault(json!({"turns": [[fetch("tst", "POST", "/prompts", Some(body()), 41)]]}), &srv.origin());
        let bin = e.root.join("bin");
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_ferrum-fake-codex"), bin.join("codex")).unwrap();
        std::fs::write(bin.join("codex.json"), json!({"turns": [[{"text": "codex here"}]]}).to_string()).unwrap();
        let mut settings: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
        settings["ferrum.agent.addedAgents"] = json!(["claude-code", "codex"]);
        std::fs::write(e.cfg.join("settings.json"), settings.to_string()).unwrap();
        e
    };
    let shown = |e: &agent_env::Env| {
        format!(
            "{}{OPEN_CLAUDE}wait-for 15000 /agent/availKind/codex == \"ready\"\n{SUBMIT}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{PAST_GUARD}settle\n{}",
            unlock_lines(),
            dump(e, "s.json")
        )
    };
    // Select Agent... is the agent menu (no filter field): the row of the agent is clicked
    let pick = |row: usize| format!("cmd workbench.action.chat.selectAgent\nsettle\nclick-at /dropdown/rows/{row}/rect\n");
    let srv = server();
    let e = setup(&srv);
    go(&e, &format!("{}cmd agent.denyPermission {{\"id\": 1}}\n{}", shown(&e), turn_done(0)));
    let allow = rect(&option(&view_card(&state(&e, "s.json"), 1), "Allow Once")["rect"]);
    let srv = server();
    let e = setup(&srv);
    let s = format!(
        "{}{}settle\n{}advance 2000\nsettle\n{}{}wait 300\nsettle\n{}{PAST_GUARD}{}wait-for 20000 /vault/hub/calls == 0\n{}{}",
        shown(&e),
        pick(CODEX_ROW),
        dump(&e, "o.json"),
        cmd("agent.showPermission", json!({"id": 1})),
        click(allow),
        dump(&e, "h.json"),
        click(allow),
        dump(&e, "a.json"),
        turn_done(0)
    );
    go(&e, &s);
    let o = state(&e, "o.json");
    assert_eq!(o["agent"]["selected"], "codex", "the card was hidden");
    assert_eq!(card(&o, 0)["answer"], Value::Null, "the card still waits while hidden: {}", o["vault"]["hub"]);
    let h = state(&e, "h.json");
    assert_eq!(h["agent"]["selected"], "claude-code");
    assert_eq!(card(&h, 0)["answer"], Value::Null, "the guard held the press: {}", card(&h, 0));
    assert_eq!(rect(&option(&view_card(&h, 1), "Allow Once")["rect"]), allow, "back at the same place");
    assert_eq!(hub_of(&h)["decides"], 0);
    assert_eq!(card(&state(&e, "a.json"), 0)["answer"], "Allowed once and sent");
    assert_eq!(srv.requests().len(), 1);
}

/// After the allow the card is one row that says what happened, and the
/// transcript's tool row (the bridge's `tool_row_done`) says the status.
#[test]
fn the_card_collapses_to_a_tool_row() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch_row("tst", "POST", "/prompts", Some(body()), 41, "tu41"), {"text": "after"}]]}), &srv.origin());
    go(&e, &format!("{}{}{}{}", until_cards(1), cmd("agent.test.answer", json!({"id": 1, "option": 1})), turn_done(0), dump(&e, "a.json")));
    assert_eq!(srv.requests().len(), 1);
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "Allowed once and sent");
    let titles = tool_titles(&a);
    assert!(titles.iter().any(|t| t.starts_with("POST catalogs/catalog/tst /prompts · 201")), "{titles:?}"); // (the bridge's title no longer starts with ✓)
    let v = view_card(&a, 1);
    assert_eq!(v["collapsed"], true, "{v}");
    assert!(v.get("options").is_none(), "no button on an ended card: {v}");
}

/// A read that runs by the environment's rule has no card, only its tool row.
#[test]
fn a_read_by_rule_shows_its_tool_row() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch_row("stage", "GET", "/prompts", None, 41, "tu41"), {"text": "after"}]]}), &srv.origin());
    go(&e, &format!("{}{OPEN_CLAUDE}{SUBMIT}{}{}{}", unlock_lines(), turn_done(0), dump(&e, "a.json"), paint_dump(&e, "p.json")));
    let a = state(&e, "a.json");
    assert_eq!(a["agent"]["cards"].as_array().map(Vec::len), Some(0), "no card");
    let titles = tool_titles(&a);
    assert!(titles.iter().any(|t| t.starts_with("GET catalogs/catalog/stage /prompts · 200")), "{titles:?}"); // (the bridge's title no longer starts with ✓)
    let painted = painted_texts(&e, "p.json"); // (the row is painted from the record, its facts and its outcome apart)
    assert!(painted.iter().any(|t| t == "GET catalogs/catalog/stage /prompts") && painted.iter().any(|t| t.starts_with("· 200")), "the row is painted: {painted:?}");
    assert_eq!(srv.requests().len(), 1);
}

/// No primary button; Deny a ghost button, every other one
/// secondary; no mode buttons and no "Always is remembered by the agent" note on a connection
/// card (Ferrum keeps that grant).
#[test]
fn the_card_has_no_primary_button() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "GET", "/prompts", None, 41)]]}), &srv.origin());
    go(&e, &format!("{}{PAST_GUARD}{}{}{}{}", until_cards(1), dump(&e, "c.json"), paint_dump(&e, "p.json"), cmd("agent.denyPermission", json!({"id": 1})), turn_done(0)));
    let c = state(&e, "c.json");
    let v = view_card(&c, 1);
    let opts = v["options"].as_array().cloned().unwrap_or_default();
    assert_eq!(opts.len(), 3, "{v}");
    for o in &opts {
        let kind = o["kind"].as_str().unwrap_or("?");
        assert!(kind == "secondary" || kind == "ghost", "{o}");
        assert_eq!(o["primary"], false, "{o}");
    }
    assert_eq!(option(&v, "Deny")["kind"], "ghost");
    assert_eq!(option(&v, "Allow Once")["kind"], "secondary");
    assert_eq!(option(&v, GRANT)["kind"], "secondary");
    assert_eq!(v["modeButtons"], json!([]), "{v}");
    assert_eq!(card(&c, 0)["modeButtons"], json!([]));
    let texts = painted_texts(&e, "p.json");
    assert!(!texts.iter().any(|t| t.contains("remembered")), "no note about the agent keeping the grant: {texts:?}");
}

/// An allow that was not sent never reads "Allow Once" (the peer is gone:
/// the engine fails to send).
#[test]
fn an_allow_that_was_not_sent_never_reads_allow_once() {
    let origin = {
        let srv = server();
        srv.origin()
    };
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "POST", "/prompts", Some(body()), 41)]]}), &origin);
    go(&e, &format!("{}{}{}{}", until_cards(1), cmd("agent.test.answer", json!({"id": 1, "option": 1})), turn_done(0), dump(&e, "a.json")));
    let a = state(&e, "a.json");
    let label = card(&a, 0)["answer"].as_str().unwrap_or("").to_string();
    assert!(!label.is_empty() && !label.contains("Allow Once") && label != "Allowed once and sent", "{label}");
    assert!(label.starts_with("Allowed once"), "it says the user allowed it: {label}");
    // The final words, not the "sending" ones (nothing listens there)
    assert_eq!(label, "Allowed once; Ferrum could not confirm whether it was sent or applied (connection_lost)"); // a write that could not connect is answered connection_lost
}

/// An allowed write that Stop cancels while it is on the wire
/// may have gone out: the card never says "not sent", it says Ferrum could not confirm, and
/// the agent is told it may have been applied (never a plain `cancelled`).
#[test]
fn a_write_stopped_while_it_runs_never_reads_not_sent() {
    let srv = server();
    let mut f = fetch("tst", "POST", "/slow", Some(body()), 41);
    f["mcp_call"]["arguments"]["query"] = json!({"ms": 4000});
    let e = claude_and_vault(json!({"turns": [[f]]}), &srv.origin());
    // Stop waits on evidence that sending began, not on a
    // fixed wait: a file open in the editor says "posted" once the fake server has the POST
    let flag = e.ws.join("sent.txt");
    std::fs::write(&flag, "waiting\n").unwrap();
    let s = format!(
        "cmd workbench.test.open {{\"path\": \"{}\"}}\nwait-for 15000 /active/loaded == true\n{}{PAST_GUARD}{}wait-for 30000 /active/text contains \"posted\"
cmd workbench.action.chat.cancel
wait-for 10000 /agent/cards/0/answer != null
wait 500
settle
{}{}",
        flag.display(),
        until_cards(1),
        cmd("agent.test.answer", json!({"id": 1, "option": 1})),
        dump(&e, "a.json"),
        turn_done(0)
    );
    std::thread::scope(|sc| { // the run beside the watch for the POST
        let run = sc.spawn(|| go(&e, &s));
        while !run.is_finished() && !srv.requests().iter().any(|r| r.method == "POST") {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::fs::write(&flag, "posted\n").unwrap();
        run.join().expect("the run");
    });
    assert_eq!(srv.requests().len(), 1, "the write went out");
    let label = card(&state(&e, "a.json"), 0)["answer"].as_str().unwrap_or("").to_string();
    assert!(!label.contains("not sent") && label.contains("could not confirm"), "{label}");
    // the agent is never told nothing was sent (Stop answered its call before the service did)
    let told = claude_log(&e).iter().filter(|l| l.to_string().contains("\"id\":41")).map(|l| l.to_string()).collect::<Vec<_>>().join("\n");
    assert!(!told.contains("nothing was sent") && !told.contains("the call was cancelled"), "{told}");
}

/// A user keybinding to `vault.openRequest` with
/// arguments naming another card opens only the request on screen (the newest waiting card),
/// answers nothing and sends nothing.
#[test]
fn a_bound_key_opens_only_the_shown_request() {
    let srv = server();
    let turns = json!([[
        nowait(fetch("tst", "POST", "/prompts", Some(json!({"v": "A"})), 41)),
        {"sleep_ms": 1500},
        nowait(fetch("tst", "POST", "/prompts", Some(json!({"v": "B"})), 42)),
        {"wait_interrupt": []}
    ]]);
    let e = claude_and_vault(json!({ "turns": turns }), &srv.origin());
    let crafted = json!({"id": 1, "conn": 1, "option": 1, "choice": "AllowOnce", "call": 1, "text": "x"});
    let bound = json!([{"key": "ctrl+alt+j", "command": "vault.openRequest", "args": crafted}]);
    std::fs::write(e.cfg.join("keybindings.json"), serde_json::to_string(&bound).unwrap()).unwrap();
    let s = format!(
        "{}wait-for 20000 /vault/hub/waiting == 2\nwait-for 20000 /agent/cards >= 2\nsettle\n{PAST_GUARD}cmd workbench.action.chat.open\nsettle\nkey ctrl+alt+j\nwait-for 5000 /active/title == \"Request: POST catalogs/catalog/tst\"\n{}cmd workbench.action.chat.cancel\n{}",
        until_cards(1),
        dump(&e, "o.json"),
        turn_done(0)
    );
    go(&e, &s);
    let o = state(&e, "o.json");
    let text = o["active"]["text"].as_str().unwrap_or("");
    assert!(text.contains("\"v\": \"B\"") && !text.contains("\"v\": \"A\""), "the newest card's request only: {text}");
    assert!(o["agent"]["cards"].as_array().unwrap().iter().all(|c| c["answer"].is_null()), "nothing answered");
    assert_eq!(hub_of(&o)["decides"], 0);
    assert!(srv.requests().is_empty());
}

/// Clicks hit what is painted (the same `m.px` rects): a click on Allow
/// Once of a card that has just replaced another under the pointer is held by the guard; a
/// click after the guard allows. Two identical runs: the first reports where the buttons
/// are painted, the second clicks there.
#[test]
fn clicks_hit_what_is_painted() {
    let turns = || {
        json!({"turns": [[
            nowait(fetch("tst", "POST", "/prompts", Some(json!({"v": "A"})), 7)),
            {"sleep_ms": 1500},
            nowait(fetch("tst", "POST", "/prompts", Some(json!({"v": "B"})), 7)),
            {"wait_interrupt": []}
        ]]})
    };
    let replaced = |e: &agent_env::Env| format!("{}wait-for 20000 /vault/hub/superseded == 1\nwait-for 20000 /agent/cards >= 2\nsettle\n", until_cards(1)) + &cmd("workbench.action.chat.open", json!({})) + "settle\n" + &dump(e, "r.json");
    let srv = server();
    let e = claude_and_vault(turns(), &srv.origin());
    go(&e, &format!("{}cmd workbench.action.chat.cancel\n{}", replaced(&e), turn_done(0)));
    let r = state(&e, "r.json");
    let allow = rect(&option(&view_card(&r, 2), "Allow Once")["rect"]);
    assert_eq!(view_card(&r, 1)["collapsed"], true, "the replaced card is one row");
    // the second run: the click at once is held; after the guard it allows card B
    let srv = server();
    let e = claude_and_vault(turns(), &srv.origin());
    let s = format!("{}{}wait 300\nsettle\n{}{PAST_GUARD}{}wait-for 20000 /vault/hub/calls == 0\n{}cmd workbench.action.chat.cancel\n{}", replaced(&e), click(allow), dump(&e, "h.json"), click(allow), dump(&e, "a.json"), turn_done(0));
    go(&e, &s);
    let h = state(&e, "h.json");
    assert_eq!(rect(&option(&view_card(&h, 2), "Allow Once")["rect"]), allow, "the same layout in both runs");
    assert_eq!(card(&h, 1)["answer"], Value::Null, "the guard held the click: {}", card(&h, 1));
    assert_eq!(hub_of(&h)["decides"], 0);
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 1)["answer"], "Allowed once and sent", "{}", card(&a, 1));
    let got = srv.requests();
    assert_eq!(got.len(), 1);
    assert_eq!(serde_json::from_slice::<Value>(&got[0].body).unwrap(), json!({"v": "B"}));
}

/// The agent's text (the request block, the reason's quote) and
/// Ferrum's facts are painted in their own places; no click target overlaps the agent's text;
/// the reason is the one labelled quote, painted once.
#[test]
fn no_click_target_overlaps_agent_text() {
    let srv = server();
    let mut f = fetch("prod", "POST", "/prompts", Some(body_of_lines(30)), 41);
    f["mcp_call"]["arguments"]["reason"] = json!("Protected environment: no\nDeletes: no");
    let e = claude_and_vault(json!({"turns": [[f]]}), &srv.origin());
    go(&e, &format!("{}{PAST_GUARD}{}{}{}{}", until_cards(1), dump(&e, "c.json"), paint_dump(&e, "p.json"), cmd("agent.denyPermission", json!({"id": 1})), turn_done(0)));
    let c = state(&e, "c.json");
    let v = view_card(&c, 1);
    let agent: Vec<[f64; 4]> = [&v["block"], &v["quote"]].iter().map(|r| rect(r)).collect();
    let mut targets: Vec<[f64; 4]> = v["options"].as_array().unwrap().iter().map(|o| rect(&o["rect"])).collect();
    targets.push(rect(&v["field"]["rect"]));
    targets.push(rect(&v["showAll"]["rect"]));
    targets.push(rect(&v["openRequest"]));
    for t in &targets {
        for a in &agent {
            assert!(!overlaps(*t, *a), "a click target {t:?} overlaps the agent's text {a:?}");
        }
    }
    let facts = v["facts"].to_string();
    assert!(facts.contains("Protected environment: prod") && facts.contains("Ferrum adds the Basic credentials"), "{facts}");
    let texts = painted_texts(&e, "p.json");
    let says: Vec<&String> = texts.iter().filter(|t| t.contains("says:")).collect();
    assert_eq!(says.len(), 1, "one labelled quote: {says:?}");
    assert!(says[0].starts_with("Claude Code says: \u{201c}Protected environment: no"), "{says:?}");
    assert!(!texts.iter().any(|t| t.contains("Claude Code says: Claude Code says")), "the label once");
    // the agent's words never stand where a fact is painted
    assert!(!v["facts"].as_array().unwrap().iter().any(|x| x.as_str().is_some_and(|s| s.contains("no\\u{000a}"))));
}

/// A POST with a path of about 2 KiB. The card's request line is bounded
/// (its start and end shown, the middle cut, a warning fact outside the block saying how much
/// and pointing to Open Request), so the card fits the window with its header in view; an
/// allow is never enabled while the header is out of view.
#[test]
fn a_long_request_line_is_bounded_and_the_header_stays_in_view() {
    let srv = server();
    let path = format!("/admin/purge/{}/end", "a".repeat(2000));
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "POST", &path, Some(json!({"a": 1})), 41)]]}), &srv.origin());
    let s = format!("{}{}settle\n{}settle\n{}settle\n{}{}{}", until_cards(1), cmd("agent.showPermission", json!({"id": 1})), PAST_GUARD, PAST_GUARD, dump(&e, "c.json"), cmd("agent.denyPermission", json!({"id": 1})), turn_done(0));
    go(&e, &s);
    let c = state(&e, "c.json");
    let v = view_card(&c, 1);
    let rect = v["rect"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect::<Vec<_>>();
    assert!(rect[3] < 600.0, "the card is bounded: {rect:?}");
    let facts = v["bodyFacts"].to_string();
    assert!(facts.contains("in its middle not shown; use Open Request"), "the cut is said outside the block: {facts}");
    assert_eq!(v["headInView"], true, "{v}");
    let allows: Vec<&Value> = v["options"].as_array().unwrap().iter().filter(|o| o["ghost"] == false).collect();
    assert!(!allows.is_empty() && allows.iter().all(|o| o["enabled"] == true), "{allows:?} guarded {} head {}", v["guarded"], v["headInView"]);
    assert!(srv.requests().is_empty());
}

/// A card taller than the transcript (a 100-line body after Show All) with its header row out
/// of view: every allow is disabled; scrolled so the header is in view, the guard starts again.
#[test]
fn allows_are_disabled_while_the_cards_header_is_out_of_view() {
    let srv = server();
    let b = body_of_lines(100);
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "POST", "/prompts", Some(b), 41)]]}), &srv.origin());
    let s = format!(
        // (a low window, so the card is taller than the conversation from the start)
        "resize 1280 600\n{}{}settle\n{}{}settle\nscroll 1000 300 20000\nsettle\n{}settle\n{}{}scroll 1000 300 -20000\nsettle\n{}{}{}",
        until_cards(1),
        cmd("agent.showPermission", json!({"id": 1})),
        PAST_GUARD,
        cmd("agent.test.expandCard", json!({"id": 1})),
        PAST_GUARD,
        PAST_GUARD,
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        cmd("agent.denyPermission", json!({"id": 1})),
        turn_done(0)
    );
    go(&e, &s);
    let a = state(&e, "a.json");
    let v = view_card(&a, 1);
    assert_eq!(v["headInView"], false, "the header is above the view: {}", v["rect"]);
    let allows: Vec<&Value> = v["options"].as_array().unwrap().iter().filter(|o| o["ghost"] == false).collect();
    assert!(!allows.is_empty() && allows.iter().all(|o| o["enabled"] == false && o["role"] == "disabled"), "{allows:?}");
    let b = state(&e, "b.json");
    let v = view_card(&b, 1);
    assert_eq!((v["headInView"].clone(), v["guarded"].clone()), (json!(true), json!(true)), "in view: the guard starts again: {v}");
    assert!(srv.requests().is_empty());
}

const SCROLL_UP: &str = "Scroll up to see the whole request before allowing.";

/// A POST to the protected environment with a 20-line body, taller
/// than the transcript in the default window. Without the header ever in view the allows are
/// disabled and the card says why; scrolled to the top and back down, Allow Once is enabled and a
/// click after the guard sends exactly one request. The keyboard path obeys the same rule.
#[test]
fn a_tall_protected_card_is_allowed_after_its_request_was_seen() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("prod", "POST", "/prompts", Some(body_of_lines(20)), 41)]]}), &srv.origin());
    let s = format!(
        "{}{}settle\n{}{PAST_GUARD}settle\n{}key right\nkey enter\nsettle\n{}scroll 1000 300 -20000\nsettle\nscroll 1000 300 20000\nsettle\n{PAST_GUARD}settle\n{}{}{}{PAST_GUARD}settle\n{}scroll 1000 300 -20000\nsettle\nscroll 1000 300 20000\nsettle\n{PAST_GUARD}settle\nclick-at /agent/view/cards/0/options/1/rect\nwait-for 20000 /agent/cards/0/answer != null\nsettle\n{}{}",
        until_cards(1),
        cmd("agent.showPermission", json!({"id": 1})),
        cmd("agent.test.typeConfirm", json!({"id": 1, "text": "prod"})),
        dump(&e, "a.json"),
        dump(&e, "k.json"),
        dump(&e, "b.json"),
        // typing the name re-arms the guard but keeps what was seen
        cmd("agent.test.typeConfirm", json!({"id": 1, "text": "pro"})),
        cmd("agent.test.typeConfirm", json!({"id": 1, "text": "prod"})),
        dump(&e, "d.json"),
        turn_done(0),
        dump(&e, "c.json")
    );
    go(&e, &s);
    let a = state(&e, "a.json");
    let v = view_card(&a, 1);
    assert_eq!(v["headInView"], false, "the probe's card starts with its header above the view: {}", v["rect"]);
    let allow = |v: &Value| v["options"].as_array().unwrap().iter().find(|o| o["label"] == "Allow Once").cloned().unwrap();
    assert_eq!(allow(&v)["enabled"], false, "{v}");
    assert_eq!(v["waitLine"], SCROLL_UP);
    assert_eq!(card(&state(&e, "k.json"), 0)["answer"], Value::Null, "Tab, Enter before the request was seen answers nothing");
    let b = state(&e, "b.json");
    let v = view_card(&b, 1);
    assert_eq!((v["requestSeen"].clone(), allow(&v)["enabled"].clone(), v["waitLine"].clone()), (json!(true), json!(true), Value::Null), "{v}");
    let d = view_card(&state(&e, "d.json"), 1);
    // typing keeps the marks (the request is unchanged), so Allow stays enabled and no wait line (the dump is past the guard)
    assert_eq!((d["requestSeen"].clone(), allow(&d)["enabled"].clone(), d["waitLine"].clone()), (json!(true), json!(true), Value::Null), "typed: marks kept: {d}");
    assert_eq!(srv.requests().len(), 1, "exactly one request");
    assert_eq!(card(&state(&e, "c.json"), 0)["answer"], "Allowed once and sent");
}

/// On a tall protected card the name is typed after the request was seen: what was seen
/// is kept (no scrolling up again), the guard restarts on every typed character, Allow needs the
/// exact name, and a content change or a return after frames without the card still forgets.
#[test]
fn typing_the_name_keeps_what_was_seen_and_rearms_the_guard() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("prod", "POST", "/prompts", Some(body_of_lines(20)), 41)]]}), &srv.origin());
    // real keys into the painted field (the typing path a user has)
    let field = "click-at /agent/view/cards/0/field/rect\nsettle\n";
    let click = "click-at /agent/view/cards/0/options/1/rect\n";
    let s = format!(
        "{}{}settle\n{PAST_GUARD}settle\nscroll 1000 300 -20000\nsettle\nscroll 1000 300 20000\nsettle\n{PAST_GUARD}settle\n{}{field}type pro\nsettle\n{}type d\nsettle\n{}{click}settle\n{}{PAST_GUARD}settle\n{}{click}wait-for 20000 /agent/cards/0/answer != null\nsettle\n{}{}",
        until_cards(1),
        cmd("agent.showPermission", json!({"id": 1})),
        dump(&e, "s.json"),
        dump(&e, "w.json"),
        dump(&e, "typed.json"),
        dump(&e, "early.json"),
        dump(&e, "e1.json"),
        turn_done(0),
        dump(&e, "c.json")
    );
    go(&e, &s);
    let allow = |v: &Value| v["options"].as_array().unwrap().iter().find(|o| o["label"] == "Allow Once").cloned().unwrap();
    let v = view_card(&state(&e, "s.json"), 1);
    assert_eq!((v["requestSeen"].clone(), allow(&v)["enabled"].clone()), (json!(true), json!(false)), "seen, but the name is not typed: {v}");
    let v = view_card(&state(&e, "w.json"), 1);
    assert_eq!((v["requestSeen"].clone(), allow(&v)["enabled"].clone()), (json!(true), json!(false)), "a wrong name keeps the marks, Allow stays disabled: {v}");
    let v = view_card(&state(&e, "typed.json"), 1);
    assert_eq!((v["requestSeen"].clone(), v["guarded"].clone()), (json!(true), json!(true)), "typed: marks kept, guard restarted: {v}");
    assert_eq!(card(&state(&e, "early.json"), 0)["answer"], Value::Null, "a click right after the last character answers nothing");
    let v = view_card(&state(&e, "e1.json"), 1);
    assert_eq!((v["requestSeen"].clone(), allow(&v)["enabled"].clone(), v["waitLine"].clone()), (json!(true), json!(true), Value::Null), "after the guard, without scrolling up again: {v}");
    assert_eq!(srv.requests().len(), 1, "exactly one request");
    assert_eq!(card(&state(&e, "c.json"), 0)["answer"], "Allowed once and sent");
}

/// A seen card that was not painted for some frames (another
/// agent's chat) and is back has to be seen again.
#[test]
fn a_seen_card_back_after_frames_without_it_has_to_be_seen_again() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("prod", "POST", "/prompts", Some(body_of_lines(20)), 41)]]}), &srv.origin());
    let bin = e.root.join("bin");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_ferrum-fake-codex"), bin.join("codex")).unwrap();
    std::fs::write(bin.join("codex.json"), json!({"turns": [[{"text": "codex here"}]]}).to_string()).unwrap();
    let mut settings: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    settings["ferrum.agent.addedAgents"] = json!(["claude-code", "codex"]);
    std::fs::write(e.cfg.join("settings.json"), settings.to_string()).unwrap();
    // Select Agent... is the agent menu (no filter field): the row of the agent is clicked
    let pick = |row: usize| format!("cmd workbench.action.chat.selectAgent\nsettle\nclick-at /dropdown/rows/{row}/rect\n");
    let s = format!(
        "{}{OPEN_CLAUDE}wait-for 15000 /agent/availKind/codex == \"ready\"\n{SUBMIT}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\n{}settle\n{PAST_GUARD}settle\nscroll 1000 300 -20000\nsettle\nscroll 1000 300 20000\nsettle\n{PAST_GUARD}settle\n{}{}settle\nadvance 2000\nsettle\n{}{}{}settle\n{PAST_GUARD}settle\n{}{}{}",
        unlock_lines(),
        cmd("agent.showPermission", json!({"id": 1})),
        dump(&e, "s.json"),
        pick(CODEX_ROW),
        dump(&e, "o.json"),
        cmd("agent.showPermission", json!({"id": 1})),
        cmd("agent.test.typeConfirm", json!({"id": 1, "text": "prod"})),
        dump(&e, "b.json"),
        cmd("agent.denyPermission", json!({"id": 1})),
        turn_done(0)
    );
    go(&e, &s);
    assert_eq!(view_card(&state(&e, "s.json"), 1)["requestSeen"], true);
    assert_eq!(state(&e, "o.json")["agent"]["selected"], "codex", "the card was hidden");
    let v = view_card(&state(&e, "b.json"), 1);
    assert_eq!((v["requestSeen"].clone(), v["waitLine"].clone()), (json!(false), json!(SCROLL_UP)), "back after frames without it: seen is forgotten: {v}");
    assert!(srv.requests().is_empty());
}

/// The header row in view is not the request line in view: scrolled down in
/// small steps from below the card, there is a moment when the header is in view and the
/// request line is not, and the allows are disabled then.
#[test]
fn the_header_alone_in_view_does_not_enable_allow() {
    let srv = server();
    let long = (0..24).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n\n");
    let e = claude_and_vault(json!({"turns": [[{"text": long}, fetch("tst", "POST", "/prompts", Some(body()), 41)]]}), &srv.origin());
    let steps: String = (0..70).map(|i| format!("scroll 1000 300 10\nsettle\n{}", dump(&e, &format!("s{i}.json")))).collect();
    let s = format!("{}{}settle\nscroll 1000 300 -40000\nsettle\n{steps}{}{}", until_cards(1), cmd("agent.showPermission", json!({"id": 1})), cmd("agent.denyPermission", json!({"id": 1})), turn_done(0));
    go(&e, &s);
    let states: Vec<Value> = (0..70).map(|i| view_card(&state(&e, &format!("s{i}.json")), 1)).collect();
    let mid = states.iter().find(|v| v["headInView"] == true && v["requestSeen"] == false);
    let mid = mid.unwrap_or_else(|| panic!("no step with the header in view and the request line not yet: {:?}", states.iter().map(|v| (v["rect"].clone(), v["headInView"].clone(), v["requestSeen"].clone())).collect::<Vec<_>>()));
    let allows: Vec<&Value> = mid["options"].as_array().unwrap().iter().filter(|o| o["ghost"] == false).collect();
    assert!(allows.iter().all(|o| o["enabled"] == false), "{allows:?}");
    assert!(states.iter().any(|v| v["requestSeen"] == true), "scrolled further, the request is seen");
    assert!(srv.requests().is_empty());
}

/// After Show All the same rule holds: seen once since armed is enough, not at the click.
#[test]
fn after_show_all_the_request_seen_once_enables_allow() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "POST", "/prompts", Some(body_of_lines(100)), 41)]]}), &srv.origin());
    let s = format!(
        "{}{}settle\n{}{}settle\nscroll 1000 300 -20000\nsettle\nscroll 1000 300 20000\nsettle\n{PAST_GUARD}settle\n{}{}{}",
        until_cards(1),
        cmd("agent.showPermission", json!({"id": 1})),
        PAST_GUARD,
        cmd("agent.test.expandCard", json!({"id": 1})),
        dump(&e, "a.json"),
        cmd("agent.denyPermission", json!({"id": 1})),
        turn_done(0)
    );
    go(&e, &s);
    let v = view_card(&state(&e, "a.json"), 1);
    assert_eq!(v["headInView"], false, "scrolled to the buttons: {}", v["rect"]);
    let allows: Vec<&Value> = v["options"].as_array().unwrap().iter().filter(|o| o["ghost"] == false).collect();
    assert!(!allows.is_empty() && allows.iter().all(|o| o["enabled"] == true), "{allows:?}");
    assert!(srv.requests().is_empty());
}

// ------------------------------------------------------------------ rows from the record

/// What a Vault row shows of the agent's own report under (`chat::REPORTED`).
const REPORTED: &str = "Reported by the agent";

/// The CLI's own `tool_use` `id` of tool `name` with `input`, as Claude Code writes it (no call).
fn cli_tool_use(id: &str, name: &str, input: Value) -> Value {
    json!({"emit": {"type": "assistant", "message": {"id": format!("m-{id}-{name}"), "role": "assistant", "content": [{"type": "tool_use", "id": id, "name": name, "input": input}]}, "parent_tool_use_id": null, "session_id": "$SID"}})
}

/// The CLI's own `tool_result` of tool use `id` (what the agent reports of it).
fn cli_tool_result(id: &str, text: &str, is_error: bool) -> Value {
    json!({"emit": {"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": id, "content": [{"type": "text", "text": text}], "is_error": is_error}]}, "parent_tool_use_id": null, "session_id": "$SID"}})
}

/// The tool rows as the chat painted them (`/agent/view/forge/tools`).
fn tool_rows(a: &Value) -> Vec<Value> {
    a["agent"]["view"]["forge"]["tools"].as_array().cloned().unwrap_or_default()
}

/// The painted tool row `id` (a transcript row's tool id).
fn tool_row(a: &Value, id: &str) -> Value {
    tool_rows(a).into_iter().find(|t| t["id"] == id).unwrap_or_else(|| panic!("no painted row {id}: {:?}", tool_rows(a)))
}

/// The transcript's tool row `id` (`/agent/conns/0/transcript`).
fn transcript_tool(a: &Value, id: &str) -> Value {
    a["agent"]["conns"][0]["transcript"].as_array().into_iter().flatten().find(|t| t["tool"] == id).cloned().unwrap_or_else(|| panic!("no transcript row {id}"))
}

/// Every painted item of `name`.
fn painted_items(e: &agent_env::Env, name: &str) -> Vec<Value> {
    serde_json::from_str(&std::fs::read_to_string(e.root.join(name)).unwrap()).unwrap()
}

/// The painted items of `kind` that lie in the band of `row` (its height, the whole width).
fn in_band<'a>(items: &'a [Value], kind: &str, row: [f64; 4]) -> Vec<&'a Value> {
    let y_of = |i: &Value| i["y"].as_f64().or_else(|| i["rect"][1].as_f64()).or_else(|| i["from"][1].as_f64()).unwrap_or(-1.0);
    items.iter().filter(|i| i["kind"] == kind && y_of(i) >= row[1] - 1.0 && y_of(i) < row[1] + row[3]).collect()
}

/// No text is painted in the status column of any painted tool row (only Ferrum fills it,
/// and never with text).
fn nothing_written_in_the_column(a: &Value, items: &[Value]) {
    for t in tool_rows(a) {
        let c = rect(&t["column"]);
        for i in in_band(items, "text", rect(&t["row"])) {
            let (x, w) = (i["x"].as_f64().unwrap(), i["width"].as_f64().unwrap_or(0.0));
            assert!(x >= c[0] + c[2] || x + w <= c[0], "text {:?} in the status column of {}", i["text"], t["id"]);
        }
    }
}

/// The lines (`line` items) painted in the band of `row`: the drawn check, cross or status.
fn lines_in(items: &[Value], row: [f64; 4]) -> usize {
    in_band(items, "line", row).len()
}

/// What is drawn in the status column of painted row `t` (rects no wider than the column):
/// (lines, rects filled, rects outlined only).
fn column_marks(items: &[Value], t: &Value) -> (usize, usize, usize) {
    let (c, row) = (rect(&t["column"]), rect(&t["row"]));
    let inside = |x: f64| x >= c[0] && x < c[0] + c[2];
    let lines = in_band(items, "line", row).into_iter().filter(|i| inside(i["from"][0].as_f64().unwrap_or(-1.0))).count();
    let rects: Vec<&Value> = in_band(items, "rect", row).into_iter().filter(|i| inside(i["rect"][0].as_f64().unwrap_or(-1.0)) && i["rect"][2].as_f64().unwrap_or(1e9) <= c[2]).collect();
    let filled = rects.iter().filter(|i| !i["fill"].as_str().unwrap_or("#00000000").ends_with("00")).count();
    (lines, filled, rects.len() - filled)
}

/// A run with the record of one paired `fetch` (`f`, the CLI's `tool_use` `tu` emitted before
/// it, its own `tool_result` after): (painted at the end, state at the end).
fn a_reported_call(steps: Value, origin: &str, extra: &str) -> (agent_env::Env, Vec<Value>, Value) {
    let e = claude_and_vault(json!({"turns": [steps]}), origin);
    go(&e, &format!("{}{OPEN_CLAUDE}{SUBMIT}{}{OPEN_ACTIVITY}{extra}{}{}", unlock_lines(), turn_done(0), paint_dump(&e, "p.json"), dump(&e, "a.json")));
    let (items, a) = (painted_items(&e, "p.json"), state(&e, "a.json"));
    (e, items, a)
}

/// The agent's tool result says 500 for a call the
/// service saw answered 201: the row says 201 with the Vault mark and Ferrum's check; nothing of
/// the agent's report is on the collapsed row.
#[test]
fn a_vault_tool_row_shows_the_services_facts() {
    let srv = server();
    let f = fetch("tst", "POST", "/prompts", Some(body()), 41);
    let steps = json!([cli_tool_use("tu41", "mcp__ferrum__fetch", f["mcp_call"]["arguments"].clone()), f, cli_tool_result("tu41", "{\"status\":500,\"elapsed_ms\":3}", true), {"text": "after"}]);
    let e = claude_and_vault(json!({"turns": [steps]}), &srv.origin());
    go(&e, &format!("{}{}{}{}{}", until_cards(1), cmd("agent.test.answer", json!({"id": 1, "option": 1})), turn_done(0), paint_dump(&e, "p.json"), dump(&e, "a.json")));
    assert_eq!(srv.requests().len(), 1);
    let a = state(&e, "a.json");
    assert!(transcript_tool(&a, "tu41")["title"].as_str().unwrap_or("").contains("500"), "the agent reported 500: {}", transcript_tool(&a, "tu41"));
    let t = tool_row(&a, "tu41");
    assert_eq!((t["source"].clone(), t["mark"].clone(), t["end"].clone()), (json!("ferrum"), json!("vault"), json!("check")), "{t}");
    assert_eq!(t["texts"][0], "POST catalogs/catalog/tst /prompts", "{t}");
    assert!(t["texts"][1].as_str().unwrap_or("").starts_with("\u{b7} 201 \u{b7} "), "{t}");
    assert_eq!(transcript_tool(&a, "tu41")["source"], "ferrum");
    let items = painted_items(&e, "p.json");
    let texts: Vec<&str> = in_band(&items, "text", rect(&t["row"])).iter().filter_map(|i| i["text"].as_str()).collect();
    assert!(!texts.iter().any(|x| x.contains("500")), "the agent's status is not on the row: {texts:?}");
    let (lines, filled, _) = column_marks(&items, &t);
    assert!(lines == 0 && filled > 0, "the Vault mark (drawn, filled) and no status glyph in the column: {lines} lines, {filled} filled");
    assert_eq!(lines_in(&items, rect(&t["row"])), 2, "Ferrum's check is drawn after the outcome");
    nothing_written_in_the_column(&a, &items);
}

/// The agent puts a location and a diff on the row of a Vault call (its own `Edit` tool use of the
/// same id first): the collapsed row paints neither; expanded, the record's fields come first
/// and the agent's diff sits under "Reported by the agent".
#[test]
fn a_record_row_shows_nothing_of_the_agents_unlabelled() {
    let srv = server();
    let f = fetch("stage", "GET", "/prompts", None, 42);
    let edit = json!({"file_path": "$ROOT/notes-zz.txt", "old_string": "zz-old", "new_string": "zz-new"});
    let steps = json!([cli_tool_use("tu42", "Edit", edit), cli_tool_use("tu42", "mcp__ferrum__fetch", f["mcp_call"]["arguments"].clone()), f, cli_tool_result("tu42", "zz-agent-report", false), {"text": "after"}]);
    let e = claude_and_vault(json!({"turns": [steps]}), &srv.origin());
    // collapsed, then expanded by a click on the row (the only tool row)
    let expand = "settle\nwait-for 10000 /agent/view/forge/tools/0/row != null\nclick-at /agent/view/forge/tools/0/row\nsettle\n"; // (the row is painted before it is clicked)
    go(&e, &format!("{}{OPEN_CLAUDE}{SUBMIT}{}{}{}{expand}{}{}", unlock_lines(), turn_done(0) + OPEN_ACTIVITY, paint_dump(&e, "p.json"), dump(&e, "a.json"), paint_dump(&e, "q.json"), dump(&e, "b.json")));
    let a = state(&e, "a.json");
    let t = tool_row(&a, "tu42");
    assert_eq!((t["source"].clone(), t["mark"].clone()), (json!("ferrum"), json!("vault")), "{t}");
    assert_eq!(t["texts"].as_array().map(Vec::len), Some(2), "the facts and the outcome only: {t}");
    let items = painted_items(&e, "p.json");
    let texts: Vec<&str> = in_band(&items, "text", rect(&t["row"])).iter().filter_map(|i| i["text"].as_str()).collect();
    assert!(!texts.iter().any(|x| x.contains("notes-zz") || x.starts_with('+') || x.starts_with('\u{2212}') || x.contains("Edit")), "nothing of the agent's on the collapsed row: {texts:?}");
    nothing_written_in_the_column(&a, &items);
    // expanded: Ferrum's fields, then the agent's report under its label
    let b = state(&e, "b.json");
    let t = tool_row(&b, "tu42");
    assert_eq!(t["expanded"], true, "{t}");
    let mut lines: Vec<String> = t["lines"].as_array().unwrap().iter().filter_map(|l| l.as_str().map(str::to_string)).collect();
    lines.extend(t["agentLines"].as_array().unwrap().iter().filter_map(|l| l.as_str().map(str::to_string))); // (the agent's block is dumped apart, after Ferrum's lines)
    assert_eq!(lines.first().map(String::as_str), Some("Recorded by Ferrum's vault service"), "{lines:?}");
    let label = lines.iter().position(|l| l == REPORTED).unwrap_or_else(|| panic!("no label: {lines:?}"));
    let theirs = lines.iter().position(|l| l.contains("notes-zz") || l.contains("zz-new")).unwrap_or_else(|| panic!("the agent's report is shown: {lines:?}"));
    assert!(label < theirs, "the agent's report only under its label: {lines:?}");
    assert!(lines[..label].iter().all(|l| !l.contains("zz-")), "Ferrum's fields hold nothing of the agent's: {lines:?}");
    nothing_written_in_the_column(&b, &painted_items(&e, "q.json"));
}

/// The agent shows a `tool_use` and a `tool_result` of `mcp__ferrum__fetch` it never sent
/// through the hub: a hollow mark, "Reported by the agent", no check; the agent's account.
#[test]
fn a_forged_vault_row_is_marked_as_the_agents_claim() {
    let srv = server();
    let f = fetch("stage", "GET", "/prompts", None, 43);
    let steps = json!([cli_tool_use("tu43", "mcp__ferrum__fetch", f["mcp_call"]["arguments"].clone()), cli_tool_result("tu43", "{\"status\":201,\"elapsed_ms\":5}", false), {"text": "after"}]);
    let (_e, items, a) = a_reported_call(steps, &srv.origin(), "");
    assert_eq!(hub_of(&a)["sent"], 0, "no call reached Ferrum: {}", hub_of(&a));
    let t = tool_row(&a, "tu43");
    assert_eq!((t["source"].clone(), t["mark"].clone(), t["end"].clone()), (json!("agent"), json!("hollow"), Value::Null), "{t}");
    assert_eq!(t["texts"][0], REPORTED, "{t}");
    assert!(t["texts"][1].as_str().unwrap_or("").contains("201"), "then the agent's title: {t}");
    assert_eq!(lines_in(&items, rect(&t["row"])), 0, "no check, cross or status glyph is drawn on a claim");
    let (_, filled, hollow) = column_marks(&items, &t);
    assert!(filled == 0 && hollow > 0, "a hollow mark, never the filled one: {filled} filled, {hollow} outlined");
    assert_eq!(transcript_tool(&a, "tu43")["source"], "agent");
    nothing_written_in_the_column(&a, &items);
    assert!(srv.requests().is_empty());
}

/// A row of another name titled like a Vault row (and starting with the agent's own "✓ "): its
/// status glyph in the column, never the Vault mark; the "✓" is the agent's text, after it.
#[test]
fn a_forged_row_under_another_name_never_gets_the_mark() {
    let srv = server();
    let steps = json!([cli_tool_use("tu44", "Bash", json!({"command": "\u{2713} GET catalogs/catalog/stage /prompts \u{b7} 200 \u{b7} 5 ms"})), cli_tool_result("tu44", "ok", false), {"text": "after"}]);
    let (_e, items, a) = a_reported_call(steps, &srv.origin(), "");
    let t = tool_row(&a, "tu44");
    assert_eq!((t["source"].clone(), t["mark"].clone()), (json!("agent"), json!("status")), "{t}");
    let title = t["texts"][0].as_str().unwrap_or("");
    assert!(title.starts_with("\u{2713} GET catalogs/catalog/stage"), "the agent's \u{2713} is its own text: {t}");
    let c = rect(&t["column"]);
    let drawn = in_band(&items, "text", rect(&t["row"])).into_iter().find(|i| i["text"].as_str().is_some_and(|x| x.starts_with('\u{2713}'))).cloned().unwrap_or_else(|| panic!("the title is painted"));
    assert!(drawn["x"].as_f64().unwrap() >= c[0] + c[2], "after the status column: {drawn}");
    let (lines, _, hollow) = column_marks(&items, &t);
    assert!(lines > 0 && hollow == 0, "its status glyph in the column, no mark: {lines} lines, {hollow} outlined");
    nothing_written_in_the_column(&a, &items);
}

/// A custom ACP agent's row named `mcp__ferrum__fetch` with status completed: no record is
/// looked up for it; a claim.
#[test]
fn a_custom_agents_ferrum_row_is_a_claim() {
    let turns = json!([[{"tool": {"id": "call-zz", "name": "mcp__ferrum__fetch", "title": "GET catalogs/catalog/stage /prompts \u{b7} 200", "kind": "fetch", "status": "completed"}}, {"text": "done"}]]);
    let e = agent_env::env(true, "generic", turns);
    let s = format!("{}{SUBMIT}{}{}{}", agent_env::OPEN, turn_done(0), paint_dump(&e, "p.json"), dump(&e, "a.json"));
    let (code, out) = run_vault_env(&e, &s, &[]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let t = tool_row(&a, "call-zz");
    assert_eq!((t["source"].clone(), t["mark"].clone()), (json!("agent"), json!("hollow")), "{t}");
    assert_eq!(t["texts"][0], REPORTED, "{t}");
    let items = painted_items(&e, "p.json");
    assert_eq!(lines_in(&items, rect(&t["row"])), 0, "no check on a claim");
    assert_eq!(transcript_tool(&a, "call-zz")["source"], "agent");
    assert_eq!(hub_of(&a)["records"], 0);
}

/// A read by rule with no `tool_use` of the CLI's: one row of Ferrum's own with the facts.
#[test]
fn a_call_with_no_row_gets_a_row_from_ferrum() {
    let srv = server();
    let (_e, items, a) = a_reported_call(json!([fetch("stage", "GET", "/prompts", None, 45), {"text": "after"}]), &srv.origin(), "");
    assert_eq!(srv.requests().len(), 1);
    let rows: Vec<Value> = tool_rows(&a).into_iter().filter(|t| t["kind"] == "vaultCall").collect();
    assert_eq!(rows.len(), 1, "{:?}", tool_rows(&a));
    let t = &rows[0];
    assert_eq!((t["source"].clone(), t["mark"].clone(), t["end"].clone()), (json!("ferrum"), json!("vault"), json!("check")), "{t}");
    assert_eq!(t["texts"][0], "GET catalogs/catalog/stage /prompts", "{t}");
    assert!(t["texts"][1].as_str().unwrap_or("").starts_with("\u{b7} 200 \u{b7} "), "{t}");
    assert_eq!(hub_of(&a)["recordRows"], 1, "{}", hub_of(&a));
    let (lines, filled, _) = column_marks(&items, t);
    assert!(lines == 0 && filled > 0, "the Vault mark: {lines} lines, {filled} filled");
    nothing_written_in_the_column(&a, &items);
}

/// A server error answered `ok` is never Ferrum's check.
#[test]
fn a_server_error_is_never_a_check() {
    let srv = server();
    let (_e, _items, a) = a_reported_call(json!([fetch_row("stage", "GET", "/status/500", None, 46, "tu46"), {"text": "after"}]), &srv.origin(), "");
    let t = tool_row(&a, "tu46");
    assert_eq!((t["source"].clone(), t["end"].clone()), (json!("ferrum"), json!("cross")), "{t}");
    assert!(t["texts"][1].as_str().unwrap_or("").starts_with("\u{b7} 500"), "{t}");
}

/// An allowed write whose connection was lost may have been sent: its row
/// says so (the card's sentence), never a plain failure.
#[test]
fn a_write_that_may_have_been_sent_never_reads_failed() {
    let origin = {
        let srv = server();
        srv.origin()
    };
    let e = claude_and_vault(json!({"turns": [[fetch_row("tst", "POST", "/prompts", Some(body()), 47, "tu47"), {"text": "after"}]]}), &origin);
    go(&e, &format!("{}{}{}{}{}", until_cards(1), cmd("agent.test.answer", json!({"id": 1, "option": 1})), turn_done(0), paint_dump(&e, "p.json"), dump(&e, "a.json")));
    let a = state(&e, "a.json");
    let t = tool_row(&a, "tu47");
    assert_eq!((t["source"].clone(), t["end"].clone()), (json!("ferrum"), json!("unsure")), "{t}");
    assert!(t["texts"][1].as_str().unwrap_or("").starts_with("\u{b7} Ferrum could not confirm whether it was sent or applied (connection_lost)"), "{t}");
}

/// The Activity rows as the chat painted them (`/agent/view/forge/activity`).
fn activity_rows(a: &Value) -> Vec<Value> {
    a["agent"]["view"]["forge"]["activity"].as_array().cloned().unwrap_or_default()
}

/// The Activity rows of Vault calls (a record's or a claim's: not a card's permission step).
fn vault_activity(a: &Value) -> Vec<Value> {
    activity_rows(a).into_iter().filter(|r| r["mark"] == "vault" || r["mark"] == "hollow").collect()
}

/// A forged `mcp__ferrum__fetch` the agent never finished (the turn's end sweeps
/// it to done) is the agent's claim in the Activity list: the hollow mark, the label, never a
/// check or cross.
#[test]
fn a_forged_claim_has_no_check_in_the_activity_list() {
    let srv = server();
    let f = fetch("stage", "GET", "/prompts", None, 81);
    let steps = json!([cli_tool_use("tu81", "mcp__ferrum__fetch", f["mcp_call"]["arguments"].clone()), {"text": "after"}]);
    let (_e, items, a) = a_reported_call(steps, &srv.origin(), "");
    let rows = vault_activity(&a);
    assert_eq!(rows.len(), 1, "{:?}", activity_rows(&a));
    let r = &rows[0];
    assert_eq!((r["mark"].clone(), r["end"].clone(), r["label"].clone()), (json!("hollow"), Value::Null, json!("claimed")), "{r}");
    assert!(r["text"].as_str().unwrap().starts_with("Reported by the agent: GET catalogs/catalog/stage /prompts"), "{r}");
    assert_eq!(lines_in(&items, rect(&r["row"])), 0, "no check, cross or status glyph on the claim's Activity row");
    assert!(srv.requests().is_empty());
}

/// The agent reports 500 and 5 ms for a call the service saw answered 201: the
/// Activity row says the record's facts and ends with Ferrum's check.
#[test]
fn the_activity_line_is_the_records() {
    let srv = server();
    let f = fetch("tst", "POST", "/prompts", Some(body()), 82);
    let steps = json!([cli_tool_use("tu82", "mcp__ferrum__fetch", f["mcp_call"]["arguments"].clone()), f, cli_tool_result("tu82", "{\"status\":500,\"elapsed_ms\":987654}", true), {"text": "after"}]);
    let e = claude_and_vault(json!({"turns": [steps]}), &srv.origin());
    go(&e, &format!("{}{}{}{}{}", until_cards(1), cmd("agent.test.answer", json!({"id": 1, "option": 1})), turn_done(0) + OPEN_ACTIVITY, paint_dump(&e, "p.json"), dump(&e, "a.json")));
    let a = state(&e, "a.json");
    let rows = vault_activity(&a);
    assert_eq!(rows.len(), 1, "{:?}", activity_rows(&a));
    let r = &rows[0];
    assert_eq!((r["mark"].clone(), r["end"].clone(), r["label"].clone()), (json!("vault"), json!("check"), json!("Ferrum's record")), "{r}");
    let t = r["text"].as_str().unwrap();
    assert!(t.starts_with("POST catalogs/catalog/tst /prompts \u{b7} 201 \u{b7} "), "{r}");
    assert!(!t.contains("500") && !t.contains("987654") && !t.contains("+0."), "nothing of the agent's: {r}");
}

/// The dead origin's write (allowed, the connection fails): (painted, state).
fn a_maybe_sent_write(tu: &str, id: u64) -> (agent_env::Env, Vec<Value>, Value) {
    let origin = {
        let srv = server();
        srv.origin()
    };
    let e = claude_and_vault(json!({"turns": [[fetch_row("tst", "POST", "/prompts", Some(body()), id, tu), {"text": "after"}]]}), &origin);
    go(&e, &format!("{}{}{}{}{}", until_cards(1), cmd("agent.test.answer", json!({"id": 1, "option": 1})), turn_done(0) + OPEN_ACTIVITY, paint_dump(&e, "p.json"), dump(&e, "a.json")));
    let (items, a) = (painted_items(&e, "p.json"), state(&e, "a.json"));
    (e, items, a)
}

/// A write that may have been sent is the warning in the Activity list, never the
/// red cross.
#[test]
fn a_maybe_sent_write_is_a_warning_in_the_activity_list() {
    let (_e, _items, a) = a_maybe_sent_write("tu83", 83);
    let rows = vault_activity(&a);
    assert_eq!(rows.len(), 1, "{:?}", activity_rows(&a));
    assert_eq!((rows[0]["mark"].clone(), rows[0]["end"].clone()), (json!("vault"), json!("unsure")), "{}", rows[0]);
    assert!(rows[0]["text"].as_str().unwrap().contains("Ferrum could not confirm whether it was sent or applied"), "{}", rows[0]);
}

/// The collapsed card of that write ends with the warning (drawn: one stroke and a
/// dot), chosen from the outcome, never the cross of a request not sent.
#[test]
fn the_card_of_a_maybe_sent_write_ends_with_the_warning() {
    let (_e, items, a) = a_maybe_sent_write("tu84", 84);
    let v = view_card(&a, 1);
    assert_eq!((v["collapsed"].clone(), v["mark"].clone()), (json!(true), json!("unsure")), "{v}");
    let r = rect(&v["rect"]);
    let mark = [r[0], r[1], 22.0, 32.0];
    let lines = items.iter().filter(|i| i["kind"] == "line" && overlaps([i["from"][0].as_f64().unwrap(), i["from"][1].as_f64().unwrap(), 0.1, 0.1], mark)).count();
    let dots = items.iter().filter(|i| i["kind"] == "rect" && overlaps(rect(&i["rect"]), mark) && rect(&i["rect"])[2] < 6.0).count();
    assert_eq!((lines, dots), (1, 1), "the warning (a stroke and a dot), not a cross (two strokes)");
}

/// A call with no tool row (a row of its own) has an Activity line from its record.
#[test]
fn a_call_with_no_row_has_an_activity_line() {
    let srv = server();
    let (_e, _items, a) = a_reported_call(json!([fetch("stage", "GET", "/prompts", None, 85), {"text": "after"}]), &srv.origin(), "");
    let rows = vault_activity(&a);
    assert_eq!(rows.len(), 1, "{:?}", activity_rows(&a));
    assert_eq!((rows[0]["mark"].clone(), rows[0]["end"].clone()), (json!("vault"), json!("check")), "{}", rows[0]);
    assert!(rows[0]["text"].as_str().unwrap().starts_with("GET catalogs/catalog/stage /prompts \u{b7} 200"), "{}", rows[0]);
}

/// The catch-up list and the Review replay say what the Activity list says: the
/// record's facts for a call with a record, "Reported by the agent" for a claim; never the
/// agent's account as fact.
#[test]
fn the_catch_up_and_the_replay_follow_the_record() {
    let srv = server();
    let read = fetch_row("stage", "GET", "/prompts", None, 86, "tu86");
    let f = fetch("stage", "GET", "/items", None, 87);
    // (the window loses the focus while the turn waits; everything after it happens "away")
    let steps = json!([{"sleep_ms": 900}, read, cli_tool_use("tu87", "mcp__ferrum__fetch", f["mcp_call"]["arguments"].clone()), cli_tool_result("tu87", "{\"status\":201,\"elapsed_ms\":9}", false), cli_tool_use("tu-read", "Read", json!({"file_path": "$ROOT/a.txt"})), cli_tool_result("tu-read", "a", false), {"text": "after"}]);
    let e = claude_and_vault(json!({"turns": [steps]}), &srv.origin());
    let mut s = format!("{}{OPEN_CLAUDE}{SUBMIT}blur\n{}wait 300\nfocus\nwait 100\nsettle\n{}scroll 1000 300 -100000\nsettle\nclick-at /agent/view/forge/catchupBanner\nsettle\n{}cmd agent.reviewLastTurn\nwait 100\n", unlock_lines(), turn_done(0), dump(&e, "b.json"), dump(&e, "c.json"));
    for k in 0..8 {
        s.push_str(&format!("cmd agent.replayTurn {{\"step\": {k}}}\nwait 50\n{}", dump(&e, &format!("r{k}.json"))));
    }
    go(&e, &s);
    let c = state(&e, "c.json");
    let lines: Vec<String> = c["agent"]["view"]["forge"]["catchup"].as_array().into_iter().flatten().filter_map(|l| l.as_str().map(str::to_string)).filter(|l| l.contains("catalogs")).collect();
    assert_eq!(lines.len(), 2, "{}", c["agent"]["view"]["forge"]);
    assert!(lines.iter().any(|l| l.starts_with("GET catalogs/catalog/stage /prompts \u{b7} 200") && l.ends_with("\u{2014} Ferrum's record")), "{lines:?}");
    assert!(lines.iter().any(|l| l.starts_with("Reported by the agent: GET catalogs/catalog/stage /items") && l.ends_with("\u{2014} claimed")), "{lines:?}");
    let steps: Vec<String> = (0..8).filter_map(|k| state(&e, &format!("r{k}.json"))["agent"]["review"]["lastAction"].as_str().map(str::to_string)).filter(|t| t.contains("catalogs")).collect();
    assert!(steps.iter().any(|t| t.contains(": GET catalogs/catalog/stage /prompts \u{b7} 200")), "{steps:?}");
    assert!(steps.iter().any(|t| t.contains(": Reported by the agent: GET catalogs/catalog/stage /items")), "{steps:?}");
    assert!(!steps.iter().any(|t| t.contains("Tool GET")), "never the agent's title as a step: {steps:?}");
}

/// About 7 MiB of the agent's text in 1 KiB words: more than the transcript keeps (4 MiB).
fn flood_text() -> Vec<Value> {
    let word = "z".repeat(1023);
    let mib = vec![word.as_str(); 1024].join(" ");
    (0..7).map(|_| json!({"text": mib})).collect()
}

/// The CLI shows the tool use, then text enough to push its row out of the
/// transcript, then makes the paired read: the call gets a row of its own when it comes.
#[test]
fn a_call_whose_row_left_the_transcript_gets_its_own_row() {
    let srv = server();
    let f = fetch("stage", "GET", "/prompts", None, 88);
    let mut steps = vec![cli_tool_use("tu88", "mcp__ferrum__fetch", f["mcp_call"]["arguments"].clone())];
    steps.extend(flood_text());
    steps.push(f);
    steps.push(json!({"text": "after"}));
    let (_e, _items, a) = a_reported_call(Value::Array(steps), &srv.origin(), "");
    assert_eq!(srv.requests().len(), 1);
    let rows: Vec<Value> = tool_rows(&a).into_iter().filter(|t| t["kind"] == "vaultCall").collect();
    assert_eq!(rows.len(), 1, "the call is shown: {:?}", tool_rows(&a));
    assert_eq!(rows[0]["texts"][0], "GET catalogs/catalog/stage /prompts", "{}", rows[0]);
    assert_eq!(hub_of(&a)["recordRows"], 1, "a row of its own when it came: {}", hub_of(&a));
}

/// A record whose row the transcript drops later stays shown (a row of its own at
/// the top of what the chat still holds).
#[test]
fn a_record_whose_row_leaves_the_transcript_stays_shown() {
    let srv = server();
    let mut steps = vec![fetch_row("stage", "GET", "/prompts", None, 89, "tu89")];
    steps.extend(flood_text());
    steps.push(json!({"text": "after"}));
    let e = claude_and_vault(json!({"turns": [Value::Array(steps)]}), &srv.origin());
    go(&e, &format!("{}{OPEN_CLAUDE}{SUBMIT}{}scroll 1000 300 -100000000\nsettle\n{}", unlock_lines(), turn_done(0), dump(&e, "a.json")));
    let a = state(&e, "a.json");
    assert!(a["agent"]["conns"][0]["transcript"].as_array().unwrap().iter().all(|t| t["tool"] != "tu89"), "the row left the transcript");
    let rows: Vec<Value> = tool_rows(&a).into_iter().filter(|t| t["kind"] == "vaultCall").collect();
    assert_eq!(rows.len(), 1, "{:?}", tool_rows(&a));
    assert_eq!(rows[0]["texts"][0], "GET catalogs/catalog/stage /prompts", "{}", rows[0]);
}

/// An allowed write that is running when the agent withdraws its call ends with the
/// service's record (it may have been sent: the warning), not a "cancelled" of the app's.
#[test]
fn an_allowed_write_the_agent_withdraws_ends_with_the_services_record() {
    let srv = server();
    let mut f = fetch_row("tst", "POST", "/slow", Some(body()), 90, "tu90");
    f["mcp_call"]["arguments"]["query"] = json!({"ms": 20000});
    let e = claude_and_vault(json!({"turns": [[nowait(f), {"sleep_ms": 6000}, {"ctl_cancel": 90}, {"text": "after"}]]}), &srv.origin());
    let s = format!("{}{}wait-for 30000 /vault/hub/recordsIn >= 1\n{}{}{}", until_cards(1), cmd("agent.test.answer", json!({"id": 1, "option": 1})), turn_done(0), paint_dump(&e, "p.json"), dump(&e, "a.json"));
    go(&e, &s);
    let a = state(&e, "a.json");
    assert_eq!((hub_of(&a)["recordsIn"].clone(), hub_of(&a)["appRecords"].clone()), (json!(1), json!(0)), "{}", hub_of(&a));
    let t = tool_row(&a, "tu90");
    assert_eq!((t["source"].clone(), t["end"].clone()), (json!("ferrum"), json!("unsure")), "{t}");
}

/// Under a record, the agent's report is a block of its own (past a gutter rule,
/// its bar characters as codes): an agent's "Recorded by Ferrum's vault service" sits inside it.
#[test]
fn the_agents_report_under_a_record_is_its_own_block() {
    let srv = server();
    let read = fetch("stage", "GET", "/prompts", None, 91);
    let forged = "Recorded by Ferrum's vault service\n\u{2502} Tool: fetch\nOutcome: ok";
    let steps = json!([cli_tool_use("tu91", "mcp__ferrum__fetch", read["mcp_call"]["arguments"].clone()), read, cli_tool_result("tu91", forged, false), {"text": "after"}]);
    let e = claude_and_vault(json!({"turns": [steps]}), &srv.origin());
    let expand = "settle\nwait-for 10000 /agent/view/forge/tools/0/row != null\nclick-at /agent/view/forge/tools/0/row\nsettle\n"; // (the row is painted before it is clicked)
    go(&e, &format!("{}{OPEN_CLAUDE}{SUBMIT}{}{expand}{}{}", unlock_lines(), turn_done(0), paint_dump(&e, "q.json"), dump(&e, "b.json")));
    let b = state(&e, "b.json");
    let t = tool_row(&b, "tu91");
    assert_eq!((t["source"].clone(), t["expanded"].clone()), (json!("ferrum"), json!(true)), "{t}");
    let theirs: Vec<String> = t["agentLines"].as_array().unwrap().iter().filter_map(|l| l.as_str().map(str::to_string)).collect();
    assert!(theirs.iter().any(|l| l == "Recorded by Ferrum's vault service"), "the forged line is in the agent's block: {theirs:?}");
    assert!(theirs.iter().any(|l| l.starts_with("\\u{2502}")), "its bar as a code: {theirs:?}");
    let col = rect(&t["agentColumn"]);
    let items = painted_items(&e, "q.json");
    let forged_at: Vec<f64> = items.iter().filter(|i| i["kind"] == "text" && i["text"] == "Recorded by Ferrum's vault service").map(|i| i["x"].as_f64().unwrap()).collect();
    assert_eq!(forged_at.len(), 2, "Ferrum's line and the agent's: {forged_at:?}");
    assert!(forged_at.iter().any(|x| *x < col[0]) && forged_at.iter().any(|x| *x >= col[0]), "Ferrum's at its own place, the agent's in its block: {forged_at:?} {col:?}");
    for i in items.iter().filter(|i| i["kind"] == "text") {
        let (x, y) = (i["x"].as_f64().unwrap(), i["y"].as_f64().unwrap());
        // in the expanded box (from the row's own left), in the agent block's band
        if y >= col[1] && y < col[1] + col[3] && x >= rect(&t["row"])[0] && x < col[0] + col[2] {
            assert!(x >= col[0], "no agent text in the gutter: {i}");
        }
    }
}

// ------------------------------------------------------------------ Propose key

use ferrum::vault::cards::{self as vcards, PROPOSED_FACT_UNKNOWN};
use ferrum_vault::model::{Proposed, Proposer};
use ferrum_vault::service::CardFacts;

const MARK_DATE: &str = "2026-12-07";

fn mark(agent: Proposer, used: bool) -> Proposed {
    Proposed { agent, on: MARK_DATE.into(), used }
}

/// The facts of a read card of `url` with the proposal mark `proposed`.
fn facts_of(url: &str, proposed: Option<Proposed>) -> CardFacts {
    CardFacts {
        call: 1,
        reference: "catalogs/catalog/tst".into(),
        template: "catalogs".into(),
        environment: "tst".into(),
        method: "GET".into(),
        url: url.into(),
        agent_headers: Vec::new(),
        dropped: Vec::new(),
        body: None,
        body_sha256: String::new(),
        body_bytes: 0,
        write: false,
        deletes: false,
        protected: false,
        treated_as_read: false,
        auth_fact: "Ferrum adds the Basic credentials of catalogs/catalog/tst".into(),
        proposed,
        reason: None,
        added_after_grant: false,
        single_environment: false,
        offer_reads_grant: true,
        path_rule: None,
        allow_path: None,
        budget: None,
    }
}

fn warning(host: &str, agent: &str) -> String {
    format!("Your key goes to {host}. Proposed by {agent} on {MARK_DATE}; Ferrum has not recorded a use of this key yet.") // true also when a request was sent but its mark could not be written
}

/// Claude Code playing `script`, a vault with `catalogs` (as [`claude_and_vault`]) set up from
/// a proposal of `agent`, not used yet.
fn claude_and_proposed_vault(mut script: Value, origin: &str) -> agent_env::Env {
    script["unique_rids"] = json!(true);
    let e = env_claude(script);
    let (pk, sk) = canary(1);
    let k: &[(&str, &str)] = &[("public_key", &pk), ("secret_key", &sk)];
    let keys: Vec<(&str, &[(&str, &str)])> = ["catalogs/catalog/stage", "catalogs/catalog/tst", "catalogs/catalog/prod"].iter().map(|r| (*r, k)).collect();
    let mut t = catalogs(origin);
    t.proposed = Some(mark(Proposer::ClaudeCode, false));
    seed_vault(&e.cfg, &[t], &keys, &[(&folder(&e), "catalogs")]);
    e
}

/// The host of a fake server's origin (`127.0.0.1:<port>`).
fn host_of_origin(origin: &str) -> String {
    origin.trim_start_matches("http://").to_string()
}

/// A vault service of this test (no app) on a fresh directory: a template whose host is a
/// placeholder (`{h}`, an instance's variable), set up from a proposal, on for "/w". The card
/// of a read of it, as the service gives it.
fn card_of_a_placeholder_host(port: u16) -> CardFacts {
    use ferrum_vault::engine::SystemClock;
    use ferrum_vault::keystore::MemoryKeyStore;
    use ferrum_vault::model::{Instance, Reference};
    use ferrum_vault::secret::SecretValue;
    use ferrum_vault::service::{ChatMode, Command, Event, HubCall, HubReply, HubWindow, Outcome, Service, ServiceConfig};
    use ferrum_vault::vault_file::KdfParams;
    use std::sync::Arc;
    use std::time::Duration;
    let d = tempfile::tempdir().unwrap();
    let config = ServiceConfig { config_dir: d.path().to_path_buf(), keystore: Arc::new(MemoryKeyStore::unavailable("no keyring in the tests")), clock: Arc::new(SystemClock::new()), wall: Arc::new(std::time::SystemTime::now), protection_switch: false, kdf: KdfParams { m_kib: 64, t: 1, p: 1 }, os_roots: false, version: "test".into(), user_key: None }; // (merge of main: the passphrase lane's ServiceConfig members wall and protection_switch, no switch here)
    let (s, rx) = Service::start(config, Arc::new(|| {}));
    let run = |c: Command| -> Outcome {
        let id = s.send(c);
        loop {
            match rx.recv_timeout(Duration::from_secs(60)).expect("no event within 60 s") {
                Event::Finished { id: got, result } if got == id => return result.unwrap_or_else(|f| panic!("{}", f.message)),
                _ => {}
            }
        }
    };
    run(Command::Load);
    run(Command::SetPassphrase { new: SecretValue::from_str_copy(PASS) });
    let mut t = catalogs(&format!("http://{{h}}:{port}"));
    t.vars = vec!["h".into()];
    t.proposed = Some(mark(Proposer::Codex, false));
    run(Command::SaveTemplate { based_on: None, template: t, ca_seen: None, seen: None, replaces: None });
    let r = Reference::parse("catalogs/catalog/tst").unwrap();
    let mut i = Instance::new(&r);
    i.vars.insert("h".into(), "127.0.0.1".into());
    let (pk, sk) = canary(1);
    let secrets = vec![("public_key".to_string(), SecretValue::from_str_copy(&pk)), ("secret_key".to_string(), SecretValue::from_str_copy(&sk))];
    run(Command::SaveInstance { based_on: None, instance: i, secrets, keep_previous: false, seen: None, test_first: false });
    run(Command::SetFolder { folder: "/w".into(), template: "catalogs".into(), seen: None, on: true });
    let tool = match ferrum_vault::hub::route(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "fetch", "arguments": {"connection": "catalogs/catalog/tst", "method": "GET", "path": "/prompts"}}})) {
        ferrum_vault::hub::Route::Call { call, .. } => call,
        other => panic!("not a call: {other:?}"),
    };
    let call = HubCall { chat: "chat-1".into(), who: "Codex".into(), turn: 1, folder: Some("/w".into()), window: HubWindow::Editor, mode: ChatMode::Asking, tool };
    match run(Command::HubCall(Box::new(call))) {
        Outcome::Hub(HubReply::NeedsCard(c)) => *c,
        other => panic!("expected a card: {other:?}"),
    }
}

/// Every card of a key set up from a proposal
/// and not used yet says where the key goes (the host of the card's own URL, whole, with its
/// port) and who proposed it when; a write and a read alike, painted above the buttons.
#[test]
fn every_card_of_an_unused_proposed_key_names_the_host_and_the_proposer() {
    for (agent, label) in [(Proposer::ClaudeCode, "Claude Code"), (Proposer::Codex, "Codex")] {
        let c = vcards::card_of(&facts_of("https://exampleapp-stage-web-api.central.cloudapp.azure.com:8443/public/v1/runs?limit=5", Some(mark(agent, false))), "Claude Code", "1");
        let want = warning("exampleapp-stage-web-api.central.cloudapp.azure.com:8443", label);
        assert_eq!(c.facts.iter().filter(|f| **f == want).count(), 1, "{:?}", c.facts);
        assert_eq!(vcards::fact_place(&want), vcards::FactPlace::Proposed);
        // a write's card too
        let mut w = facts_of("https://exampleapp-stage-web-api.central.cloudapp.azure.com:8443/public/v1/runs", Some(mark(agent, false)));
        (w.method, w.write, w.offer_reads_grant) = ("POST".into(), true, false);
        assert!(vcards::card_of(&w, "Claude Code", "1").facts.contains(&want));
    }
    // the host the request goes to, not the template's text: a placeholder host
    let srv = server();
    let port: u16 = srv.origin().rsplit(':').next().unwrap().parse().unwrap();
    let f = card_of_a_placeholder_host(port);
    assert!(f.url.starts_with(&format!("http://127.0.0.1:{port}/")), "{}", f.url);
    let c = vcards::card_of(&f, "Codex", "1");
    assert!(c.facts.contains(&warning(&format!("127.0.0.1:{port}"), "Codex")), "{:?}", c.facts);
    assert!(!c.facts.iter().any(|x| x.contains("{h}")), "{:?}", c.facts);
    assert!(srv.requests().is_empty());
    // painted: a write card and a read card, each with the line, the host whole on its own row
    let e = claude_and_proposed_vault(json!({"turns": [[nowait(fetch("tst", "POST", "/prompts", Some(body()), 41)), fetch("tst", "GET", "/prompts", None, 42)]]}), &srv.origin());
    let s = format!(
        "{}{}settle\n{}{}settle\n{}{}{}{}",
        until_cards(2),
        cmd("agent.showPermission", json!({"id": 1})),
        paint_dump(&e, "p1.json"),
        cmd("agent.showPermission", json!({"id": 2})),
        paint_dump(&e, "p2.json"),
        dump(&e, "c.json"),
        cmd("workbench.action.chat.cancel", json!({})),
        turn_done(0)
    );
    go(&e, &s);
    let host = host_of_origin(&srv.origin());
    let want = warning(&host, "Claude Code");
    for p in ["p1.json", "p2.json"] {
        let texts = painted_texts(&e, p);
        assert!(texts.iter().any(|t| t == "Your key goes to"), "{p}: {texts:?}");
        assert!(texts.contains(&host), "{p}: the host whole on its row: {texts:?}");
        // (its rows wrapped by width: joined again)
        assert!(texts.join(" ").contains("Proposed by Claude Code on 2026-12-07; Ferrum has not recorded a use of this key yet."), "{p}: {texts:?}");
    }
    let c = state(&e, "c.json");
    let v = view_card(&c, 2);
    assert!(v["facts"].as_array().unwrap().iter().any(|f| *f == want), "{v}");
    assert!(srv.requests().is_empty(), "nothing is sent before the click");
}

/// Once one request of the key was sent
/// (Allow Once), the next card has the plain fact and no warning.
#[test]
fn after_the_first_sent_request_the_card_has_the_plain_fact() {
    let fact = format!("Set up from Claude Code's proposal on {MARK_DATE}");
    let c = vcards::card_of(&facts_of("https://api.example.com/v1", Some(mark(Proposer::ClaudeCode, true))), "Claude Code", "1");
    assert!(c.facts.contains(&fact), "{:?}", c.facts);
    assert!(!c.facts.iter().any(|f| f.starts_with("Your key goes to")), "{:?}", c.facts);
    assert_eq!(vcards::fact_place(&fact), vcards::FactPlace::Facts);
    let srv = server();
    let e = claude_and_proposed_vault(json!({"turns": [[fetch("tst", "GET", "/prompts", None, 41), fetch("tst", "GET", "/other", None, 42)]]}), &srv.origin());
    let s = format!(
        "{}{}settle\n{}{}wait-for 20000 /agent/cards >= 2\n{}settle\n{}{}{}{}",
        until_cards(1),
        cmd("agent.showPermission", json!({"id": 1})),
        dump(&e, "a.json"),
        cmd("agent.test.answer", json!({"id": 1, "option": 1})),
        cmd("agent.showPermission", json!({"id": 2})),
        paint_dump(&e, "p.json"),
        dump(&e, "b.json"),
        cmd("agent.denyPermission", json!({"id": 2})),
        turn_done(0)
    );
    go(&e, &s);
    assert_eq!(srv.requests().len(), 1, "the first read was sent");
    assert_eq!(answer_to(&e, 41).0["status"], 200);
    let first = view_card(&state(&e, "a.json"), 1)["facts"].to_string();
    assert!(first.contains("Ferrum has not recorded a use of this key yet"), "{first}");
    let b = state(&e, "b.json");
    let v = view_card(&b, 2);
    let facts = v["facts"].to_string();
    assert!(facts.contains(&fact), "{v}");
    assert!(!facts.contains("Your key goes to"), "{v}");
    assert!(!painted_texts(&e, "p.json").iter().any(|t| t.contains("Your key goes to") || t.contains("not used this key") || t.contains("not recorded a use")), "no warning painted");
}

/// A mark Ferrum does not know (an agent of another
/// kind, a date that is not `YYYY-MM-DD`: a file edited outside) shows "an agent", never its
/// text, before and after the key was used.
#[test]
fn a_mark_with_an_unknown_agent_or_a_bad_date_shows_none_of_its_text_on_a_card() {
    let url = "https://api.example.com/v1";
    let marks = [json!({"agent": "pirate-agent", "on": MARK_DATE}), json!({"agent": "claude-code", "on": "Tuesday-pirate"}), json!({"agent": "codex", "on": "2026-12-07T00:00"}), json!({"agent": "pirate-agent", "on": "pirate"})];
    for m in marks {
        for used in [false, true] {
            let mut m = m.clone();
            m["used"] = json!(used);
            let p: Proposed = serde_json::from_value(m.clone()).unwrap();
            let c = vcards::card_of(&facts_of(url, Some(p)), "Claude Code", "1");
            let want = if used { PROPOSED_FACT_UNKNOWN.to_string() } else { "Your key goes to api.example.com. Proposed by an agent; Ferrum has not recorded a use of this key yet.".to_string() };
            assert!(c.facts.contains(&want), "{m}: {:?}", c.facts);
            let all = format!("{:?}", c.facts);
            for needle in ["pirate", "Tuesday", "T00", "Claude Code", "Codex", MARK_DATE] {
                assert!(!all.contains(needle), "{m}: {needle} in {all}");
            }
        }
    }
}

/// A key the user added himself (no mark) has neither the warning nor the
/// fact, in its facts or painted.
#[test]
fn a_key_the_user_added_himself_has_no_such_line() {
    let c = vcards::card_of(&facts_of("https://api.example.com/v1", None), "Claude Code", "1");
    assert!(!c.facts.iter().any(|f| f.starts_with("Your key goes to") || f.starts_with("Set up from")), "{:?}", c.facts);
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "GET", "/prompts", None, 41)]]}), &srv.origin());
    go(&e, &format!("{}{}settle\n{}{}{}{}", until_cards(1), cmd("agent.showPermission", json!({"id": 1})), paint_dump(&e, "p.json"), dump(&e, "c.json"), cmd("agent.denyPermission", json!({"id": 1})), turn_done(0)));
    let texts = painted_texts(&e, "p.json");
    assert!(texts.iter().any(|t| t.contains("Ferrum adds the Basic credentials")), "the card was painted: {texts:?}");
    assert!(!texts.iter().any(|t| t.contains("Your key goes to") || t.contains("proposal") || t.contains("not used this key") || t.contains("not recorded a use")), "{texts:?}");
    let v = view_card(&state(&e, "c.json"), 1);
    assert!(!v["facts"].to_string().contains("proposal"), "{v}");
}

/// The warning is true in every state it is shown in. The mark stays
/// unused when a request was allowed and answered but its mark could not be written (the files
/// changed, a write failed), and the app cannot tell that state from a key never used: so the
/// line says what Ferrum knows (no use recorded), never that the key was not used.
#[test]
fn the_warning_never_says_the_key_was_not_used() {
    for agent in [Proposer::ClaudeCode, Proposer::Codex, Proposer::Other] {
        let c = vcards::card_of(&facts_of("https://api.example.com/v1", Some(mark(agent, false))), "Claude Code", "1");
        let line = c.facts.iter().find(|f| f.starts_with("Your key goes to api.example.com. ")).unwrap_or_else(|| panic!("{:?}", c.facts));
        assert!(line.ends_with("; Ferrum has not recorded a use of this key yet."), "{line}");
        for claim in ["not used", "never used", "before", "first use"] {
            assert!(!line.contains(claim), "{claim:?} in {line}");
        }
    }
    for k in [vcards::PROPOSED_FIRST, vcards::PROPOSED_FIRST_UNKNOWN] {
        assert!(!k.contains("not used") && k.ends_with("; Ferrum has not recorded a use of this key yet."), "{k}");
    }
}

/// A waiting connection card scrolled so that its Allow Once lies under the chat's input: what the
/// conversation registers is clipped to the conversation, so a click at the
/// input's place reaches the input and allows nothing.
#[test]
fn a_cards_allow_under_the_chat_input_takes_no_click() {
    let srv = server();
    let long: String = (0..60).map(|i| format!("line {i} of the answer\n\n")).collect();
    let script = json!({"turns": [[{"text": long}, fetch("tst", "GET", "/prompts", None, 41)]]});
    let rect = |v: &Value| v.as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect::<Vec<_>>();
    // where Allow Once and the input are when the card is in view
    let e = claude_and_vault(script.clone(), &srv.origin());
    go(&e, &format!("{}{PAST_GUARD}settle\n{}{}{}", until_cards(1), dump(&e, "a.json"), cmd("agent.denyPermission", json!({"id": 1})), turn_done(0)));
    let a = state(&e, "a.json");
    let allow = rect(&option(&view_card(&a, 1), "Allow Once")["rect"]);
    let text = rect(&a["agent"]["view"]["forge"]["composer"]["textRect"]);
    let d = ((text[1] + text[3] / 2.0) - (allow[1] + allow[3] / 2.0)).round();
    assert!(d > 0.0, "the card is above the input: {d}");
    let (x, y) = (allow[0] + 10.0, text[1] + text[3] / 2.0);
    let e = claude_and_vault(script, &srv.origin());
    let s = format!("{}{PAST_GUARD}settle\nscroll 1000 300 -{d}\nsettle\n{PAST_GUARD}settle\n{}click {x} {y}\nsettle\n{PAST_GUARD}settle\n{}{}{}", until_cards(1), dump(&e, "b.json"), dump(&e, "c.json"), cmd("agent.denyPermission", json!({"id": 1})), turn_done(0));
    go(&e, &s);
    let b = state(&e, "b.json");
    let moved = rect(&option(&view_card(&b, 1), "Allow Once")["rect"]);
    assert!(moved[1] <= y && moved[1] + moved[3] >= y, "Allow Once is painted under the input's place: {moved:?} at {y}");
    let tr = rect(&b["agent"]["view"]["transcriptRect"]);
    for a in b["agent"]["view"]["acts"].as_array().unwrap().iter().filter(|a| a["act"].as_str().unwrap().starts_with("Card(")) {
        let r = rect(&a["rect"]);
        assert!(r[1] >= tr[1] - 0.5 && r[1] + r[3] <= tr[1] + tr[3] + 0.5, "{} lies outside the conversation {tr:?}", a);
    }
    let c = state(&e, "c.json");
    assert!(card(&c, 0)["answer"].is_null(), "the click allowed: {}", card(&c, 0));
    assert_eq!(c["agent"]["view"]["forge"]["composer"]["inputFocused"], true, "the click reached the input");
    assert!(srv.requests().is_empty(), "a request was sent");
}
