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
const NEW_CHAT: &str = "cmd workbench.action.chat.newChat\n";
/// The input guard passed (the virtual clock).
const PAST_GUARD: &str = "wait 100\nadvance 500\n";

/// What a call that was not approved is answered (`vault::hub::NO_CARDS`).
const NOT_APPROVED: &str = "the user did not approve this request in Ferrum; nothing was sent";
const FOUR_WAITING: &str = "four requests are already waiting for you";
const STOPPED: &str = "the agent stopped waiting for the user's answer; nothing was sent";
const GRANT: &str = "Always Allow Reads of catalogs tst in This Folder (Every Project)";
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
fn answer_to(e: &agent_env::Env, id: u64) -> (Value, bool) {
    tool_answer(e, &json!(id)).unwrap_or_else(|| panic!("no tool answer to {id}: {:?}", claude_log(e).iter().rev().take(8).collect::<Vec<_>>()))
}

fn error_of(e: &agent_env::Env, id: u64) -> (String, String) {
    let (v, err) = answer_to(e, id);
    assert!(err, "call {id} was not refused: {v}");
    (v["error"]["code"].as_str().unwrap_or("?").to_string(), v["error"]["message"].as_str().unwrap_or("?").to_string())
}

/// Run `s` (the test switch on) and expect a clean exit.
fn go(e: &agent_env::Env, s: &str) -> String {
    let (code, out) = run_vault(e, s);
    assert_eq!(code, 0, "{out}");
    out
}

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
    assert_eq!(card(&a, 0)["answer"], "Deny");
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
    assert_eq!(card(&a, 0)["answer"], "Deny", "Enter answered the focused default");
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
    assert_eq!(card(&state(&e, "a.json"), 0)["answer"], "Allow Once");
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
    assert_eq!(card(&state(&e, "a.json"), 0)["answer"], "Allow Once");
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
    go(&e, &format!("{}advance 1800001\n{}{}{}", until_cards(1), cmd("agent.test.answer", json!({"id": 1, "option": 1})), turn_done(0), dump(&e, "a.json")));
    assert!(srv.requests().is_empty(), "nothing is sent after the agent gave up");
    assert_eq!(error_of(&e, 41), ("cancelled".into(), STOPPED.into()));
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "The agent stopped waiting");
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

#[test]
fn an_answer_just_inside_the_timeout_is_sent() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[fetch("tst", "POST", "/prompts", Some(body()), 41)]]}), &srv.origin());
    go(&e, &format!("{}advance 1800000\n{}{}", until_cards(1), cmd("agent.test.answer", json!({"id": 1, "option": 1})), turn_done(0)));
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
    assert_eq!(card(&state(&e, "a.json"), 0)["answer"], "Deny");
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
    let mut env = vec![OVERRIDE];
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

