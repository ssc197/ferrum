//! Approvals by chat mode (Auto approves nothing,
//! Plan refuses writes), superseding by the request id, the card's signature, Stop, the
//! 200-call card, four cards per chat, two chats, a lock while cards wait. The real `ferrum`
//! in scripted headless mode with the fake `claude`; every HTTP peer is
//! `ferrum_vault::fake_http::FakeServer` on `127.0.0.1`.
#![cfg(unix)]

#[path = "agent_env/mod.rs"]
mod agent_env;
#[path = "agent_vault_env/mod.rs"]
mod agent_vault_env;

use agent_env::{dump, state, turn_done};
use agent_vault_env::*;
use ferrum_vault::fake_http::{FakeServer, Script};
use serde_json::{Value, json};

const NEW_CHAT: &str = "cmd workbench.action.chat.newChat {\"agent\": \"claude-code\"}\n"; // Names the agent it gets
const STOP: &str = "cmd workbench.action.chat.cancel\n";
/// The input guard passed (the virtual clock).
const PAST_GUARD: &str = "wait 100\nadvance 500\n";
/// The one-time Auto confirmation, accepted by a deliberate move after its guard.
const ACCEPT_AUTO: &str = "wait-for 15000 /modal != null\nadvance 500\nkey tab\nkey enter\nwait-for 15000 /modal == null\n";

/// What a call that was not approved is answered (`vault::hub::NO_CARDS`).
const NOT_APPROVED: &str = "the user did not approve this request in Ferrum; nothing was sent";
/// The fifth card of a chat.
const FOUR_WAITING: &str = "four requests are already waiting for you";
/// A waiting card's call when the user pressed Stop (`vault::hub::STOPPED_BY_USER`).
const STOPPED_BY_USER: &str = "the user stopped this chat in Ferrum; nothing was sent";
/// The 201st call's answer after Stop on the limit card (`vault::hub::LIMIT_STOPPED`).
const LIMIT_STOPPED: &str = "the user stopped this chat at the limit of requests for one turn; nothing was sent";
/// A write that was being sent when its call ended in Ferrum (`vault::hub::MAY_HAVE_BEEN_SENT`).
const MAY_HAVE_BEEN_SENT: &str = "the call ended in Ferrum while its request was being sent; it may have been applied, so check before sending it again";
const VAULT_STILL_ASKS: &str = " Vault still asks before every change.";

fn submit(text: &str) -> String {
    format!("cmd workbench.action.chat.submit {{\"text\": \"{text}\"}}\n")
}

fn body(n: u64) -> Value {
    json!({"name": "a", "n": n})
}

fn fetch(env: &str, method: &str, path: &str, body: Option<Value>, id: u64) -> Value {
    let mut a = json!({"connection": format!("catalogs/catalog/{env}"), "method": method, "path": path});
    if let Some(b) = body {
        a["body"] = b;
    }
    json!({"mcp_call": {"name": "fetch", "arguments": a}, "id": id})
}

fn post(n: u64, id: u64) -> Value {
    fetch("tst", "POST", "/prompts", Some(body(n)), id)
}

/// The step sent without waiting for its answer.
fn nowait(mut v: Value) -> Value {
    v["nowait"] = json!(true);
    v["quiet"] = json!(true);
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

/// Claude Code playing `script`, a vault with `catalogs` (catalog's stage, tst and prod with
/// key pair 1) on for the folder and for `more` folders.
fn claude_and_vault_in(mut script: Value, origin: &str, more: &[String]) -> agent_env::Env {
    script["unique_rids"] = json!(true);
    let e = env_claude(script);
    let (pk, sk) = canary(1);
    let k: &[(&str, &str)] = &[("public_key", &pk), ("secret_key", &sk)];
    let keys: Vec<(&str, &[(&str, &str)])> = ["catalogs/catalog/stage", "catalogs/catalog/tst", "catalogs/catalog/prod"].iter().map(|r| (*r, k)).collect();
    let mut on = vec![(folder(&e), "catalogs")];
    on.extend(more.iter().map(|f| (f.clone(), "catalogs")));
    let on: Vec<(&str, &str)> = on.iter().map(|(f, t)| (f.as_str(), *t)).collect();
    seed_vault(&e.cfg, &[catalogs(origin)], &keys, &on);
    e
}

fn claude_and_vault(script: Value, origin: &str) -> agent_env::Env {
    claude_and_vault_in(script, origin, &[])
}

/// Unlock, open the chat, send one message, wait until `n` cards wait.
fn until_cards(n: usize) -> String {
    format!("{}{OPEN_CLAUDE}{}wait-for 20000 /vault/hub/waiting == {n}\nwait-for 20000 /agent/cards >= {n}\nsettle\n", unlock_lines(), submit("go"))
}

fn hub_of(a: &Value) -> &Value {
    &a["vault"]["hub"]
}

fn card(a: &Value, i: usize) -> &Value {
    &a["agent"]["cards"][i]
}

/// The dumped card whose prompt id is `id`.
fn card_id(a: &Value, id: u64) -> Value {
    a["agent"]["cards"].as_array().into_iter().flatten().find(|c| c["id"] == id).cloned().unwrap_or(Value::Null)
}

/// The painted card `id` as the chat view reports it (`/agent/view/cards`).
fn view_card(a: &Value, id: u64) -> Value {
    a["agent"]["view"]["cards"].as_array().into_iter().flatten().find(|c| c["id"] == id).cloned().unwrap_or(Value::Null)
}

fn cmd(id: &str, args: Value) -> String {
    format!("cmd {id} {args}\n")
}

/// `agent.test.answer` of card `id` with option `option` (the signature of the card shown).
fn answer(id: u64, option: u64) -> String {
    cmd("agent.test.answer", json!({"id": id, "option": option}))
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

/// Run `s` (the hub verified) and expect a clean exit.
fn go(e: &agent_env::Env, s: &str) -> String {
    let (code, out) = run_vault(e, s);
    assert_eq!(code, 0, "{out}");
    out
}

/// `chooseMode` `mode` and wait until the chat is in it (Auto through its confirmation).
fn choose(mode: &str) -> String {
    let confirm = if mode == "auto" { ACCEPT_AUTO } else { "" };
    format!("{}{confirm}wait-for 15000 /agent/conns/0/mode == \"{mode}\"\n", cmd("agent.test.chooseMode", json!({"mode": mode})))
}

fn bodies(srv: &FakeServer) -> Vec<Value> {
    srv.requests().iter().map(|r| serde_json::from_slice(&r.body).unwrap_or(Value::Null)).collect()
}

// ------------------------------------------------------------------ the mode table

/// The table, in each of Claude Code's modes (`agent.test.chooseMode`): a GET of
/// `stage` (reads allowed by rule) runs; a GET of `tst` waits on a card; a POST of `tst`
/// waits on a card in Manual, Auto-edit and Auto, and is refused `read_only_mode` in Plan with
/// no card.
#[test]
fn every_claude_mode_follows_the_table() {
    let srv = server();
    let modes = ["default", "acceptEdits", "auto", "plan"];
    let mut by = serde_json::Map::new();
    for (k, _) in modes.iter().enumerate() {
        let b = 100 * (k as u64 + 1);
        by.insert(
            format!("m{k}"),
            json!([
                fetch("stage", "GET", "/prompts", None, b),
                nowait(fetch("tst", "GET", "/prompts", None, b + 1)),
                nowait(post(b, b + 2)),
                {"wait_interrupt": []}
            ]),
        );
    }
    let e = claude_and_vault(json!({ "by_text": by, "turns": [[{"text": "ready"}]] }), &srv.origin());
    let mut s = format!("{}{OPEN_CLAUDE}{}{}", unlock_lines(), submit("hello"), turn_done(0));
    let mut sent = 0;
    for (k, mode) in modes.iter().enumerate() {
        let waiting = if *mode == "plan" { 1 } else { 2 };
        sent += 3;
        s.push_str(&choose(mode));
        s.push_str(&submit(&format!("m{k}")));
        s.push_str(&format!("wait-for 20000 /vault/hub/sent == {sent}\nwait-for 20000 /vault/hub/waiting == {waiting}\nwait 500\nsettle\n"));
        s.push_str(&dump(&e, &format!("{mode}.json")));
        s.push_str(STOP);
        s.push_str(&turn_done(k + 1));
    }
    go(&e, &s);
    let mut cards_before = 0;
    for (k, mode) in modes.iter().enumerate() {
        let b = 100 * (k as u64 + 1);
        let a = state(&e, &format!("{mode}.json"));
        assert_eq!(a["agent"]["conns"][0]["mode"], *mode);
        let (v, err) = answer_to(&e, b);
        assert!(!err && v["status"] == 200, "{mode}: the stage read ran: {v}");
        let cards: Vec<Value> = a["agent"]["cards"].as_array().unwrap()[cards_before..].to_vec();
        let pending: Vec<&Value> = cards.iter().filter(|c| c["answer"].is_null()).collect();
        let methods: Vec<String> = pending.iter().map(|c| format!("{} {}", c["connection"]["method"].as_str().unwrap(), c["connection"]["reference"].as_str().unwrap())).collect();
        if *mode == "plan" {
            assert_eq!(methods, vec!["GET catalogs/catalog/tst".to_string()], "{mode}");
            assert_eq!(error_of(&e, b + 2), ("read_only_mode".into(), "the chat is in a mode that changes nothing".into()), "{mode}");
        } else {
            assert_eq!(methods, vec!["GET catalogs/catalog/tst".to_string(), "POST catalogs/catalog/tst".to_string()], "{mode}");
        }
        cards_before += cards.len();
    }
    let got = srv.requests();
    assert_eq!(got.len(), 4, "only the four stage reads were sent");
    assert!(got.iter().all(|r| r.method == "GET" && r.target.starts_with("/p/catalog/stage/")), "{:?}", got.iter().map(|r| r.target.clone()).collect::<Vec<_>>());
}

/// Auto approves nothing: a write waits on its card however long, Deny sends nothing, and only
/// the user's deliberate allow sends exactly the request it showed.
#[test]
fn auto_never_sends_a_write_without_the_click() {
    let srv = server();
    let e = claude_and_vault(json!({"by_text": {"go": [post(1, 41), post(2, 42), {"text": "after"}]}, "turns": [[{"text": "ready"}]]}), &srv.origin());
    let s = format!(
        "{}{OPEN_CLAUDE}{}{}{}{}wait-for 20000 /vault/hub/waiting == 1\nwait 3000\nsettle\n{}{}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 2\nsettle\n{}{}{PAST_GUARD}key right\nkey enter\n{}{}",
        unlock_lines(),
        submit("hello"),
        turn_done(0),
        choose("auto"),
        submit("go"),
        dump(&e, "b.json"),
        cmd("agent.denyPermission", json!({"id": 1})),
        dump(&e, "c.json"),
        cmd("agent.showPermission", json!({"id": 2})),
        turn_done(1),
        dump(&e, "a.json")
    );
    go(&e, &s);
    let b = state(&e, "b.json");
    assert_eq!(b["agent"]["conns"][0]["mode"], "auto");
    assert!(card(&b, 0)["answer"].is_null(), "the card still waits after 3 s: {}", card(&b, 0));
    assert_eq!((hub_of(&b)["waiting"].clone(), hub_of(&b)["decides"].clone()), (json!(1), json!(0)), "{}", hub_of(&b));
    assert_eq!(hub_of(&state(&e, "c.json"))["decides"], 1, "the Deny");
    assert_eq!(error_of(&e, 41), ("denied".into(), NOT_APPROVED.into()));
    assert_eq!(bodies(&srv), vec![body(2)], "exactly the allowed request");
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 1)["answer"], "Allowed once and sent");
}

/// The reads grant is per folder (another folder's read of the same environment still asks)
/// and never offered nor kept for a protected environment.
#[test]
fn the_reads_grant_is_per_folder_and_never_protected() {
    let srv = server();
    let script = json!({"by_text": {
        "a": [fetch("tst", "GET", "/prompts", None, 41), fetch("tst", "GET", "/prompts", None, 42), nowait(fetch("prod", "GET", "/prompts", None, 43)), {"wait_interrupt": []}],
        "b": [nowait(fetch("tst", "GET", "/prompts", None, 51)), {"wait_interrupt": []}]
    }});
    // a second trusted folder beside the test's (canonical), with the same template on
    let e = {
        let mut s = script.clone();
        s["unique_rids"] = json!(true);
        let e = env_claude(s);
        let ws2 = e.root.join("ws2");
        std::fs::create_dir_all(&ws2).unwrap();
        agent_env::record_trust(&e, &ws2, true);
        let (pk, sk) = canary(1);
        let k: &[(&str, &str)] = &[("public_key", &pk), ("secret_key", &sk)];
        let keys: Vec<(&str, &[(&str, &str)])> = ["catalogs/catalog/stage", "catalogs/catalog/tst", "catalogs/catalog/prod"].iter().map(|r| (*r, k)).collect();
        let w2 = ws2.to_string_lossy().into_owned();
        seed_vault(&e.cfg, &[catalogs(&srv.origin())], &keys, &[(&folder(&e), "catalogs"), (&w2, "catalogs")]);
        e
    };
    // this folder: the grant, then the next read runs; a protected read asks, with no grant
    let s = format!(
        "{}{OPEN_CLAUDE}{}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{}{}wait-for 20000 /agent/cards >= 2\nwait-for 20000 /vault/hub/waiting == 1\nsettle\n{}{STOP}{}",
        unlock_lines(),
        submit("a"),
        dump(&e, "g.json"),
        answer(1, 2),
        dump(&e, "a.json"),
        turn_done(0)
    );
    go(&e, &s);
    let g = state(&e, "g.json");
    assert_eq!(card(&g, 0)["options"], json!(["Deny", "Allow Once", "Always Allow Reads of catalogs tst in This Folder (Every Project Now)"])); // (the grant covers the projects there are now; was "(Every Project)")
    assert_eq!(answer_to(&e, 42).0["status"], 200, "the second read ran by the grant");
    let a = state(&e, "a.json");
    let prod = card(&a, 1);
    assert_eq!(prod["connection"]["reference"], "catalogs/catalog/prod");
    assert_eq!(prod["options"], json!(["Deny", "Allow Once"]), "no grant for a protected environment: {prod}");
    assert_eq!(srv.requests().len(), 2);
    // another folder: the same read asks again
    let ws2 = e.root.join("ws2");
    let h = e.root.join("home");
    std::fs::create_dir_all(&h).unwrap();
    let hs = h.to_string_lossy().into_owned();
    let s = format!(
        "{}{OPEN_CLAUDE}{}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{}{STOP}{}",
        unlock_lines(),
        submit("b"),
        dump(&e, "b.json"),
        turn_done(0)
    );
    // in a remote suite the other folder opens on the remote host too, so its switch (keyed for that window) applies
    let window = if agent_env::remote() { agent_env::run_remote } else { agent_env::run_local_env }; // changed step
    let (code, out) = window(&e, &s, &[&agent_env::p(&ws2)], &[("HOME", hs.as_str()), ("USERPROFILE", hs.as_str())]); // changed step
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert_eq!(card(&b, 0)["connection"]["reference"], "catalogs/catalog/tst", "the other folder's read asks: {}", card(&b, 0));
    assert_eq!(srv.requests().len(), 2, "nothing more was sent");
}

// ------------------------------------------------------------------ superseding, the signature

/// The same JSON-RPC id again with another body: the first card is inert (Superseded, its
/// allow refused), the second is allowed: the server gets body B only.
#[test]
fn the_same_request_id_again_makes_the_first_card_inert() {
    let srv = server();
    let turns = json!([[nowait(post(1, 7)), {"sleep_ms": 1500}, nowait(post(2, 7)), {"wait_interrupt": []}]]);
    let e = claude_and_vault(json!({ "turns": turns }), &srv.origin());
    let s = format!(
        "{}wait-for 20000 /vault/hub/superseded == 1\nwait-for 20000 /agent/cards >= 2\nsettle\n{}{}wait 300\nsettle\n{}{}wait-for 20000 /vault/hub/calls == 0\n{}{STOP}{}",
        until_cards(1),
        dump(&e, "b.json"),
        answer(1, 1),
        dump(&e, "c.json"),
        answer(2, 1),
        dump(&e, "a.json"),
        turn_done(0)
    );
    go(&e, &s);
    let b = state(&e, "b.json");
    assert!(card(&b, 0)["answer"].as_str().unwrap_or("").starts_with("Superseded"), "{}", card(&b, 0));
    let c = state(&e, "c.json");
    assert!(card(&c, 0)["answer"].as_str().unwrap_or("").starts_with("Superseded"), "the allow changed nothing: {}", card(&c, 0));
    assert_eq!(hub_of(&c)["decides"], 0, "{}", hub_of(&c));
    assert_eq!(bodies(&srv), vec![body(2)]);
}

/// Two calls of the same path with different ids are two cards: both allowed, both sent.
#[test]
fn parallel_calls_each_get_a_card() {
    let srv = server();
    let turns = json!([[nowait(post(1, 7)), nowait(post(2, 8)), {"wait_interrupt": []}]]);
    let e = claude_and_vault(json!({ "turns": turns }), &srv.origin());
    let s = format!("{}{}{}{}wait-for 20000 /vault/hub/calls == 0\n{}{STOP}{}", until_cards(2), dump(&e, "b.json"), answer(1, 1), answer(2, 1), dump(&e, "a.json"), turn_done(0));
    go(&e, &s);
    let b = state(&e, "b.json");
    assert_eq!((hub_of(&b)["waiting"].clone(), hub_of(&b)["superseded"].clone()), (json!(2), json!(0)), "{}", hub_of(&b));
    let mut got = bodies(&srv);
    got.sort_by_key(|v| v["n"].as_u64());
    assert_eq!(got, vec![body(1), body(2)]);
}

/// Allow Once sends the decision at the click: the agent waits in silence for its tool's
/// answer (nothing else wakes the window), so the window handles no wake after the click
/// (`hold`) and the decision has still gone to the service; the agent gets its answer and the
/// turn ends.
#[test]
fn allow_once_is_sent_without_another_wake() {
    let srv = server();
    let turns = json!([[fetch("tst", "GET", "/prompts", None, 7), {"text": "done"}]]);
    let e = claude_and_vault(json!({ "turns": turns }), &srv.origin());
    let s = format!("{}{PAST_GUARD}{}hold 2000\n{}{}{}", until_cards(1), answer(1, 1), dump(&e, "h.json"), turn_done(0), dump(&e, "a.json"));
    go(&e, &s);
    let h = state(&e, "h.json");
    assert_eq!((hub_of(&h)["waiting"].clone(), hub_of(&h)["decides"].clone()), (json!(0), json!(1)), "the decision went out at the click: {}", hub_of(&h));
    let (v, err) = answer_to(&e, 7);
    assert!(!err, "the call failed: {v}");
    assert_eq!(srv.requests().len(), 1, "exactly the approved request");
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "Allowed once and sent", "{}", card(&a, 0));
}

/// An answer carrying card 1's signature against card 2 (the same id, new content) is refused:
/// nothing is sent and card 2 still waits; card 2's own signature sends body B.
#[test]
fn an_old_signature_never_approves_new_content() {
    let srv = server();
    let turns = json!([[nowait(post(1, 7)), {"sleep_ms": 1500}, nowait(post(2, 7)), {"wait_interrupt": []}]]);
    let e = claude_and_vault(json!({ "turns": turns }), &srv.origin());
    let s = format!(
        "{}wait-for 20000 /vault/hub/superseded == 1\nwait-for 20000 /agent/cards >= 2\nsettle\n{}wait 300\nsettle\n{}{}wait-for 20000 /vault/hub/calls == 0\n{}{STOP}{}",
        until_cards(1),
        cmd("agent.test.answer", json!({"id": 2, "option": 1, "sigOf": 1})),
        dump(&e, "b.json"),
        answer(2, 1),
        dump(&e, "a.json"),
        turn_done(0)
    );
    go(&e, &s);
    let b = state(&e, "b.json");
    assert!(card(&b, 1)["answer"].is_null(), "the old signature answered nothing: {}", card(&b, 1));
    assert_eq!((hub_of(&b)["waiting"].clone(), hub_of(&b)["decides"].clone()), (json!(1), json!(0)), "{}", hub_of(&b));
    assert_eq!(bodies(&srv), vec![body(2)], "only after its own signature");
}

// ------------------------------------------------------------------ Stop, exit, the agent's cancel

/// Stop with two cards waiting: each call is answered `denied` with a fixed sentence, the cards
/// say Stopped, an allow afterwards sends nothing. The agent's exit ends its cards too.
#[test]
fn stop_and_exit_answer_denied_and_send_nothing() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[nowait(post(1, 41)), nowait(post(2, 42)), {"wait_interrupt": []}]]}), &srv.origin());
    go(&e, &format!("{}{STOP}{}{}wait 300\nsettle\n{}", until_cards(2), turn_done(0), answer(1, 1), dump(&e, "a.json")));
    for id in [41, 42] {
        assert_eq!(error_of(&e, id), ("denied".into(), STOPPED_BY_USER.into()), "call {id}");
    }
    let a = state(&e, "a.json");
    assert_eq!((card(&a, 0)["answer"].clone(), card(&a, 1)["answer"].clone()), (json!("Stopped"), json!("Stopped")));
    assert_eq!((hub_of(&a)["calls"].clone(), hub_of(&a)["decides"].clone()), (json!(0), json!(0)), "{}", hub_of(&a));
    assert!(srv.requests().is_empty());
    // the agent exits with a card waiting
    let e = claude_and_vault(json!({"turns": [[nowait(post(1, 41)), {"sleep_ms": 3000}, {"exit": 1}]]}), &srv.origin());
    go(&e, &format!("{}{}{}wait 300\nsettle\n{}", until_cards(1), turn_done(0), answer(1, 1), dump(&e, "a.json")));
    let a = state(&e, "a.json");
    assert!(!card(&a, 0)["answer"].is_null(), "{}", card(&a, 0));
    assert_eq!((hub_of(&a)["calls"].clone(), hub_of(&a)["decides"].clone()), (json!(0), json!(0)), "{}", hub_of(&a));
    assert!(srv.requests().is_empty());
}

/// The CLI's own cancel of a call that waits on a card (`control_cancel_request`): the card
/// says the agent stopped waiting; an allow on it sends nothing.
#[test]
fn the_agent_stopped_waiting() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[nowait(post(1, 41)), {"sleep_ms": 1500}, {"ctl_cancel": 41}, {"wait_interrupt": []}]]}), &srv.origin());
    let s = format!("{}wait-for 20000 /vault/hub/waiting == 0\nsettle\n{}wait 300\nsettle\n{}{STOP}{}", until_cards(1), answer(1, 1), dump(&e, "a.json"), turn_done(0));
    go(&e, &s);
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "The agent stopped waiting", "{}", card(&a, 0));
    assert_eq!(hub_of(&a)["decides"], 0);
    assert!(srv.requests().is_empty());
}

// ------------------------------------------------------------------ limits

/// The 201st `fetch` of a turn parks the limit card before it reaches the service: its own
/// paint (no request block, no Open Request, no field), Stop the default, Enter inside the
/// guard answers nothing; "Allow 200 More" (a deliberate move) lets it go; in the next turn
/// Stop answers it `denied` and stops the chat.
#[test]
fn the_201st_call_asks_to_continue() {
    let srv = server();
    let unknown = |id: u64| json!({"mcp_call": {"name": "fetch", "arguments": {"connection": "nope/x", "method": "GET", "path": "/a"}}, "id": id, "quiet": true});
    let mut a: Vec<Value> = (0..200).map(|i| unknown(1000 + i)).collect();
    a.push(fetch("stage", "GET", "/prompts", None, 1200));
    a.push(json!({"text": "after-a"}));
    let mut b: Vec<Value> = (0..200).map(|i| unknown(2000 + i)).collect();
    b.push(fetch("stage", "GET", "/prompts", None, 2200));
    b.push(json!({"wait_interrupt": []}));
    let e = claude_and_vault(json!({"by_text": {"a": a, "b": b}}), &srv.origin());
    let s = format!(
        "{}{OPEN_CLAUDE}{}wait-for 60000 /vault/hub/limitWaiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{}{}wait 100\nkey enter\nsettle\n{}{PAST_GUARD}key right\nkey enter\n{}{}{}wait-for 60000 /vault/hub/limitWaiting == 1\nwait-for 20000 /agent/cards >= 2\nsettle\n{}{}{}{}",
        unlock_lines(),
        submit("a"),
        dump(&e, "b.json"),
        cmd("agent.showPermission", json!({"id": 1})),
        dump(&e, "g.json"),
        turn_done(0),
        dump(&e, "a.json"),
        submit("b"),
        dump(&e, "c.json"),
        cmd("agent.denyPermission", json!({"id": 2})),
        turn_done(1),
        dump(&e, "d.json")
    );
    go(&e, &s);
    let b0 = state(&e, "b.json");
    assert_eq!((hub_of(&b0)["sent"].clone(), hub_of(&b0)["limitWaiting"].clone()), (json!(200), json!(1)), "the 201st did not reach the service: {}", hub_of(&b0));
    let k = card(&b0, 0);
    assert_eq!(k["title"], "Continue sending requests?");
    assert_eq!(k["options"], json!(["Stop", "Allow 200 More"]), "{k}");
    assert_eq!(k["default"], 0, "Stop is the default");
    assert_eq!(k["connection"]["limit"], true);
    assert_eq!(k["connection"]["typed"], Value::Null, "no field");
    assert_eq!(k["facts"], json!(["This turn made 200 requests. Continue?"]));
    let g = state(&e, "g.json");
    assert!(card(&g, 0)["answer"].is_null(), "Enter inside the guard answers nothing: {}", card(&g, 0));
    let v = view_card(&g, 1);
    assert_eq!(v["limit"], true, "{v}");
    assert!(v["openRequest"].is_null() && v["field"].is_null() && v["showAll"].is_null(), "no request parts on the limit card: {v}");
    let labels: Vec<&str> = v["options"].as_array().unwrap().iter().map(|o| o["label"].as_str().unwrap()).collect();
    assert_eq!(labels, vec!["Stop", "Allow 200 More"]);
    let a0 = state(&e, "a.json");
    assert_eq!(card(&a0, 0)["answer"], "Allowed 200 more calls");
    assert_eq!(answer_to(&e, 1200).0["status"], 200, "the 201st was sent after the allow");
    assert_eq!(hub_of(&a0)["sent"], 201);
    // the next turn starts at 0 again; Stop answers the call and stops the chat
    let c0 = state(&e, "c.json");
    assert_eq!((hub_of(&c0)["sent"].clone(), hub_of(&c0)["limitWaiting"].clone()), (json!(401), json!(1)), "{}", hub_of(&c0));
    assert_eq!(error_of(&e, 2200), ("denied".into(), LIMIT_STOPPED.into()));
    let d = state(&e, "d.json");
    assert_eq!(card(&d, 1)["answer"], "Stopped");
    assert_eq!(hub_of(&d)["limitWaiting"], 0);
    assert_eq!(srv.requests().len(), 1, "only the first turn's 201st");
    let decides = hub_of(&d)["decides"].clone();
    assert_eq!(decides, 0, "the limit card is never a card decision");
}

/// Four cards wait in a chat; the fifth call is refused `rate_limited` with the fixed
/// sentence and nothing is sent until the user allows one.
#[test]
fn the_fifth_waiting_card_is_refused() {
    let srv = server();
    let mut steps: Vec<Value> = (1..=5).map(|i| nowait(post(i, 40 + i))).collect();
    steps.push(json!({"wait_interrupt": []}));
    let e = claude_and_vault(json!({ "turns": [steps] }), &srv.origin());
    let s = format!(
        "{}wait-for 20000 /vault/hub/overLimit == 1\nsettle\n{}{}wait-for 20000 /vault/hub/waiting == 3\nwait-for 20000 /vault/hub/calls == 3\n{}{STOP}{}",
        until_cards(4),
        dump(&e, "b.json"),
        answer(1, 1),
        dump(&e, "a.json"),
        turn_done(0)
    );
    go(&e, &s);
    let b = state(&e, "b.json");
    assert_eq!((hub_of(&b)["waiting"].clone(), hub_of(&b)["overLimit"].clone()), (json!(4), json!(1)), "{}", hub_of(&b));
    assert_eq!(error_of(&e, 45), ("rate_limited".into(), FOUR_WAITING.into()));
    assert_eq!(bodies(&srv), vec![body(1)], "only the allowed one");
}

/// Review Focus 3: a chat's cards are its own. Chat 1 has four cards and a fifth refused; a
/// new chat ends chat 1's cards (never answerable again) and gets its own card, not refused
/// for chat 1's four; chat 1's card or signature never answers chat 2's.
#[test]
fn two_chats_keep_their_own_cards() {
    let srv = server();
    let mut first: Vec<Value> = (1..=5).map(|i| nowait(post(i, 40 + i))).collect();
    first.push(json!({"sleep_ms": 4000}));
    let second = json!([nowait(post(9, 51)), {"wait_interrupt": []}]);
    let e = claude_and_vault(json!({"by_text": {"first": first, "second": second}}), &srv.origin());
    let s = format!(
        "{}{OPEN_CLAUDE}{}wait-for 20000 /vault/hub/waiting == 4\nwait-for 20000 /vault/hub/overLimit == 1\nsettle\n{}{NEW_CHAT}wait-for 20000 /vault/hub/waiting == 0\n{}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 5\nsettle\n{}{}{}wait 300\nsettle\n{}{}wait-for 20000 /vault/hub/waiting == 0\nwait-for 20000 /vault/hub/calls == 0\n{}",
        unlock_lines(),
        submit("first"),
        dump(&e, "b.json"),
        submit("second"),
        dump(&e, "c.json"),
        answer(1, 1),
        cmd("agent.test.answer", json!({"id": 5, "option": 1, "sigOf": 1})),
        dump(&e, "d.json"),
        answer(5, 1),
        dump(&e, "a.json")
    );
    go(&e, &s);
    let b = state(&e, "b.json");
    assert_eq!(b["agent"]["cards"].as_array().map(Vec::len), Some(4));
    // (the fifth's answer is `the_fifth_waiting_card_is_refused`'s: the new chat's process
    // starts the fake's log again)
    assert_eq!((hub_of(&b)["waiting"].clone(), hub_of(&b)["overLimit"].clone()), (json!(4), json!(1)), "{}", hub_of(&b));
    let c = state(&e, "c.json");
    assert!((0..4).all(|i| card(&c, i)["answer"] == "Cancelled (the request ended in Ferrum)"), "{}", c["agent"]["cards"]);
    assert!(card_id(&c, 5)["answer"].is_null(), "chat 2's card waits: {}", card_id(&c, 5));
    assert_ne!(card_id(&c, 5)["session"], card(&c, 0)["session"]);
    let d = state(&e, "d.json");
    assert!(card_id(&d, 5)["answer"].is_null(), "chat 1's card and signature answer nothing of chat 2: {}", card_id(&d, 5));
    assert_eq!(hub_of(&d)["decides"], 0);
    assert_eq!(bodies(&srv), vec![body(9)], "only chat 2's allowed request");
}

// ------------------------------------------------------------------ the mode picker and buttons

#[test]
fn the_auto_description_says_vault_still_asks() {
    let pick = |vault: bool| {
        let e = env_claude(json!({}));
        if !vault {
            std::fs::write(e.cfg.join("settings.json"), json!({"ferrum.agent.defaultAgent": "claude-code", "ferrum.features.vault": false}).to_string()).unwrap();
        }
        let s = format!("{OPEN_CLAUDE}{}{}cmd workbench.action.chat.selectMode\nwait-for 5000 /quickInput != null\n{}key escape\n", submit("one"), turn_done(0), dump(&e, "pick.json"));
        go(&e, &s);
        let q = state(&e, "pick.json")["quickInput"].clone();
        assert_eq!(q["ids"], json!(["default", "acceptEdits", "auto", "plan"]), "{q}");
        q["descriptions"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    let on = pick(true);
    assert!(on[2].starts_with("Claude Code's auto mode: its safety check approves what it judges safe and asks you about the rest"), "{on:?}");
    assert!(on[2].ends_with(VAULT_STILL_ASKS), "{on:?}");
    for (i, d) in on.iter().enumerate().filter(|(i, _)| *i != 2) {
        assert!(!d.contains("Vault"), "{i}: {d}");
    }
    let off = pick(false);
    assert!(!off[2].contains("Vault"), "Vault off: the old text: {off:?}");
}

#[test]
fn connection_cards_offer_no_mode_buttons() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[nowait(post(1, 41)), nowait(fetch("tst", "GET", "/prompts", None, 42)), {"wait_interrupt": []}]]}), &srv.origin());
    go(&e, &format!("{}{}{}{STOP}{}", until_cards(2), cmd("agent.showPermission", json!({"id": 1})), dump(&e, "b.json"), turn_done(0)));
    let b = state(&e, "b.json");
    assert_eq!(b["agent"]["conns"][0]["mode"], "default");
    for i in 0..2 {
        let k = card(&b, i);
        assert_eq!(k["modeButtons"], json!([]), "{k}");
        assert_eq!(k["modeNote"], Value::Null, "{k}");
        let offered = k["offered"].to_string();
        assert!(!offered.contains("Allow Edits This Session") && !offered.contains("Switch to Auto"), "{offered}");
    }
    let v = view_card(&b, 1);
    assert_eq!(v["modeButtons"], json!([]), "{v}");
}

// ------------------------------------------------------------------ plan approval and connection cards

/// Claude Code's plan approval card and a connection card wait together: neither is
/// answered by the other's signature, Enter inside the guard answers nothing, and the plan
/// card's allow (leaving Plan) does not answer the connection card.
#[test]
fn the_plan_card_and_a_connection_card_stay_apart() {
    let srv = server();
    let plan = json!({"ask": {"subtype": "can_use_tool", "tool_name": "ExitPlanMode", "tool_use_id": "tp", "input": {"plan": "do it"}}, "id": "r1", "allow": [{"text": "planned"}], "deny": [{"text": "kept"}]});
    let e = claude_and_vault(json!({"by_text": {"go": [nowait(fetch("tst", "GET", "/prompts", None, 41)), {"sleep_ms": 1500}, plan, {"wait_interrupt": []}]}, "turns": [[{"text": "ready"}]]}), &srv.origin());
    let s = format!(
        "{}{OPEN_CLAUDE}{}{}{}{}wait-for 20000 /agent/cards >= 2\nsettle\n{}{}{}{}wait 100\nkey enter\nwait 300\nsettle\n{}{}wait-for 15000 /agent/conns/0/mode == \"default\"\nwait 300\nsettle\n{}{STOP}{}",
        unlock_lines(),
        submit("hello"),
        turn_done(0),
        choose("plan"),
        submit("go"),
        dump(&e, "b.json"),
        cmd("agent.test.answer", json!({"id": 2, "option": 1, "sigOf": 1})),
        cmd("agent.test.answer", json!({"id": 1, "option": 1, "sigOf": 2})),
        cmd("agent.showPermission", json!({"id": 2})),
        dump(&e, "c.json"),
        answer(2, 1),
        dump(&e, "a.json"),
        turn_done(1)
    );
    go(&e, &s);
    let b = state(&e, "b.json");
    let (conn, plan) = (card_id(&b, 1), card_id(&b, 2));
    assert!(conn["connection"].is_object() && plan["connection"].is_null(), "{conn} {plan}");
    assert_eq!(plan["options"][1], "Allow Once", "{plan}");
    let c = state(&e, "c.json");
    assert!(card_id(&c, 1)["answer"].is_null() && card_id(&c, 2)["answer"].is_null(), "another card's signature and Enter in the guard answer nothing: {}", c["agent"]["cards"]);
    assert_eq!(hub_of(&c)["decides"], 0);
    let a = state(&e, "a.json");
    assert!(!card_id(&a, 2)["answer"].is_null(), "the plan card was answered");
    assert!(card_id(&a, 1)["answer"].is_null(), "the connection card still waits: {}", card_id(&a, 1));
    assert_eq!((hub_of(&a)["waiting"].clone(), hub_of(&a)["decides"].clone()), (json!(1), json!(0)), "{}", hub_of(&a));
    assert!(srv.requests().is_empty());
}

/// Note 5: a lock ends every waiting card truthfully (the agent is told the vault is locked);
/// unlocking does not bring them back; a call after the unlock gets a fresh card.
#[test]
fn a_lock_ends_the_waiting_cards() {
    let srv = server();
    let turns = json!([[nowait(post(1, 41)), nowait(post(2, 42)), {"sleep_ms": 6000}, nowait(post(3, 43)), {"wait_interrupt": []}]]);
    let e = claude_and_vault(json!({ "turns": turns }), &srv.origin());
    let s = format!(
        "{}cmd vault.lock\nwait-for 15000 /vault/file/state != \"open\"\nwait-for 20000 /vault/hub/waiting == 0\nsettle\n{}{}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 3\nsettle\n{}{}{}wait 300\nsettle\n{}{STOP}{}",
        until_cards(2),
        dump(&e, "b.json"),
        unlock_lines(),
        dump(&e, "c.json"),
        answer(1, 1),
        answer(2, 1),
        dump(&e, "a.json"),
        turn_done(0)
    );
    go(&e, &s);
    let b = state(&e, "b.json");
    for i in 0..2 {
        assert_eq!(card(&b, i)["answer"], "Cancelled (the vault was locked)", "{}", card(&b, i));
    }
    assert!(hub_of(&b)["cancels"].as_u64().unwrap_or(0) >= 2, "dropped from the service: {}", hub_of(&b));
    for id in [41, 42] {
        assert_eq!(error_of(&e, id), ("vault_locked".into(), "the vault is locked; the user can unlock it in Ferrum's Vault view".into()), "call {id}");
    }
    let c = state(&e, "c.json");
    assert!(card(&c, 0)["answer"] == "Cancelled (the vault was locked)" && card(&c, 2)["answer"].is_null(), "only the new call's card waits: {}", c["agent"]["cards"]);
    let a = state(&e, "a.json");
    assert_eq!(hub_of(&a)["decides"], 0, "the old cards decide nothing");
    assert!(srv.requests().is_empty());
}

/// Note 9: Vault turned off while an allowed write is being sent: the agent is told it may
/// have been applied, never a plain `cancelled`.
#[test]
fn vault_off_while_a_write_runs_says_it_may_have_been_applied() {
    let srv = server();
    let mut f = fetch("tst", "POST", "/slow", Some(body(1)), 41);
    f["mcp_call"]["arguments"]["query"] = json!({"ms": 4000});
    let e = claude_and_vault(json!({"turns": [[f, {"text": "after"}]]}), &srv.origin());
    let off = format!("write-file {} {}\nwait-state 10000 /features/vault/on false\n", e.cfg.join("settings.json").display(), json!({"ferrum.agent.defaultAgent": "claude-code", "ferrum.features.vault": false}));
    let s = format!("{}{PAST_GUARD}{}wait 1500\n{off}wait 500\nsettle\n{}{}", until_cards(1), answer(1, 1), dump(&e, "a.json"), turn_done(0));
    go(&e, &s);
    assert_eq!(srv.requests().len(), 1, "the write went out");
    assert_eq!(error_of(&e, 41), ("connection_lost".into(), MAY_HAVE_BEEN_SENT.into()));
}

/// Note 10: switching the chat to Auto while a write's card waits approves nothing: the card
/// still waits and nothing is sent.
#[test]
fn switching_to_auto_leaves_a_pending_write_pending() {
    let srv = server();
    let e = claude_and_vault(json!({"turns": [[nowait(post(1, 41)), {"wait_interrupt": []}]]}), &srv.origin());
    let s = format!("{}{}wait 1000\nsettle\n{}{STOP}{}", until_cards(1), choose("auto"), dump(&e, "a.json"), turn_done(0));
    go(&e, &s);
    let a = state(&e, "a.json");
    assert_eq!(a["agent"]["conns"][0]["mode"], "auto");
    assert!(card(&a, 0)["answer"].is_null(), "{}", card(&a, 0));
    assert_eq!((hub_of(&a)["waiting"].clone(), hub_of(&a)["decides"].clone()), (json!(1), json!(0)), "{}", hub_of(&a));
    assert!(srv.requests().is_empty());
}

/// The chat confirmed in Plan while a write's card and a read's
/// card wait: the write card ends saying so, its call is answered `read_only_mode`, nothing
/// is sent, and switching back does not bring it back; the read card still waits.
#[test]
fn switching_to_plan_ends_a_waiting_write_card() {
    let srv = server();
    let turns = json!([[nowait(post(1, 41)), nowait(fetch("tst", "GET", "/prompts", None, 42)), {"wait_interrupt": []}]]);
    let e = claude_and_vault(json!({ "turns": turns }), &srv.origin());
    let s = format!("{}{}wait-for 20000 /vault/hub/waiting == 1\nsettle\n{}{}wait 500\nsettle\n{}{STOP}{}", until_cards(2), choose("plan"), dump(&e, "b.json"), choose("default"), dump(&e, "a.json"), turn_done(0));
    go(&e, &s);
    let b = state(&e, "b.json");
    let (w, r) = (card_id(&b, 1), card_id(&b, 2));
    assert_eq!(w["answer"], "Cancelled: the chat switched to Plan", "{w}");
    assert!(r["answer"].is_null(), "the read card still waits: {r}");
    assert_eq!(error_of(&e, 41), ("read_only_mode".into(), "the chat switched to Plan, which changes nothing; nothing was sent".into()));
    let a = state(&e, "a.json");
    assert_eq!(a["agent"]["conns"][0]["mode"], "default");
    assert_eq!(card_id(&a, 1)["answer"], "Cancelled: the chat switched to Plan", "switching back does not revive it");
    assert_eq!((hub_of(&a)["waiting"].clone(), hub_of(&a)["decides"].clone()), (json!(1), json!(0)), "{}", hub_of(&a));
    assert!(srv.requests().is_empty());
}

// ------------------------------------------------------------------ notes

/// The toast of a limit card (the chat hidden) offers
/// Show Request and Stop: its "Deny" stops the whole chat, so it says so. A request card's
/// toast still says Deny.
#[test]
fn the_limit_cards_toast_says_stop() {
    let srv = server();
    let unknown = |id: u64| json!({"mcp_call": {"name": "fetch", "arguments": {"connection": "nope/x", "method": "GET", "path": "/a"}}, "id": id, "quiet": true});
    let mut a: Vec<Value> = vec![json!({"sleep_ms": 1000})];
    a.extend((0..200).map(|i| unknown(1000 + i)));
    a.push(nowait(fetch("stage", "GET", "/prompts", None, 1200)));
    a.push(json!({"wait_interrupt": []}));
    let e = claude_and_vault(json!({"by_text": {"a": a}}), &srv.origin());
    let s = format!(
        "{}{OPEN_CLAUDE}{}cmd workbench.action.chat.close\nwait-for 60000 /vault/hub/limitWaiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{}{STOP}{}",
        unlock_lines(),
        submit("a"),
        dump(&e, "b.json"),
        turn_done(0)
    );
    go(&e, &s);
    let b = state(&e, "b.json");
    assert_eq!(card(&b, 0)["connection"]["limit"], true, "{}", card(&b, 0));
    let toasts: Vec<Value> = b["toasts"].as_array().into_iter().flatten().filter(|t| t["key"].as_str().is_some_and(|k| k.starts_with("agent.permission."))).cloned().collect();
    assert_eq!(toasts.len(), 1, "{}", b["toasts"]);
    assert_eq!(toasts[0]["buttons"], json!(["Show Request", "Stop"]), "{}", toasts[0]);
    assert!(srv.requests().is_empty());
}

/// Stop pressed on the limit card's toast (the chat hidden)
/// stops the chat: the held call is answered `denied` (stopped at the limit), the turn ends,
/// and nothing is sent.
#[test]
fn stop_on_the_limit_cards_toast_stops_the_chat_and_sends_nothing() {
    let srv = server();
    let unknown = |id: u64| json!({"mcp_call": {"name": "fetch", "arguments": {"connection": "nope/x", "method": "GET", "path": "/a"}}, "id": id, "quiet": true});
    let mut a: Vec<Value> = vec![json!({"sleep_ms": 1000})];
    a.extend((0..200).map(|i| unknown(1000 + i)));
    a.push(nowait(fetch("stage", "GET", "/prompts", None, 1200)));
    a.push(json!({"wait_interrupt": []}));
    let e = claude_and_vault(json!({"by_text": {"a": a}}), &srv.origin());
    let s = format!(
        "{}{OPEN_CLAUDE}{}cmd workbench.action.chat.close\nwait-for 60000 /vault/hub/limitWaiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{PAST_GUARD}click-toast Stop\n{}settle\n{}",
        unlock_lines(),
        submit("a"),
        turn_done(0),
        dump(&e, "a.json")
    );
    go(&e, &s);
    assert_eq!(error_of(&e, 1200), ("denied".into(), LIMIT_STOPPED.into()));
    assert_eq!(answers_to(&e, 1200), 1, "answered once");
    let a0 = state(&e, "a.json");
    assert_eq!(a0["agent"]["conns"][0]["turns"][0]["running"], false, "the chat stopped");
    assert_eq!((hub_of(&a0)["limitWaiting"].clone(), hub_of(&a0)["limitHeld"].clone()), (json!(0), json!(0)), "{}", hub_of(&a0));
    assert!(srv.requests().is_empty());
}

/// 200 `fetch` calls of a turn that reach the service and are refused (an unknown
/// connection), each waiting for its answer.
fn two_hundred(from: u64) -> Vec<Value> {
    (0..200).map(|i| json!({"mcp_call": {"name": "fetch", "arguments": {"connection": "nope/x", "method": "GET", "path": "/a"}}, "id": from + i, "quiet": true})).collect()
}

/// How many control responses the agent got for the call whose JSON-RPC id is `id`.
fn answers_to(e: &agent_env::Env, id: u64) -> usize {
    let log = claude_log(e);
    let rids: Vec<Value> = log.iter().filter_map(|v| v.get("mcp_sent")).filter(|s| s.get("id").and_then(Value::as_str) == Some(id.to_string().as_str())).filter_map(|s| s.get("rid").cloned()).collect();
    log.iter().filter_map(|v| v.get("in")).filter(|v| v.get("type").and_then(Value::as_str) == Some("control_response") && v.pointer("/response/request_id").is_some_and(|r| rids.contains(r))).count()
}

/// The agent cancels the limit card's own call while two
/// more are held behind it: that call is answered once (the agent stopped waiting), the card
/// passes to the next held call with its input guard armed again, nothing is sent until the
/// user allows more, and then exactly the two held calls go.
#[test]
fn the_agent_cancels_the_limit_cards_own_call() {
    let srv = server();
    let mut a = two_hundred(1000);
    a.extend([nowait(fetch("stage", "GET", "/prompts", None, 1200)), nowait(fetch("stage", "GET", "/prompts", None, 1201)), nowait(fetch("stage", "GET", "/prompts", None, 1202))]);
    a.extend([json!({"sleep_ms": 1500}), json!({"mcp_cancel": 1200}), json!({"wait_interrupt": []})]);
    let e = claude_and_vault(json!({"by_text": {"a": a}}), &srv.origin());
    let s = format!(
        "{}{OPEN_CLAUDE}{}wait-for 60000 /vault/hub/limitHeld == 3\nwait-for 20000 /vault/hub/limitCards == 2\nwait-for 20000 /agent/cards >= 2\nsettle\n{}{}wait 100\nkey enter\nsettle\n{}{}wait-for 20000 /vault/hub/limitHeld == 0\nwait-for 20000 /vault/hub/calls == 0\nsettle\n{}{STOP}{}",
        unlock_lines(),
        submit("a"),
        dump(&e, "b.json"),
        cmd("agent.showPermission", json!({"id": 2})),
        dump(&e, "g.json"),
        answer(2, 1),
        dump(&e, "a.json"),
        turn_done(0)
    );
    go(&e, &s);
    let b = state(&e, "b.json");
    assert_eq!(card(&b, 0)["answer"], "The agent stopped waiting", "{}", card(&b, 0));
    assert_eq!(card(&b, 1)["connection"]["limit"], true, "the card passed on: {}", card(&b, 1));
    assert!(card(&b, 1)["answer"].is_null());
    assert_eq!((hub_of(&b)["limitWaiting"].clone(), hub_of(&b)["limitHeld"].clone()), (json!(1), json!(2)), "{}", hub_of(&b));
    assert_eq!(error_of(&e, 1200), ("cancelled".into(), "the agent stopped waiting for the user's answer; nothing was sent".into()));
    assert_eq!(answers_to(&e, 1200), 1, "answered once");
    assert!(card(&state(&e, "g.json"), 1)["answer"].is_null(), "Enter inside the new card's guard answers nothing");
    let a0 = state(&e, "a.json");
    assert_eq!(card(&a0, 1)["answer"], "Allowed 200 more calls");
    for id in [1201, 1202] {
        assert_eq!(answer_to(&e, id).0["status"], 200, "call {id}");
        assert_eq!(answers_to(&e, id), 1, "call {id} answered once");
    }
    assert_eq!(srv.requests().len(), 2, "exactly the two held calls");
}

/// Three calls held behind the limit, then the vault is locked before the user
/// answers the card: every held call is answered once (`vault_locked`), the card ends saying
/// so, "Allow 200 More" on it afterwards (and after the unlock) sends nothing.
#[test]
fn a_lock_between_holding_and_allow_200_more_sends_nothing() {
    let srv = server();
    let mut a = two_hundred(1000);
    a.extend([nowait(fetch("stage", "GET", "/prompts", None, 1200)), nowait(fetch("stage", "GET", "/prompts", None, 1201)), nowait(fetch("stage", "GET", "/prompts", None, 1202))]);
    a.push(json!({"wait_interrupt": []}));
    let e = claude_and_vault(json!({"by_text": {"a": a}}), &srv.origin());
    let s = format!(
        "{}{OPEN_CLAUDE}{}wait-for 60000 /vault/hub/limitHeld == 3\nwait-for 20000 /agent/cards >= 1\nsettle\ncmd vault.lock\nwait-for 15000 /vault/file/state != \"open\"\nwait-for 20000 /vault/hub/limitHeld == 0\nsettle\n{}{}wait 300\nsettle\n{}{}wait 300\nsettle\n{}{STOP}{}",
        unlock_lines(),
        submit("a"),
        dump(&e, "b.json"),
        answer(1, 1),
        unlock_lines(),
        answer(1, 1),
        dump(&e, "a.json"),
        turn_done(0)
    );
    go(&e, &s);
    let b = state(&e, "b.json");
    assert_eq!(card(&b, 0)["answer"], "Cancelled (the vault was locked)", "{}", card(&b, 0));
    for id in [1200, 1201, 1202] {
        assert_eq!(error_of(&e, id), ("vault_locked".into(), "the vault is locked; the user can unlock it in Ferrum's Vault view".into()), "call {id}");
        assert_eq!(answers_to(&e, id), 1, "call {id} answered once");
    }
    let a0 = state(&e, "a.json");
    assert_eq!(card(&a0, 0)["answer"], "Cancelled (the vault was locked)", "the allow changed nothing");
    assert_eq!((hub_of(&a0)["moreAllowed"].clone(), hub_of(&a0)["decides"].clone()), (json!(0), json!(0)), "{}", hub_of(&a0));
    assert!(srv.requests().is_empty(), "nothing was sent");
}

/// The turn's 201st call carries the JSON-RPC id of a request card still
/// waiting: the request card ends superseded, the service lets go of its call (its place
/// among the chat's cards is free), and the limit card waits; nothing is sent.
#[test]
fn a_limit_card_with_a_waiting_cards_id_supersedes_it() {
    let srv = server();
    let mut a = vec![nowait(post(1, 7)), json!({"sleep_ms": 1500})];
    a.extend((0..199).map(|i| json!({"mcp_call": {"name": "fetch", "arguments": {"connection": "nope/x", "method": "GET", "path": "/a"}}, "id": 1000 + i, "quiet": true})));
    a.push(nowait(fetch("stage", "GET", "/prompts", None, 7)));
    a.push(json!({"wait_interrupt": []}));
    let e = claude_and_vault(json!({"by_text": {"a": a}}), &srv.origin());
    let s = format!(
        "{}{OPEN_CLAUDE}{}wait-for 20000 /vault/hub/waiting == 1\nwait-for 60000 /vault/hub/limitWaiting == 1\nwait-for 20000 /vault/hub/waiting == 0\nwait-for 20000 /agent/cards >= 2\nsettle\n{}{}wait 300\nsettle\n{}{STOP}{}",
        unlock_lines(),
        submit("a"),
        dump(&e, "b.json"),
        answer(1, 1),
        dump(&e, "a.json"),
        turn_done(0)
    );
    go(&e, &s);
    let b = state(&e, "b.json");
    assert!(card(&b, 0)["answer"].as_str().unwrap_or("").starts_with("Superseded"), "{}", card(&b, 0));
    assert_eq!(card(&b, 1)["connection"]["limit"], true, "{}", card(&b, 1));
    assert!(card(&b, 1)["answer"].is_null(), "the limit card waits");
    let h = hub_of(&b);
    assert_eq!((h["waiting"].clone(), h["calls"].clone(), h["limitWaiting"].clone()), (json!(0), json!(0), json!(1)), "{h}");
    assert!(h["cancels"].as_u64().unwrap_or(0) >= 1, "the service let go of the request card's call: {h}");
    let a0 = state(&e, "a.json");
    assert!(card(&a0, 0)["answer"].as_str().unwrap_or("").starts_with("Superseded"), "the allow changed nothing: {}", card(&a0, 0));
    assert_eq!(hub_of(&a0)["decides"], 0);
    assert!(srv.requests().is_empty(), "nothing was sent");
}
