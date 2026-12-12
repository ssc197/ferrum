//! Vault: a key proposed by the agent, the answer, the row's state and the turn's limits in the app. The real `ferrum` in
//! scripted headless mode, the fake `claude` (its `mcp_call` and `http` steps) and the fake
//! `codex` (its `http` step). The row's state is read from the dump (`/vault/propose`); its
//! buttons are clicked where the chat painted them (they replaced the scripted-test
//! command `vault.test.proposalRow`).
//!
//! No key ever reaches an agent; a proposal carries no key; the agent gets one
//! fixed answer at once and learns nothing after it; nothing of a refused proposal is kept.
#![cfg(unix)]

#[path = "agent_env/mod.rs"]
mod agent_env;
#[path = "agent_vault_env/mod.rs"]
mod agent_vault_env;

use agent_env::{dump, state, turn_done};
use agent_vault_env::*;
use ferrum::vault::propose as p;
use ferrum_vault::model::{Auth, quick_template};
use ferrum_vault::propose::{Refused, TAKEN};
use serde_json::{Value, json};

const NEW_CHAT: &str = "cmd workbench.action.chat.newChat {\"agent\": \"claude-code\"}\n"; // Names the agent it gets
const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"set up a key for the stage API\"}\n";
const ORIGIN: &str = "https://api.example.com";

fn submit(text: &str) -> String {
    format!("cmd workbench.action.chat.submit {{\"text\": \"{text}\"}}\n")
}

/// The proposal of the plan's fixture (`vault_env::proposal`): a header `api-key`, one version
/// header, an example.
fn proposal(name: &str) -> Value {
    json!({
        "name": name,
        "address": format!("{ORIGIN}/public/v1"),
        "sent_as": "header",
        "header_name": "api-key",
        "version_headers": {"api-version": "2024-02-01"},
        "example": {"method": "GET", "path": "/runs", "query_names": ["changed_since", "limit"]}
    })
}

/// A `propose_connection` call of the fake (no text in the chat).
fn propose(args: Value, id: u64) -> Value {
    json!({"mcp_call": {"name": "propose_connection", "arguments": args}, "id": id, "quiet": true})
}

fn sleep(ms: u64) -> Value {
    json!({"sleep_ms": ms})
}

/// The fake's `POST $FERRUM_VAULT_URL/_propose` with `body` (no text in the chat).
fn post_propose(body: &str) -> Value {
    json!({"http": {"method": "POST", "path": "/_propose", "headers": [["Content-Type", "application/json"]], "body": body}, "quiet": true})
}

fn raw_propose(method: &str, path: &str, headers: Value, body: Option<&str>) -> Value {
    let mut r = json!({"method": method, "path": path, "headers": headers});
    if let Some(b) = body {
        r["body"] = json!(b);
    }
    json!({"http": r, "quiet": true})
}

/// A trusted workspace whose default agent is Claude Code playing `turns`.
fn claude(turns: Value) -> agent_env::Env {
    env_claude(json!({"turns": turns, "unique_rids": true}))
}

/// Run with the token oracle's file (the fake writes its address there).
fn run(e: &agent_env::Env, script: &str) -> (i32, String) {
    run_with(e, script, &[])
}

fn run_with(e: &agent_env::Env, script: &str, extra: &[(&str, &str)]) -> (i32, String) {
    let out = e.root.join("vault-url.txt").to_string_lossy().into_owned();
    let mut vars: Vec<(&str, &str)> = vec![("FAKE_CLAUDE_VAULT_URL_OUT", &out)];
    vars.extend_from_slice(extra);
    run_vault_env(e, script, &vars)
}

/// Open the chat, send one message, wait for its turn, paint, dump `a.json`.
fn one_turn(e: &agent_env::Env) -> String {
    format!("{OPEN_CLAUDE}{SUBMIT}{}settle\ndump-painted {}\n{}", turn_done(0), e.root.join("p.json").display(), dump(e, "a.json"))
}

/// A click on button `action` (`review`, `dismiss`, `openAgain`) of row `id`, where the chat
/// painted it, after the row's input guard..
fn row_cmd(id: u64, action: &str) -> String {
    format!("settle\nadvance 500\nclick-at /agent/view/forge/proposals/{id}/{action}\nsettle\n")
}

/// The tool result of call `id` (the MCP `result` member: what the agent got, without the
/// JSON-RPC id).
fn result_of(e: &agent_env::Env, id: u64) -> Value {
    let r = mcp_response(e, &json!(id)).unwrap_or_else(|| panic!("no answer to {id} ({} lines in the agent's log)", claude_log(e).len()));
    r.pointer("/response/response/mcp_response/result").cloned().unwrap_or_else(|| panic!("no result for {id}: {r}"))
}

/// The JSON-RPC error message of call `id` (a door's refusal).
fn rpc_error_of(e: &agent_env::Env, id: u64) -> String {
    let r = mcp_response(e, &json!(id)).unwrap_or_else(|| panic!("no answer to {id}"));
    r.pointer("/response/response/mcp_response/error/message").and_then(Value::as_str).unwrap_or_else(|| panic!("not a JSON-RPC error: {r}")).to_string()
}

fn taken_body() -> Value {
    json!({"proposal": "taken", "message": TAKEN})
}

/// Call `id` was answered `TAKEN`.
fn assert_taken(e: &agent_env::Env, id: u64) {
    let (v, err) = tool_answer(e, &json!(id)).unwrap_or_else(|| panic!("no tool answer to {id}"));
    assert!(!err, "call {id}: {v}");
    assert_eq!(v, taken_body(), "call {id}");
}

/// Call `id` was refused with `r`'s code and sentence.
fn assert_refused(e: &agent_env::Env, id: u64, r: Refused) {
    let (v, err) = tool_answer(e, &json!(id)).unwrap_or_else(|| panic!("no tool answer to {id}"));
    assert!(err, "call {id}: {v}");
    assert_eq!((v["error"]["code"].as_str(), v["error"]["message"].as_str()), (Some(r.code()), Some(r.sentence())), "call {id}");
}

fn propose_of(a: &Value) -> &Value {
    &a["vault"]["propose"]
}

fn hub_of(a: &Value) -> &Value {
    &a["vault"]["hub"]
}

fn rows(a: &Value) -> Vec<Value> {
    propose_of(a)["rows"].as_array().cloned().unwrap_or_default()
}

/// The painted tool rows of the chat on screen that are Ferrum's Vault call rows.
fn vault_rows(a: &Value) -> Vec<Value> {
    a["agent"]["view"]["forge"]["tools"].as_array().cloned().unwrap_or_default().into_iter().filter(|t| t["kind"] == "vaultCall").collect()
}

/// No Vault call record of any kind, no call log line, no request to the service: a proposal
/// reaches no vault code and owes no record.
fn no_record(e: &agent_env::Env, a: &Value) {
    let h = hub_of(a);
    for k in ["sent", "records", "recordRows", "appRecords", "recordsIn", "owed", "calls"] {
        assert_eq!(h[k], 0, "{k}: {h}");
    }
    assert!(vault_rows(a).is_empty(), "a Vault call row: {:?}", vault_rows(a));
    let extras = a["agent"]["extras"].to_string();
    assert!(!extras.contains("VaultCall"), "{extras}");
    let log = e.cfg.join("vault/log");
    let lines: usize = std::fs::read_dir(&log).into_iter().flatten().flatten().map(|f| std::fs::read_to_string(f.path()).unwrap_or_default().lines().count()).sum();
    assert_eq!(lines, 0, "a call log line under {}", log.display());
}

/// The fake's `http` answers, in order.
fn answers(e: &agent_env::Env) -> Vec<Value> {
    claude_log(e).into_iter().filter_map(|v| v.get("http").cloned()).collect()
}

fn header<'a>(a: &'a Value, name: &str) -> Option<&'a str> {
    a["headers"].as_array()?.iter().find(|h| h[0].as_str().is_some_and(|k| k.eq_ignore_ascii_case(name))).and_then(|h| h[1].as_str())
}

/// An address answer's status and `{"ferrum_error"}` (code, message), or its JSON body.
fn http_answer(a: &Value) -> (u64, Value) {
    let status = a["status"].as_u64().unwrap_or_else(|| panic!("no status: {a}"));
    let body: Value = serde_json::from_str(a["body"].as_str().unwrap_or("")).unwrap_or(Value::Null);
    (status, body)
}

fn refused_http(a: &Value) -> (u64, String, String) {
    let (s, b) = http_answer(a);
    assert_eq!(header(a, "ferrum-vault"), Some("refused"), "{a}");
    (s, b["ferrum_error"]["code"].as_str().unwrap_or("?").to_string(), b["ferrum_error"]["message"].as_str().unwrap_or("?").to_string())
}

/// The chats' extras (the dump's `"<at>:<Debug>"` strings) other than the turns' stop rows.
/// (no refusal leaves a row of any kind)
fn extras_but_stops(a: &Value) -> Vec<String> {
    a["agent"]["extras"].as_object().into_iter().flat_map(|m| m.values()).flat_map(|v| v.as_array().cloned().unwrap_or_default()).filter_map(|x| x.as_str().map(str::to_string)).filter(|x| !x.contains(":Stop {")).collect()
}

/// The notice rows of [`p::HELD_KEY`] among the chats' extras.
fn held_key_rows(a: &Value) -> usize {
    let want = p::with_agent(p::HELD_KEY, ferrum_vault::model::Proposer::ClaudeCode);
    a["agent"]["extras"].as_object().into_iter().flat_map(|m| m.values()).flat_map(|v| v.as_array().cloned().unwrap_or_default()).filter(|x| x.as_str().is_some_and(|s| s.contains(&want))).count()
}

// ------------------------------------------------------------------ the answer and the row

#[test]
fn a_proposal_makes_one_row_and_the_answer_is_the_fixed_sentence() {
    let e = claude(json!([[propose(proposal("staging-api"), 41), {"text": "done"}]]));
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    assert_taken(&e, 41);
    let a = state(&e, "a.json");
    let pr = propose_of(&a);
    assert_eq!((pr["taken"].clone(), pr["shown"].clone(), pr["dropped"].clone(), pr["refused"].clone()), (json!(1), json!(1), json!(0), json!(0)), "{pr}");
    let r = rows(&a);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(r[0]["state"], "waiting");
    assert_eq!(r[0]["title"], "Claude Code proposes a key");
    assert_eq!(r[0]["agent"], "Claude Code");
    assert_eq!(r[0]["facts"]["name"], "staging-api");
    assert_eq!(r[0]["facts"]["host"], "api.example.com");
    assert_eq!(r[0]["facts"]["prefix"], "/public/v1");
    assert_eq!(r[0]["more"], 0);
    assert!(a["agent"]["extras"].to_string().contains("KeyProposal(1)"), "the chat's transcript row: {}", a["agent"]["extras"]);
    // nothing moved: no form, no modal, no service, no record
    assert!(a["vault"]["quick"].is_null(), "no form opens by itself: {}", a["vault"]["quick"]);
    assert!(a["modal"].is_null(), "{}", a["modal"]);
    assert_eq!(a["vault"]["started"], false, "a proposal starts no service");
    no_record(&e, &a);
    // the turn's counts went with the turn
    assert_eq!(pr["turns"], 0, "{pr}");
}

/// Four proposals in four states (shown, dropped while one waits, after a Dismiss of the turn,
/// after the user saved a key from a proposal): the fake agent's log holds equal results.
#[test]
fn the_answer_is_the_same_bytes_shown_dropped_and_after_dismiss_and_save() {
    let t0 = json!([propose(proposal("staging-api"), 41), propose(proposal("staging-api"), 42), sleep(6000), propose(proposal("staging-api"), 43), {"text": "a"}]);
    let t1 = json!([propose(proposal("other-api"), 44), sleep(30000), propose(proposal("third-api"), 45), {"text": "b"}]);
    let e = claude(json!([t0, t1]));
    seed_vault(&e.cfg, &[], &[], &[]);
    const KEY: &str = "sk-zq7canary-Q2xV9pLmN4tR8sWkY1zB6cH3dF7gJ0aE5";
    let save = "scroll-at /vault/quick/name/rect -3000\nsettle\nscroll-at /vault/quick/notes/rect 3000\nsettle\nwait-for 5000 /vault/quick/save/enabled == true\nclick-at /vault/quick/save/rect\n";
    let s = format!(
        "resize 1400 1000\n{}{OPEN_CLAUDE}{}wait-for 20000 /vault/propose/taken == 2\n{}{}{}wait-for 20000 /vault/propose/shown == 2\n{}wait-for 5000 /vault/quick/focus == \"address\"\nsettle\nclick-at /vault/quick/key/rect\nsettle\ntext {KEY}\nsettle\n{save}wait-for 15000 /vault/counts/templates == 1\nsettle\n{}{}{}",
        unlock_lines(),
        submit("one"),
        row_cmd(1, "dismiss"),
        turn_done(0),
        submit("two"),
        row_cmd(2, "review"),
        dump(&e, "b.json"),
        turn_done(1),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert_eq!(propose_of(&b)["taken"], 4, "the key was saved before the fifth proposal: {}", propose_of(&b));
    let first = result_of(&e, 41);
    for id in 42..=45 {
        assert_eq!(result_of(&e, id), first, "call {id}'s result differs from the first one's");
    }
    assert_taken(&e, 41);
    let a = state(&e, "a.json");
    let pr = propose_of(&a);
    assert_eq!((pr["taken"].clone(), pr["shown"].clone(), pr["dropped"].clone()), (json!(5), json!(3), json!(2)), "{pr}");
    let r = rows(&a);
    assert_eq!(r.iter().map(|x| x["state"].as_str().unwrap_or("").to_string()).collect::<Vec<_>>(), vec!["dismissed", "opened", "waiting"], "{r:?}");
    // the key the user typed is nowhere the agent can read
    let log = std::fs::read_to_string(e.root.join("bin/claude.log")).unwrap_or_default();
    assert!(!log.contains("zq7canary"), "the agent was sent the typed key");
}

/// Review and Dismiss send the agent nothing: the messages the fake received are the same, kind
/// for kind, with and without the user's clicks.
#[test]
fn nothing_reaches_the_agent_after_the_answer() {
    // (Review while the turn runs, Dismiss after it ended)
    let kinds = |clicks: (&str, &str)| -> (Vec<String>, Value) {
        let e = claude(json!([[propose(proposal("staging-api"), 41), sleep(4000), {"text": "done"}]]));
        let s = format!("{OPEN_CLAUDE}{SUBMIT}wait-for 20000 /vault/propose/shown == 1\n{}settle\n{}{}settle\nwait 1500\nsettle\n{}", clicks.0, turn_done(0), clicks.1, dump(&e, "a.json"));
        let (code, out) = run(&e, &s);
        assert_eq!(code, 0, "{out}");
        assert_taken(&e, 41);
        let k = claude_log(&e)
            .iter()
            .filter_map(|v| v.get("in"))
            .map(|m| format!("{}/{}/{}", m["type"].as_str().unwrap_or(""), m.pointer("/request/subtype").and_then(Value::as_str).unwrap_or(""), m.pointer("/response/subtype").and_then(Value::as_str).unwrap_or("")))
            .collect();
        (k, state(&e, "a.json"))
    };
    let (plain, _) = kinds(("", ""));
    let review = format!("{}wait-for 5000 /vault/quick != null\n", row_cmd(1, "review"));
    // (an opened row has no Dismiss button, so Review and Open again are
    // one run and Dismiss another; each run's messages are compared as before)
    let (reviewed, r) = kinds((&review, &row_cmd(1, "openAgain")));
    assert_eq!(rows(&r)[0]["state"], "opened", "{:?}", rows(&r));
    assert_eq!(reviewed, plain, "the user's clicks sent the agent something");
    assert_eq!(reviewed.iter().filter(|k| k.starts_with("user/")).count(), 1, "one user message: {reviewed:?}");
    let (clicked, a) = kinds(("", &row_cmd(1, "dismiss")));
    assert_eq!(rows(&a)[0]["state"], "dismissed", "{:?}", rows(&a));
    assert_eq!(clicked, plain, "the user's clicks sent the agent something");
    assert_eq!(clicked.iter().filter(|k| k.starts_with("user/")).count(), 1, "one user message: {clicked:?}");
}

#[test]
fn a_second_proposal_while_one_waits_is_counted_on_the_row_and_not_shown() {
    let e = claude(json!([[propose(proposal("staging-api"), 41), propose(proposal("other-api"), 42), propose(proposal("third-api"), 43), {"text": "done"}]]));
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    for id in 41..=43 {
        assert_taken(&e, id);
    }
    let a = state(&e, "a.json");
    let pr = propose_of(&a);
    assert_eq!((pr["taken"].clone(), pr["shown"].clone(), pr["dropped"].clone()), (json!(3), json!(1), json!(2)), "{pr}");
    let r = rows(&a);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!((r[0]["facts"]["name"].clone(), r[0]["more"].clone(), r[0]["moreText"].clone()), (json!("staging-api"), json!(2), json!("2 more proposals were not shown.")), "the first stays: {r:?}");
    assert_eq!(p::more_text(1).as_deref(), Some(p::ONE_MORE));
    no_record(&e, &a);
}

#[test]
fn after_a_dismiss_later_proposals_of_the_turn_are_not_shown() {
    let t0 = json!([propose(proposal("staging-api"), 41), sleep(4000), propose(proposal("other-api"), 42), {"text": "a"}]);
    let t1 = json!([propose(proposal("third-api"), 43), {"text": "b"}]);
    let e = claude(json!([t0, t1]));
    let s = format!(
        "{OPEN_CLAUDE}{}wait-for 20000 /vault/propose/shown == 1\n{}{}{}{}{}{}",
        submit("one"),
        row_cmd(1, "dismiss"),
        turn_done(0),
        dump(&e, "b.json"),
        submit("two"),
        turn_done(1),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    for id in 41..=43 {
        assert_taken(&e, id);
    }
    let b = state(&e, "b.json");
    assert_eq!((propose_of(&b)["shown"].clone(), propose_of(&b)["dropped"].clone()), (json!(1), json!(1)), "{}", propose_of(&b));
    let r = rows(&b);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!((r[0]["state"].clone(), r[0]["facts"].clone(), r[0]["more"].clone()), (json!("dismissed"), Value::Null, json!(0)), "the proposal's data is dropped: {r:?}");
    // a later turn shows one again
    let a = state(&e, "a.json");
    assert_eq!(propose_of(&a)["shown"], 2, "{}", propose_of(&a));
    assert_eq!(rows(&a)[1]["state"], "waiting");
}

#[test]
fn the_fourth_shown_of_a_turn_is_dropped_and_the_eleventh_call_is_rate_limited() {
    let mut steps = vec![propose(proposal("staging-api"), 41), sleep(4000), propose(proposal("api-two"), 42), sleep(4000), propose(proposal("api-three"), 43), sleep(4000), propose(proposal("api-four"), 44)];
    for id in 45..=51 {
        steps.push(propose(proposal("api-more"), id));
    }
    steps.push(json!({"text": "done"}));
    let e = claude(json!([steps]));
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}wait-for 20000 /vault/propose/shown == 1\n{}wait-for 20000 /vault/propose/shown == 2\n{}wait-for 20000 /vault/propose/shown == 3\n{}{}settle\n{}",
        row_cmd(1, "review"),
        row_cmd(2, "review"),
        row_cmd(3, "review"),
        turn_done(0),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    for id in 41..=50 {
        assert_taken(&e, id);
    }
    assert_refused(&e, 51, Refused::RateLimited);
    assert_eq!((Refused::RateLimited.code(), Refused::RateLimited.sentence()), ("rate_limited", p::RATE_LIMITED));
    assert_eq!(p::RATE_LIMITED, "too many proposals in this turn; nothing was shown");
    let a = state(&e, "a.json");
    let pr = propose_of(&a);
    assert_eq!((pr["taken"].clone(), pr["shown"].clone(), pr["dropped"].clone(), pr["rateLimited"].clone()), (json!(10), json!(3), json!(7), json!(1)), "{pr}");
    assert_eq!(rows(&a).len(), 3);
    assert_eq!(p::MAX_SHOWN_PER_TURN, 3);
    assert_eq!(p::MAX_CALLS_PER_TURN, 10);
    no_record(&e, &a);
}

#[test]
fn refused_proposals_count_toward_the_turns_ten() {
    let mut steps: Vec<Value> = (41..=50).map(|id| propose(proposal("Bad Name"), id)).collect();
    steps.push(propose(proposal("staging-api"), 51));
    steps.push(json!({"text": "done"}));
    let e = claude(json!([steps]));
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    for id in 41..=50 {
        assert_refused(&e, id, Refused::Name);
    }
    assert_refused(&e, 51, Refused::RateLimited);
    let a = state(&e, "a.json");
    let pr = propose_of(&a);
    assert_eq!((pr["taken"].clone(), pr["shown"].clone(), pr["refused"].clone(), pr["rateLimited"].clone()), (json!(0), json!(0), json!(10), json!(1)), "{pr}");
    assert!(rows(&a).is_empty(), "no refusal leaves a row");
    // no row of any kind: no notice, no error
    assert_eq!(extras_but_stops(&a), Vec::<String>::new(), "a refusal left a row in the chat");
    no_record(&e, &a);
}

/// Through the address: a `GET`, a query, a header the route does not take, a body that is no
/// JSON object, and more of them: refused proposals, each counted in the turn's ten (the 11th
/// call, a good proposal, is `rate_limited`); no `fetch` row, no call record, no call log line.
#[test]
fn a_malformed_proposal_request_leaves_no_row_and_counts_toward_the_turn() {
    let ct = json!([["Content-Type", "application/json"]]);
    let body = proposal("staging-api").to_string();
    let mut steps = vec![
        raw_propose("GET", "/_propose", json!([]), None),
        raw_propose("POST", "/_propose?x=1", ct.clone(), Some(&body)),
        raw_propose("POST", "/_propose", json!([["Content-Type", "application/json"], ["X-Api-Key", "k"]]), Some(&body)),
        raw_propose("POST", "/_propose", ct.clone(), Some("[]")),
    ];
    for _ in 0..6 {
        steps.push(raw_propose("POST", "/_propose", ct.clone(), Some("{")));
    }
    steps.push(post_propose(&body));
    steps.push(json!({"text": "done"}));
    let e = claude(json!([steps]));
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 11, "{r:?}");
    let want = [(405, Refused::Method), (400, Refused::Query), (400, Refused::Headers), (400, Refused::Body)];
    for (i, (status, why)) in want.iter().enumerate() {
        assert_eq!(refused_http(&r[i]), (*status, why.code().to_string(), why.sentence().to_string()), "{}", r[i]);
    }
    for x in &r[4..10] {
        assert_eq!(refused_http(x), (400, "bad_request".to_string(), Refused::Body.sentence().to_string()), "{x}");
    }
    assert_eq!(refused_http(&r[10]), (429, "rate_limited".to_string(), p::RATE_LIMITED.to_string()), "{}", r[10]);
    let a = state(&e, "a.json");
    let pr = propose_of(&a);
    assert_eq!((pr["refused"].clone(), pr["rateLimited"].clone(), pr["taken"].clone(), pr["local"].clone()), (json!(10), json!(1), json!(0), json!(11)), "{pr}");
    assert!(rows(&a).is_empty());
    no_record(&e, &a);
}

/// A refused proposal leaves none of its text anywhere Ferrum writes or paints: the dump, every
/// painted text, the notifications, the app's log. (The fake's own log holds what it sent.)
#[test]
fn a_refused_proposal_leaves_none_of_its_text_anywhere() {
    let key = "zq7canaryQ2xV9pLmN4tR8sWkY1";
    let mut holds_key = proposal("staging-api");
    holds_key["address"] = json!(format!("{ORIGIN}/{key}"));
    let mut unknown = proposal("zq7needle-name");
    unknown["notes"] = json!("zq7needle use my real key here");
    let mut sentas = proposal("staging-api");
    sentas["sent_as"] = json!("zq7needle-scheme");
    let mut host = proposal("staging-api");
    host["address"] = json!("https://zq7needle.webhook.site/x");
    let e = claude(json!([[propose(holds_key, 41), propose(unknown, 42), propose(sentas, 43), propose(host, 44), {"text": "done"}]]));
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    assert_refused(&e, 41, Refused::HoldsKey);
    for id in 42..=44 {
        let (v, err) = tool_answer(&e, &json!(id)).unwrap();
        assert!(err, "{v}");
    }
    let a = state(&e, "a.json");
    assert_eq!(held_key_rows(&a), 1, "the key notice: {}", a["agent"]["extras"]);
    assert!(rows(&a).is_empty());
    // the key notice is the one row the four
    // refusals left
    let x = extras_but_stops(&a);
    assert_eq!(x.len(), 1, "{x:?}");
    assert!(x[0].contains(":Link {") && x[0].contains("proposed a key setup that Ferrum did not show"), "{x:?}");
    let needles = ["zq7canary", "zq7needle", "Q2xV9pLmN4tR8sWkY1", "webhook.site"];
    for (what, text) in [("the dump", std::fs::read_to_string(e.root.join("a.json")).unwrap_or_default()), ("the painted texts", std::fs::read_to_string(e.root.join("p.json")).unwrap_or_default()), ("the app's output", out.clone())] {
        for n in needles {
            assert!(!text.contains(n), "{what} holds a refused proposal's text");
        }
    }
    // the notifications are in the dump; the painted notice is Ferrum's fixed text
    assert!(std::fs::read_to_string(e.root.join("p.json")).unwrap_or_default().contains("proposed a key setup that Ferrum did not show"), "the notice was painted");
    no_record(&e, &a);
}

/// Every file under `d`.
fn files_under(d: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(files_under(&p));
        } else {
            out.push(p);
        }
    }
    out
}

/// A proposal request through the address with `header` besides `Content-Type`.
fn post_with_header(body: &str, header: [&str; 2]) -> Value {
    json!({"http": {"method": "POST", "path": "/_propose", "headers": [["Content-Type", "application/json"], header], "body": body}, "quiet": true})
}

/// A key in a credential-named header of the proposal request (a model's
/// `curl -H "Authorization: Bearer …"`) gets the user's key notice, once a chat. The agent's
/// answer is byte for byte the plain headers refusal's. Guard 1: no notice for a header not
/// named like a credential or a value of no key's shape; guard 2: none for the chat's own
/// address token. The header's value is in no log, dump, painted text, call log or history.
#[test]
fn a_key_in_a_credential_header_of_a_proposal_request_shows_the_notice_once() {
    const KEY: &str = "sk-zq7canary-Q2xV9pLmN4tR8sWkY1zB6cH3dF7gJ0aE5";
    let body = proposal("staging-api").to_string();
    let headers_refusal = (400, "bad_header".to_string(), Refused::Headers.sentence().to_string());
    // the guards: four plain headers refusals, no notice
    let guards = json!([
        post_with_header(&body, ["Authorization", "Bearer {TOKEN}"]),
        post_with_header(&body, ["traceparent", "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"]),
        post_with_header(&body, ["X-Request-Id", KEY]),
        post_with_header(&body, ["Authorization", "Bearer x"]),
        {"text": "done"}
    ]);
    let g = claude(json!([guards]));
    let (code, out) = run(&g, &one_turn(&g));
    assert_eq!(code, 0, "{out}");
    let plain = answers(&g);
    assert_eq!(plain.len(), 4, "{plain:?}");
    for a in &plain {
        assert_eq!(refused_http(a), headers_refusal, "{a}");
    }
    let a = state(&g, "a.json");
    assert_eq!((held_key_rows(&a), propose_of(&a)["notices"].clone(), propose_of(&a)["refused"].clone()), (0, json!(0), json!(4)), "no notice: {}", a["agent"]["extras"]);
    // a key: the notice once, the same answer
    let e = claude(json!([[post_with_header(&body, ["Authorization", &format!("Bearer {KEY}")]), post_with_header(&body, ["X-Api-Key", KEY]), {"text": "done"}]]));
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 2, "{r:?}");
    for x in &r {
        assert_eq!(x, &plain[0], "the agent's answer is the plain headers refusal, byte for byte");
    }
    let a = state(&e, "a.json");
    assert_eq!((held_key_rows(&a), propose_of(&a)["notices"].clone(), propose_of(&a)["refused"].clone()), (1, json!(1), json!(2)), "the notice once: {}", a["agent"]["extras"]);
    assert!(rows(&a).is_empty());
    no_record(&e, &a);
    // the value is nowhere Ferrum writes, paints or logs, and not in the agent's log
    for (what, text) in [("the app's output", out.clone()), ("the dump", std::fs::read_to_string(e.root.join("a.json")).unwrap_or_default()), ("the painted texts", std::fs::read_to_string(e.root.join("p.json")).unwrap_or_default()), ("the agent's log", std::fs::read_to_string(e.root.join("bin/claude.log")).unwrap_or_default())] {
        assert!(!text.contains("zq7canary"), "{what} holds the header's value");
    }
    for dir in [e.cfg.clone(), e.root.join("state")] {
        for f in files_under(&dir) {
            let t = std::fs::read(&f).unwrap_or_default();
            assert!(!t.windows(9).any(|w| w == b"zq7canary"), "{} holds the header's value", f.display());
        }
    }
}

#[test]
fn a_key_in_a_proposal_shows_the_notice_once_a_chat() {
    let mut credential = proposal("staging-api");
    credential["api_key"] = json!("x");
    let mut shaped = proposal("staging-api");
    shaped["header_name"] = json!("Authorization-sk-proj-abcdefgh12345678");
    // two chats, two processes: by the message's text
    let by = json!({"one": [propose(credential.clone(), 41), propose(shaped, 42), {"text": "a"}], "two": [propose(credential, 43), {"text": "b"}]});
    let e = env_claude(json!({"by_text": by, "unique_rids": true}));
    let s = format!("{OPEN_CLAUDE}{}{}{}{NEW_CHAT}{}wait-for 120000 /agent/conns/0/turns/1/running == false\nsettle\n{}", submit("one"), turn_done(0), dump(&e, "b.json"), submit("two"), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    for id in 41..=43 {
        assert_refused(&e, id, Refused::HoldsKey);
    }
    let b = state(&e, "b.json");
    assert_eq!((held_key_rows(&b), propose_of(&b)["notices"].clone()), (1, json!(1)), "once in the first chat: {}", b["agent"]["extras"]);
    let a = state(&e, "a.json");
    assert_eq!(propose_of(&a)["notices"], 2, "once more in the second chat: {}", propose_of(&a));
    assert_eq!(p::HELD_KEY_COMMAND, "vault.addKey");
    assert!(a["agent"]["extras"].to_string().contains("vault.addKey"), "its link runs Add key");
    assert!(rows(&a).is_empty());
}

#[test]
fn a_long_path_word_is_refused_without_the_key_notice() {
    let mut long = proposal("staging-api");
    long["address"] = json!(format!("{ORIGIN}/deployments/gpt4o-20240513"));
    assert_eq!(ferrum_vault::propose::check(long.as_object().unwrap()).err(), Some(Refused::LooksLong), "the fixture trips the piece rule only");
    let e = claude(json!([[propose(long, 41), {"text": "done"}]]));
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    // the key's sentence, as for a key: the agent cannot tell them apart
    assert_refused(&e, 41, Refused::LooksLong);
    assert_eq!(Refused::LooksLong.sentence(), Refused::HoldsKey.sentence());
    let a = state(&e, "a.json");
    assert_eq!((held_key_rows(&a), propose_of(&a)["notices"].clone(), propose_of(&a)["refused"].clone()), (0, json!(0), json!(1)), "no notice for a long word: {}", a["agent"]["extras"]);
    assert!(rows(&a).is_empty());
}

// ------------------------------------------------------------------ the address

const FAKE_CODEX: &str = env!("CARGO_BIN_EXE_ferrum-fake-codex");
const OPEN_CODEX: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/codex == \"ready\"\n";

fn codex(turns: Value) -> agent_env::Env {
    let e = agent_env::env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "codex"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(FAKE_CODEX, bin.join("codex")).unwrap();
    std::fs::write(bin.join("codex.json"), json!({"turns": turns, "log": true, "unique_threads": true}).to_string()).unwrap();
    e
}

fn codex_log(e: &agent_env::Env) -> Vec<Value> {
    std::fs::read_to_string(e.root.join("bin/codex.log")).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// Claude Code's `http` step and Codex's: `200` with the taken body, and the same row as the
/// tool makes (the agent's kind from the connection); no record of either.
#[test]
fn a_proposal_through_the_address_makes_the_same_row() {
    let body = proposal("staging-api").to_string();
    // Claude Code
    let e = claude(json!([[post_propose(&body), {"text": "done"}]]));
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(http_answer(&r[0]), (200, taken_body()), "{}", r[0]);
    assert_eq!(header(&r[0], "ferrum-vault"), None, "{}", r[0]);
    let a = state(&e, "a.json");
    let rs = rows(&a);
    assert_eq!(rs.len(), 1, "{rs:?}");
    assert_eq!((rs[0]["title"].clone(), rs[0]["facts"]["name"].clone(), rs[0]["state"].clone()), (json!("Claude Code proposes a key"), json!("staging-api"), json!("waiting")));
    assert_eq!(propose_of(&a)["local"], 1);
    no_record(&e, &a);
    // Codex
    let e = codex(json!([[post_propose(&body), {"text": "done"}]]));
    let out_file = e.root.join("vault-url.txt").to_string_lossy().into_owned();
    let s = format!("{OPEN_CODEX}{SUBMIT}{}settle\n{}", turn_done(0), dump(&e, "a.json"));
    let (code, out) = run_vault_env(&e, &s, &[("FAKE_CODEX_VAULT_URL_OUT", &out_file)]);
    assert_eq!(code, 0, "{out}");
    let r: Vec<Value> = codex_log(&e).into_iter().filter_map(|v| v.get("http").cloned()).collect();
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(http_answer(&r[0]), (200, taken_body()), "{}", r[0]);
    let a = state(&e, "a.json");
    let rs = rows(&a);
    assert_eq!(rs.len(), 1, "{rs:?}");
    assert_eq!((rs[0]["title"].clone(), rs[0]["agent"].clone()), (json!("Codex proposes a key"), json!("Codex")), "{rs:?}");
    no_record(&e, &a);
}

/// The door first, for both doors: Vault off, a hosted collaboration
/// session, an Agent Mode window without Vault in Agent Mode, and for the address the project's
/// Claude settings loaded: the door's own sentence, no row, no count. (An untrusted folder runs
/// no agent at all: revoking trust stops every agent, so no call reaches the door then.)
#[test]
fn a_closed_door_refuses_a_proposal_with_the_doors_sentence_and_makes_no_row() {
    let closed = |a: &Value| {
        let pr = propose_of(a);
        assert_eq!((pr["taken"].clone(), pr["refused"].clone(), pr["rateLimited"].clone(), pr["turns"].clone()), (json!(0), json!(0), json!(0), json!(0)), "a door's refusal is no proposal's: {pr}");
        assert!(rows(a).is_empty(), "{:?}", rows(a));
    };
    // Vault off
    let e = claude(json!([[{"text": "a"}], [propose(proposal("staging-api"), 42), {"text": "b"}]]));
    let settings = json!({"ferrum.agent.defaultAgent": "claude-code", "ferrum.features.vault": false});
    let s = format!("{OPEN_CLAUDE}{}{}write-file {} {settings}\nwait-state 10000 /features/vault/on false\n{}{}{}", submit("one"), turn_done(0), e.cfg.join("settings.json").display(), submit("two"), turn_done(1), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(rpc_error_of(&e, 42), ferrum_vault::hub::VAULT_OFF);
    closed(&state(&e, "a.json"));

    // a hosted collaboration session
    let e = claude(json!([[{"text": "a"}], [propose(proposal("staging-api"), 42), {"text": "b"}]]));
    let link = e.root.join("link.txt");
    let s = format!("{OPEN_CLAUDE}{}{}cmd ferrum.collab.start {{\"linkFile\": \"{}\"}}\nwait-for 20000 /collab/role == \"host\"\n{}{}{}", submit("one"), turn_done(0), link.display(), submit("two"), turn_done(1), dump(&e, "a.json"));
    let (code, out) = run_with(&e, &s, &[("FERRUM_TEST_COLLAB", "1")]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(rpc_error_of(&e, 42), ferrum_vault::hub::NOT_AVAILABLE);
    closed(&state(&e, "a.json"));

    // an Agent Mode window, Vault in Agent Mode off
    let by = json!({"first": [{"text": "a"}], "again": [propose(proposal("staging-api"), 42), {"text": "b"}]});
    let e = env_claude(json!({"by_text": by, "unique_rids": true}));
    let s = format!("{OPEN_CLAUDE}{}{}cmd ferrum.mode.agent\nwait-for 10000 /mode == \"agent\"\n{}{}{}", submit("first"), turn_done(0), submit("again"), turn_done(1), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(rpc_error_of(&e, 42), ferrum_vault::hub::IN_AGENT_MODE);
    closed(&state(&e, "a.json"));

    // the address while the folder loads the project's Claude settings
    let body = proposal("staging-api").to_string();
    let e = claude(json!([[{"text": "a"}], [post_propose(&body), {"text": "b"}]]));
    let skills_on = "cmd workbench.view.agentCustomizations\nwait-for 15000 /agent/customize/scanned == true\nwait-for 15000 /agent/customize/scanning == false\ncmd agentCustomizations.projectSkillsOn\nwait-for 5000 /modal != null\nadvance 500\nkey tab\nkey enter\nwait-for 5000 /modal == null\nwait-for 5000 /agent/customize/ctx/loadsProjectSkills == true\nsettle\n";
    let s = format!("{OPEN_CLAUDE}{}{}{skills_on}cmd workbench.action.chat.open\nsettle\n{}{}settle\n{}", submit("one"), turn_done(0), submit("two"), turn_done(1), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(refused_http(&r[0]), (403, "denied".to_string(), ferrum_vault::hub::PROJECT_SETTINGS.to_string()), "{}", r[0]);
    closed(&state(&e, "a.json"));
}

/// A process the agent left running posts a proposal after the turn ended: the no-turn
/// refusal, no row, no count.
#[test]
fn a_proposal_through_the_address_between_turns_is_refused() {
    let result = json!({"emit": {"type": "result", "subtype": "success", "is_error": false, "result": "", "session_id": "$SID"}});
    let body = proposal("staging-api").to_string();
    let e = claude(json!([[{"text": "a"}, result, sleep(1500), post_propose(&body)]]));
    let s = format!("{OPEN_CLAUDE}{SUBMIT}{}wait 4000\nsettle\n{}", turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(refused_http(&r[0]), (403, "denied".to_string(), ferrum::vault::endpoint::NO_TURN.to_string()), "{}", r[0]);
    let a = state(&e, "a.json");
    assert!(rows(&a).is_empty());
    assert_eq!((propose_of(&a)["taken"].clone(), propose_of(&a)["refused"].clone()), (json!(0), json!(0)), "{}", propose_of(&a));
}

/// A vault that exists, locked: the proposal is taken and shown; no service starts, no key
/// store is read.
#[test]
fn a_proposal_with_the_vault_locked_starts_no_service_and_reads_no_key_store() {
    let e = claude(json!([[propose(proposal("staging-api"), 41), {"text": "done"}]]));
    seed_vault(&e.cfg, &[], &[], &[]);
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    assert_taken(&e, 41);
    let a = state(&e, "a.json");
    assert_eq!(rows(&a).len(), 1);
    assert_eq!((a["vault"]["started"].clone(), a["vault"]["events"].clone(), a["vault"]["keyStore"].clone()), (json!(false), json!(0), Value::Null), "no service: {}", a["vault"]);
    assert_eq!(a["vault"]["osKeyStoreCalls"], 0);
    no_record(&e, &a);
}

/// The same proposals, with and without a key of that name at that host in the open vault:
/// equal answers, in the same order.
#[test]
fn the_answer_does_not_depend_on_the_users_keys() {
    let results = |with_key: bool| -> Vec<Value> {
        let e = claude(json!([[propose(proposal("staging-api"), 41), propose(proposal("other-api"), 42), {"text": "done"}]]));
        if with_key {
            let t = quick_template("staging-api", &format!("{ORIGIN}/public/v1"), Auth::Header { header: "api-key".into(), prefix: None, value: "value".into() }, false).expect("a quick template");
            let f = folder(&e);
            seed_vault(&e.cfg, &[t], &[("staging-api/default", &[("value", "zq7canary-stored-0123456789abcdef")])], &[(f.as_str(), "staging-api")]);
        } else {
            seed_vault(&e.cfg, &[], &[], &[]);
        }
        let s = format!("{}{}", unlock_lines(), one_turn(&e));
        let (code, out) = run(&e, &s);
        assert_eq!(code, 0, "{out}");
        let a = state(&e, "a.json");
        assert_eq!(a["vault"]["file"]["state"], "open");
        assert_eq!(a["vault"]["counts"]["templates"], if with_key { 1 } else { 0 });
        let log = std::fs::read_to_string(e.root.join("bin/claude.log")).unwrap_or_default();
        assert!(!log.contains("zq7canary"), "a stored key reached the agent");
        // the answers in the order the agent got them
        // (the tool results only: the handshake's answers list the tools, the same in both)
        claude_log(&e).into_iter().filter_map(|v| v.get("in").cloned()).filter(|m| m["type"] == "control_response").filter_map(|m| m.pointer("/response/response/mcp_response/result").cloned()).filter(|r| r.get("content").is_some()).collect()
    };
    let with = results(true);
    let without = results(false);
    assert_eq!(with.len(), 2, "{with:?}");
    assert_eq!(with, without, "the answers depend on the user's keys");
}

#[test]
fn dismiss_drops_the_proposal_and_review_then_opens_nothing() {
    // (after Dismiss the row has no Review button; the click lands where
    // it was painted, as a run of the same chat painted it)
    let e = claude(json!([[propose(proposal("staging-api"), 41), {"text": "done"}]]));
    let (code, out) = run(&e, &format!("{OPEN_CLAUDE}{SUBMIT}{}settle\n{}", turn_done(0), dump(&e, "w.json")));
    assert_eq!(code, 0, "{out}");
    let at = state(&e, "w.json")["agent"]["view"]["forge"]["proposals"]["1"]["review"].as_array().cloned().expect("the row's Review was painted");
    let (x, y) = (at[0].as_f64().unwrap() + at[2].as_f64().unwrap() / 2.0, at[1].as_f64().unwrap() + at[3].as_f64().unwrap() / 2.0);
    let e = claude(json!([[propose(proposal("staging-api"), 41), {"text": "done"}]]));
    let s = format!("{OPEN_CLAUDE}{SUBMIT}{}{}settle\nadvance 500\nclick {x} {y}\nsettle\n{}", turn_done(0), row_cmd(1, "dismiss"), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert!(a["agent"]["view"]["forge"]["proposals"]["1"]["review"].is_null(), "no Review after Dismiss");
    let r = rows(&a);
    assert_eq!((r[0]["state"].clone(), r[0]["facts"].clone()), (json!("dismissed"), Value::Null), "{r:?}");
    assert!(a["vault"]["quick"].is_null(), "nothing opens: {}", a["vault"]["quick"]);
    assert_eq!(a["vault"]["started"], false);
    assert_eq!((p::DISMISSED, p::OPENED, p::OPEN_AGAIN, p::REVIEW, p::DISMISS), ("Dismissed", "Opened in Add key", "Open again", "Review in Add key\u{2026}", "Dismiss"));
}

/// The door is checked again at the click: a collaboration session hosted since the proposal
/// came closes it; the row says so and nothing opens. Open again checks it too.
#[test]
fn review_checks_the_door_again() {
    let e = claude(json!([[propose(proposal("staging-api"), 41), propose(proposal("other-api"), 42), {"text": "done"}]]));
    let link = e.root.join("link.txt");
    // the row reviewed while the door is open, then the door closed, then Open again
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}{}{}wait-for 5000 /vault/quick != null\n{}cmd ferrum.collab.start {{\"linkFile\": \"{}\"}}\nwait-for 20000 /collab/role == \"host\"\n{}settle\n{}",
        turn_done(0),
        row_cmd(1, "review"),
        dump(&e, "b.json"),
        link.display(),
        row_cmd(1, "openAgain"),
        dump(&e, "a.json")
    );
    let (code, out) = run_with(&e, &s, &[("FERRUM_TEST_COLLAB", "1")]);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert_eq!((rows(&b)[0]["state"].clone(), rows(&b)[0]["noDoor"].clone()), (json!("opened"), json!(false)), "{:?}", rows(&b));
    let a = state(&e, "a.json");
    assert_eq!(rows(&a)[0]["noDoor"], true, "Open again found the door closed: {:?}", rows(&a));
    assert_eq!(p::NO_DOOR, "Vault cannot be used in this window now.");

    // Review of a waiting row while the door is closed: nothing opens
    let e = claude(json!([[propose(proposal("staging-api"), 41), {"text": "done"}]]));
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}{}cmd ferrum.collab.start {{\"linkFile\": \"{}\"}}\nwait-for 20000 /collab/role == \"host\"\n{}settle\n{}",
        turn_done(0),
        link.display(),
        row_cmd(1, "review"),
        dump(&e, "a.json")
    );
    let (code, out) = run_with(&e, &s, &[("FERRUM_TEST_COLLAB", "1")]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!((rows(&a)[0]["state"].clone(), rows(&a)[0]["noDoor"].clone()), (json!("waiting"), json!(true)), "{:?}", rows(&a));
    assert!(a["vault"]["quick"].is_null(), "nothing opens: {}", a["vault"]["quick"]);
}

#[test]
fn nothing_wakes_while_a_row_waits() {
    let e = claude(json!([[propose(proposal("staging-api"), 41), {"text": "done"}]]));
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}{}wait-for 20000 /agent/conns/0/turns/0/scanned == true\nwait-for 20000 /timers == []\nsettle\nwait 500\nblur\nwait 300\n{}wait 3000\n{}",
        turn_done(0),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(rows(&a)[0]["state"], "waiting");
    assert_eq!(a["wakes"], b["wakes"], "a waiting row woke the UI");
    assert_eq!(a["timers"], b["timers"], "no timer armed while idle: {}", b["timers"]);
}

/// The note's propose sentence (`VAULT_NOTE_PROPOSE`), last, only for a chat that has the
/// address and not the hub's tools: Codex, and Claude Code with the hub not attached; never for
/// Claude Code with the hub's tools (it has `propose_connection`).
#[test]
fn the_propose_sentence_is_in_the_note_only_without_the_hubs_tools() {
    let sentence = ferrum_agent::runtime::VAULT_NOTE_PROPOSE;
    let notes = |e: &agent_env::Env| -> Vec<String> {
        claude_log(e)
            .iter()
            .filter_map(|v| v.get("argv").and_then(Value::as_array).cloned())
            .flat_map(|a| a.into_iter().filter_map(|x| x.as_str().and_then(|s| s.strip_prefix("--append-system-prompt=")).map(str::to_string)).collect::<Vec<_>>())
            .collect()
    };
    // with the hub
    let e = claude(json!([[{"text": "hi"}]]));
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let n = notes(&e);
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(n[0].contains(ferrum_agent::runtime::VAULT_NOTE_PREFER_TOOLS) && !n[0].contains(sentence) && !n[0].contains("_propose"), "{}", n[0]);
    // without the hub (the test-only switch of a debug build)
    let e = claude(json!([[{"text": "hi"}]]));
    let (code, out) = run_with(&e, &one_turn(&e), &[("FERRUM_TEST_VAULT_HUB_OFF", "1")]);
    assert_eq!(code, 0, "{out}");
    let n = notes(&e);
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(n[0].ends_with(sentence), "{}", n[0]);
    assert_eq!(n[0].matches(sentence).count(), 1);
    assert!(n[0].starts_with(ferrum::vault::endpoint::NOTE), "{}", n[0]);
    // Codex
    let e = codex(json!([[{"text": "hi"}]]));
    let out_file = e.root.join("vault-url.txt").to_string_lossy().into_owned();
    let s = format!("{OPEN_CODEX}{SUBMIT}{}{}", turn_done(0), dump(&e, "a.json"));
    let (code, out) = run_vault_env(&e, &s, &[("FAKE_CODEX_VAULT_URL_OUT", &out_file)]);
    assert_eq!(code, 0, "{out}");
    let starts: Vec<Value> = codex_log(&e).into_iter().filter(|v| v["method"] == "thread/start").map(|v| v["params"].clone()).collect();
    assert_eq!(starts.len(), 1, "{starts:?}");
    let note = starts[0]["developerInstructions"].as_str().unwrap_or_default();
    assert_eq!(note, format!("{}\n\n{sentence}", ferrum::vault::endpoint::NOTE), "{note}");
}

// ---- the user setting "Agents may propose keys" ----

/// Set `key` in the user's settings file of `e` (a temp config directory).
fn user_setting(e: &agent_env::Env, key: &str, value: Value) {
    let path = e.cfg.join("settings.json");
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    v[key] = value;
    std::fs::write(path, v.to_string()).unwrap();
}

/// Write the folder's `.vscode/settings.json` (a file an agent in the folder could write).
fn workspace_setting(e: &agent_env::Env, key: &str, value: Value) {
    std::fs::create_dir_all(e.ws.join(".vscode")).unwrap();
    std::fs::write(e.ws.join(".vscode/settings.json"), json!({ key: value }).to_string()).unwrap();
}

#[test]
fn with_the_setting_off_a_proposal_is_refused_counted_and_makes_no_row() {
    // ten good proposals, a key-shaped one among them (no notice either), then the 11th
    let mut steps: Vec<Value> = (41..=49).map(|id| propose(proposal("staging-api"), id)).collect();
    steps.push(propose(json!({"name": "staging-api", "address": "https://api.example.com/v1", "sent_as": "bearer", "token": "sk-zq7canary-Q2xV9pLmN4tR8sWkY1zB6cH3dF7gJ0aE5"}), 50));
    steps.push(propose(proposal("staging-api"), 51));
    steps.push(json!({"text": "done"}));
    let e = claude(json!([steps]));
    user_setting(&e, p::PROPOSE_SETTING, json!(false));
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    for id in 41..=50 {
        assert_refused(&e, id, Refused::TurnedOff);
    }
    // counted: the 11th is the limit's answer, not the setting's
    assert_refused(&e, 51, Refused::RateLimited);
    assert_eq!((Refused::TurnedOff.code(), Refused::TurnedOff.sentence()), ("denied", "the user turned key proposals off in Ferrum; nothing was shown"));
    let a = state(&e, "a.json");
    let pr = propose_of(&a);
    assert_eq!((pr["taken"].clone(), pr["shown"].clone(), pr["refused"].clone(), pr["rateLimited"].clone()), (json!(0), json!(0), json!(10), json!(1)), "{pr}");
    assert!(rows(&a).is_empty(), "no row");
    assert_eq!(extras_but_stops(&a), Vec::<String>::new(), "no row and no notice in the chat");
    assert_eq!(held_key_rows(&a), 0);
    no_record(&e, &a);
}

#[test]
fn the_setting_is_on_by_default() {
    const { assert!(p::PROPOSE_DEFAULT) };
    assert_eq!(p::PROPOSE_SETTING, "ferrum.vault.agentsProposeKeys");
    let e = claude(json!([[propose(proposal("staging-api"), 41), {"text": "done"}]]));
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    assert_taken(&e, 41);
    assert_eq!(rows(&state(&e, "a.json")).len(), 1);
}

#[test]
fn a_workspace_or_project_file_cannot_turn_proposals_on_or_off() {
    // the user turned it off; the folder's file says on: still off
    let e = claude(json!([[propose(proposal("staging-api"), 41), {"text": "done"}]]));
    user_setting(&e, p::PROPOSE_SETTING, json!(false));
    workspace_setting(&e, p::PROPOSE_SETTING, json!(true));
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    assert_refused(&e, 41, Refused::TurnedOff);
    assert!(rows(&state(&e, "a.json")).is_empty());
    // the user left it on; the folder's file says off: still on
    let e = claude(json!([[propose(proposal("staging-api"), 41), {"text": "done"}]]));
    workspace_setting(&e, p::PROPOSE_SETTING, json!(false));
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    assert_taken(&e, 41);
    assert_eq!(rows(&state(&e, "a.json")).len(), 1);
    // the key is user-only for the trust code too
    assert!(ferrum::trust::USER_ONLY_KEYS.iter().any(|k| p::PROPOSE_SETTING.starts_with(k)));
}
