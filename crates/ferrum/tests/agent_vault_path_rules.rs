//! A key's path rules, as a chat's agent meets them through both of Ferrum's doors: the
//! `fetch` tool and the local address. The real `ferrum` in scripted headless mode, the fake
//! `claude` calling the tool and making real HTTP requests to the address in its own
//! `FERRUM_VAULT_URL`, every service a `ferrum_vault::fake_http::FakeServer` on `127.0.0.1`.
//! `HOME` is the test's own directory.
#![cfg(unix)]

#[path = "agent_env/mod.rs"]
mod agent_env;
#[path = "agent_vault_env/mod.rs"]
mod agent_vault_env;

use agent_env::{dump, state, turn_done};
use agent_vault_env::*;
use ferrum_vault::engine::path_rules::{PathRule, Then};
use ferrum_vault::fake_http::{FakeServer, Script};
use ferrum_vault::model::{Auth, Template};
use serde_json::{Value, json};

const NAME: &str = "staging-api";
const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"use staging-api\"}\n";
/// A blocked path's answer through the tool, and through the local address (which names no
/// connection in a refusal).
const BLOCKED: &str = "this path is not allowed for staging-api/default; nothing was sent";
const BLOCKED_AT_THE_ADDRESS: &str = "that path is not allowed for this connection; nothing was sent";
const NOT_APPROVED: &str = "the user did not approve this request in Ferrum; nothing was sent";

/// The quick key `staging-api` at `<origin>/api` (Bearer), reads allowed, with rules: any
/// customer may be read without a card, everything under `/admin` is refused.
fn key_with_rules(origin: &str) -> Template {
    let mut t = ferrum_vault::model::quick_template(NAME, &format!("{origin}/api"), Auth::Bearer { token: "token".into() }, true).expect("a quick template");
    t.limits.per_second = 100;
    t.limits.concurrent = 8;
    t.path_rules = vec![PathRule::new("GET", "/customers/*", Then::Allow), PathRule::new("*", "/admin/**", Then::Block)];
    t
}

fn setup(turns: Value, origin: &str) -> agent_env::Env {
    let e = env_claude(json!({ "turns": turns, "unique_rids": true }));
    let k = canary(1).0;
    let f = folder(&e);
    let keys: &[(&str, &[(&str, &str)])] = &[("staging-api/default", &[("token", k.as_str())])];
    seed_vault(&e.cfg, &[key_with_rules(origin)], keys, &[(f.as_str(), NAME)]);
    e
}

/// An `http` step of the fake: `method` on `$FERRUM_VAULT_URL<path>`, its answer only logged.
fn http(method: &str, path: &str) -> Value {
    json!({"http": {"method": method, "path": path}, "quiet": true})
}

/// A `fetch` tool call of the fake, its answer only logged.
fn fetch(id: u64, method: &str, path: &str) -> Value {
    json!({"mcp_call": {"name": "fetch", "arguments": {"connection": NAME, "method": method, "path": path}}, "id": id, "quiet": true})
}

fn run(e: &agent_env::Env, script: &str) -> (i32, String) {
    let out = e.root.join("vault-url.txt").to_string_lossy().into_owned();
    run_vault_env(e, script, &[("FAKE_CLAUDE_VAULT_URL_OUT", &out)])
}

/// The answers the fake logged to its `http` steps, in order.
fn answers(e: &agent_env::Env) -> Vec<Value> {
    claude_log(e).into_iter().filter_map(|v| v.get("http").cloned()).collect()
}

fn status(a: &Value) -> u64 {
    a["status"].as_u64().unwrap_or_else(|| panic!("no status: {a}"))
}

/// The refusal's `{"ferrum_error": {code, message}}`.
fn refusal(a: &Value) -> (String, String) {
    let v: Value = serde_json::from_str(a["body"].as_str().unwrap_or("")).unwrap_or_else(|_| panic!("not a refusal: {a}"));
    (v["ferrum_error"]["code"].as_str().unwrap_or("?").to_string(), v["ferrum_error"]["message"].as_str().unwrap_or("?").to_string())
}

/// The tool's refusal: `{"error": {code, message}}`.
fn tool_refusal(e: &agent_env::Env, id: u64) -> (String, String) {
    let (v, is_error) = tool_answer(e, &json!(id)).expect("the tool's answer");
    assert!(is_error, "{v}");
    (v["error"]["code"].as_str().unwrap_or("?").to_string(), v["error"]["message"].as_str().unwrap_or("?").to_string())
}

fn call_log(e: &agent_env::Env) -> String {
    std::fs::read_to_string(e.cfg.join("vault/log/staging-api.jsonl")).unwrap_or_default()
}

/// A path a rule allows runs through both doors, and a path a rule blocks is refused by both
/// with the same code, no card and nothing sent.
#[test]
fn an_allowed_path_runs_and_a_blocked_one_is_refused_through_both_doors() {
    let srv = FakeServer::start(Script::default()).expect("the fake server");
    let turn = json!([[
        fetch(41, "GET", "/customers/7"),
        http("GET", "/staging-api/customers/7"),
        fetch(42, "GET", "/admin/keys"),
        http("GET", "/staging-api/admin/keys"),
        fetch(43, "POST", "/admin/keys"),
        http("GET", "/staging-api/Admin/keys.json"),
        {"text": "done"}
    ]]);
    let e = setup(turn, &srv.origin());
    let script = format!("{}{OPEN_CLAUDE}{SUBMIT}{}settle\n{}", unlock_lines(), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &script);
    assert_eq!(code, 0, "{out}");
    let (v, is_error) = tool_answer(&e, &json!(41)).expect("the tool's answer");
    assert!(!is_error && v["status"] == 200, "the allowed read through the tool: {v}");
    let r = answers(&e);
    assert_eq!(r.len(), 3, "{r:?}");
    assert_eq!(status(&r[0]), 200, "the allowed read through the address: {}", r[0]);
    let want = ("not_allowed".to_string(), BLOCKED.to_string());
    assert_eq!(tool_refusal(&e, 42), want);
    assert_eq!(tool_refusal(&e, 43), want, "a write to a blocked path is refused without a card");
    let at_the_address = ("not_allowed".to_string(), BLOCKED_AT_THE_ADDRESS.to_string());
    assert_eq!(refusal(&r[1]), at_the_address);
    assert_eq!(refusal(&r[2]), at_the_address, "another spelling of a blocked path gets the same answer");
    let got = srv.requests();
    assert_eq!(got.len(), 2, "only the two allowed reads reached the service");
    assert!(got.iter().all(|q| q.target == "/api/customers/7"), "{got:?}");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["hub"]["waiting"], 0, "no card for any of them: {}", a["vault"]["hub"]);
    let log = call_log(&e);
    assert_eq!(log.matches("allowed by path rule").count(), 2, "{log}");
    assert_eq!(log.matches("blocked by path rule").count(), 4, "{log}");
}

/// A read that no rule allows waits for the user, though reads are allowed for the key.
#[test]
fn a_read_no_rule_allows_waits_for_the_user_s_card() {
    let srv = FakeServer::start(Script::default()).expect("the fake server");
    let e = setup(json!([[{"http": {"method": "GET", "path": "/staging-api/orders"}}, {"text": "done"}]]), &srv.origin());
    let script = format!(
        "{}{OPEN_CLAUDE}{SUBMIT}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\ncmd agent.denyPermission {}\n{}",
        unlock_lines(),
        json!({"id": 1}),
        turn_done(0)
    );
    let (code, out) = run(&e, &script);
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(status(&r[0]), 403, "{}", r[0]);
    assert_eq!(refusal(&r[0]), ("denied".to_string(), NOT_APPROVED.to_string()));
    assert!(srv.requests().is_empty(), "nothing was sent");
    assert!(call_log(&e).contains("no path rule allows this read"), "{}", call_log(&e));
}

const PAST_GUARD: &str = "wait 100\nadvance 500\n";

fn card(a: &Value, i: usize) -> &Value {
    &a["agent"]["cards"][i]
}

fn texts(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

/// A read that no rule allows says so on its card and offers its path as a rule, the method
/// and the pattern whole on the button; the choice adds that rule, the next request of the
/// shape runs without a card, and a path a rule asks for says that and offers no rule.
#[test]
fn a_card_names_the_rule_it_adds_and_the_next_request_runs() {
    let srv = FakeServer::start(Script::default()).expect("the fake server");
    let turn = json!([[fetch(41, "GET", "/orders/7"), fetch(42, "GET", "/orders/8"), fetch(43, "GET", "/reports/export"), {"text": "done"}]]);
    let e = env_claude(json!({ "turns": turn, "unique_rids": true }));
    let k = canary(1).0;
    let f = folder(&e);
    let mut t = key_with_rules(&srv.origin());
    t.path_rules.push(PathRule::new("GET", "/reports/export", Then::Ask));
    let keys: &[(&str, &[(&str, &str)])] = &[("staging-api/default", &[("token", k.as_str())])];
    seed_vault(&e.cfg, &[t], keys, &[(f.as_str(), NAME)]);
    let waiting = "wait-for 20000 /vault/hub/waiting == 1\n";
    let script = format!(
        "{}{OPEN_CLAUDE}{SUBMIT}{waiting}wait-for 20000 /agent/cards >= 1\nsettle\n{PAST_GUARD}{}cmd agent.test.answer {}\nwait-for 20000 /agent/cards >= 2\n{waiting}settle\n{}cmd agent.denyPermission {}\n{}{}",
        unlock_lines(),
        dump(&e, "c.json"),
        json!({"id": 1, "option": 2}),
        dump(&e, "d.json"),
        json!({"id": 2}),
        turn_done(0),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &script);
    assert_eq!(code, 0, "{out}");
    let c = state(&e, "c.json");
    let first = card(&c, 0);
    let facts = texts(&first["facts"]);
    for want in ["No path rule allows this read", "Always Allow adds this path rule to staging-api: allow GET /orders/*", "Also allows every other path of this shape."] {
        assert!(facts.iter().any(|f| f == want), "{want}: {facts:?}");
    }
    assert_eq!(texts(&first["offered"]), ["Deny", "Allow Once", "Always Allow GET /orders/*"], "no reads grant, and the rule by its method and pattern");
    assert_eq!(texts(&first["kinds"]), ["Deny", "AllowOnce", "AllowPathAlways"]);
    let d = state(&e, "d.json");
    assert_eq!(card(&d, 0)["answer"], "Allowed and sent; path rule added", "{}", card(&d, 0));
    let second = card(&d, 1);
    let facts = texts(&second["facts"]);
    assert!(facts.iter().any(|f| f == "A path rule asks for this path"), "{facts:?}");
    assert!(!facts.iter().any(|f| f.starts_with("Always Allow adds") || f.starts_with("Also allows")), "{facts:?}");
    assert_eq!(texts(&second["offered"]), ["Deny", "Allow Once"]);
    // the approved request, then the next of its shape without a card; the denied one never
    let got: Vec<String> = srv.requests().into_iter().map(|q| q.target).collect();
    assert_eq!(got, ["/api/orders/7", "/api/orders/8"]);
    for id in [41, 42] {
        let (v, is_error) = tool_answer(&e, &json!(id)).expect("the tool's answer");
        assert!(!is_error && v["status"] == 200, "{id}: {v}");
    }
    assert_eq!(tool_refusal(&e, 43).0, "denied");
    // the key holds the rule, as the button named it
    let file: Value = serde_json::from_slice(&std::fs::read(e.cfg.join("vault/connections.json")).expect("connections.json")).expect("JSON");
    let rules = file["templates"][0]["path_rules"].as_array().cloned().unwrap_or_default();
    assert_eq!(rules.last(), Some(&json!({"method": "GET", "path": "/orders/*", "then": "allow"})), "{rules:?}");
    assert_eq!(rules.len(), 4);
    let log = call_log(&e);
    assert!(log.contains("approved by you (no path rule allows this read; path rule added)"), "{log}");
    assert_eq!(log.matches("allowed by path rule").count(), 1, "{log}");
    assert!(log.contains("denied by you (a path rule asks for this path)"), "{log}");
}

/// The rules of the key as the sealed copy holds them (the vault opened with the tests'
/// passphrase, after Ferrum ended).
fn sealed_rules(e: &agent_env::Env) -> Vec<PathRule> {
    use ferrum_vault::vault_file::{Unlock, VaultFile};
    let pass = ferrum_vault::secret::SecretValue::from_str_copy(PASS);
    let v = VaultFile::open(&e.cfg.join("vault"), Unlock::Passphrase(&pass)).expect("the vault opens");
    v.sealed().and_then(|s| s.templates.get(NAME)).map(|t| t.path_rules.clone()).unwrap_or_default()
}

/// The script up to the first card answered with its third button ("Always Allow" of the
/// path), `before` run while the card waits; then the turn's end and a dump to `a.json`.
fn always_allow_script(e: &agent_env::Env, before: &str) -> String {
    format!(
        "{}{OPEN_CLAUDE}{SUBMIT}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{PAST_GUARD}{before}cmd agent.test.answer {}\n{}settle\n{}",
        unlock_lines(),
        json!({"id": 1, "option": 2}),
        turn_done(0),
        dump(e, "a.json")
    )
}

/// A request that fails after the click leaves the rule the click stored: the card's last
/// line says the rule was added, whatever it says of the request.
#[test]
fn a_request_that_fails_after_the_click_still_says_the_rule_was_added() {
    let mut faults = Script::default();
    faults.faults.insert("staging".into(), ferrum_vault::fake_http::Fault { drop_after_send: true, ..Default::default() });
    let srv = FakeServer::start(faults).expect("the fake server");
    let turn = json!([[fetch(41, "GET", "/orders/7"), fetch(42, "GET", "/orders/8"), {"text": "done"}]]);
    let e = env_claude(json!({ "turns": turn, "unique_rids": true }));
    let k = canary(1).0;
    let f = folder(&e);
    let mut t = ferrum_vault::model::quick_template(NAME, &format!("{}/p/staging", srv.origin()), Auth::Bearer { token: "token".into() }, true).expect("a quick template");
    t.limits.per_second = 100;
    t.path_rules = vec![PathRule::new("GET", "/base", Then::Allow)];
    let keys: &[(&str, &[(&str, &str)])] = &[("staging-api/default", &[("token", k.as_str())])];
    seed_vault(&e.cfg, &[t], keys, &[(f.as_str(), NAME)]);
    let (code, out) = run(&e, &always_allow_script(&e, ""));
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let answer = card(&a, 0)["answer"].as_str().unwrap_or("").to_string();
    assert!(answer.starts_with("Allowed;") && answer.ends_with("; path rule added"), "{answer}");
    assert!(!answer.contains("once") && !answer.contains("and sent") && !answer.contains("not added"), "{answer}");
    let (v, is_error) = tool_answer(&e, &json!(41)).expect("the tool's answer");
    assert!(is_error, "the request failed: {v}");
    // the rule is in the sealed copy and in the file, and the next request of its shape got no card
    let want = PathRule::new("GET", "/orders/*", Then::Allow);
    assert_eq!(sealed_rules(&e).last(), Some(&want));
    let file: Value = serde_json::from_slice(&std::fs::read(e.cfg.join("vault/connections.json")).expect("connections.json")).expect("JSON");
    assert_eq!(file["templates"][0]["path_rules"].as_array().and_then(|r| r.last()), Some(&json!({"method": "GET", "path": "/orders/*", "then": "allow"})));
    assert_eq!(a["agent"]["cards"].as_array().map(Vec::len), Some(1), "one card: {}", a["agent"]["cards"]);
    let log = call_log(&e);
    assert!(log.contains("approved by you (no path rule allows this read; path rule added)"), "{log}");
    assert_eq!(log.matches("allowed by path rule").count(), 1, "{log}");
}

/// A rule another program writes into `connections.json` while the card waits is not one
/// Ferrum added: the click adds none, and the card does not say one was added.
#[test]
fn a_rule_planted_in_the_file_is_not_called_added() {
    let srv = FakeServer::start(Script::default()).expect("the fake server");
    let turn = json!([[fetch(41, "GET", "/orders/7"), {"text": "done"}]]);
    let e = setup(turn, &srv.origin());
    let path = e.cfg.join("vault/connections.json");
    let mut doc: Value = serde_json::from_slice(&std::fs::read(&path).expect("connections.json")).expect("JSON");
    doc["templates"][0]["path_rules"].as_array_mut().expect("the rules").push(json!({"method": "GET", "path": "/orders/*", "then": "allow"}));
    let planted = serde_json::to_string(&doc).expect("JSON");
    assert!(!planted.contains('\\') && !planted.contains('\n'), "one plain line for the script: {planted}");
    let before = format!("write-file {} {planted}\nsettle\n", path.display());
    let (code, out) = run(&e, &always_allow_script(&e, &before));
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "Allowed once and sent; the path rule was not added", "{}", card(&a, 0));
    let (v, is_error) = tool_answer(&e, &json!(41)).expect("the tool's answer");
    assert!(!is_error && v["status"] == 200, "sent once: {v}");
    assert_eq!(srv.requests().len(), 1);
    let sealed = sealed_rules(&e);
    assert_eq!(sealed.len(), 2, "the sealed copy holds the two rules it had: {sealed:?}");
    assert!(!sealed.iter().any(|r| r.path == "/orders/*"), "{sealed:?}");
    let log = call_log(&e);
    assert!(log.contains("approved by you (no path rule allows this read; no path rule added)"), "{log}");
}
