//! A chat's
//! agent reaches a quick key through Ferrum's local endpoint. The real `ferrum` in scripted
//! headless mode, the fake `claude` making real HTTP requests to the address in its own
//! `FERRUM_VAULT_URL` (its `http` steps), every service `ferrum_vault::fake_http::FakeServer`
//! on `127.0.0.1`. `HOME` is the test's own directory.
//!
//! The leak oracles: every form of the stored key (`agent_vault_env::needles`), and the chat's
//! token, which the fake writes to a file of the test's own (`FAKE_CLAUDE_VAULT_URL_OUT`) and
//! which must be nowhere else (the app has no test hook that fixes the token: its binary is built
//! without `ferrum-vault`'s test hooks).
#![cfg(unix)]

#[path = "agent_env/mod.rs"]
mod agent_env;
#[path = "agent_vault_env/mod.rs"]
mod agent_vault_env;

use agent_env::{dump, state, turn_done};
use agent_vault_env::*;
use ferrum_vault::fake_http::{FakeServer, Script};
use ferrum_vault::model::{Auth, Template};
use serde_json::{Value, json};

const NAME: &str = "staging-api";
const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"use staging-api\"}\n";
const NEW_CHAT: &str = "cmd workbench.action.chat.newChat {\"agent\": \"claude-code\"}\n"; // names the agent it gets
// (a request that needs a card waits on it; the tests below answer the card)

fn submit(text: &str) -> String {
    format!("cmd workbench.action.chat.submit {{\"text\": \"{text}\"}}\n")
}

/// The stored key: key pair 1's first half (the leak-oracle word in it).
fn key() -> String {
    canary(1).0
}

fn bearer() -> String {
    format!("Bearer {}", key())
}

fn server() -> FakeServer {
    FakeServer::start(Script::default()).expect("the fake server")
}

/// The quick key `staging-api` at `<origin>/api` (Bearer), reads allowed or asking; limits high
/// enough for a turn of 201 requests.
fn quick(origin: &str, reads_allow: bool) -> Template {
    let mut t = ferrum_vault::model::quick_template(NAME, &format!("{origin}/api"), Auth::Bearer { token: "token".into() }, reads_allow).expect("a quick template");
    t.limits.per_second = 100;
    t.limits.concurrent = 8;
    t
}

/// Claude Code playing `turns` (each a list of steps), the quick key on for `on` (the window's
/// folder when `None`).
fn setup(turns: Value, origin: &str, reads_allow: bool, on: Option<&str>) -> agent_env::Env {
    let e = env_claude(json!({ "turns": turns, "unique_rids": true }));
    let k = key();
    let f = on.map(str::to_string).unwrap_or_else(|| folder(&e));
    let keys: &[(&str, &[(&str, &str)])] = &[("staging-api/default", &[("token", k.as_str())])];
    seed_vault(&e.cfg, &[quick(origin, reads_allow)], keys, &[(f.as_str(), NAME)]);
    e
}

/// An `http` step of the fake: `method` on `$FERRUM_VAULT_URL<path>`.
fn http(method: &str, path: &str) -> Value {
    json!({"http": {"method": method, "path": path}})
}

/// [`http`] whose answer is only logged (not shown in the chat: a long body would push the
/// chat's rows off the painted screen).
fn quiet(method: &str, path: &str) -> Value {
    json!({"http": {"method": method, "path": path}, "quiet": true})
}

/// Each fake process: its arguments, and whether it had the variable (its two log lines paired
/// by the process id: processes started together log in any order).
fn processes(e: &agent_env::Env) -> Vec<(Vec<String>, bool)> {
    let log = claude_log(e);
    let pid = |v: &Value| v.get("pid").and_then(Value::as_u64);
    log.iter()
        .filter_map(|v| Some((v.get("argv")?.as_array()?, pid(v)?)))
        .map(|(a, p)| {
            let has = log.iter().filter(|v| pid(v) == Some(p)).filter_map(|v| v.get("env_names").and_then(Value::as_array)).any(|n| n.iter().any(|x| x == "FERRUM_VAULT_URL"));
            (a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(), has)
        })
        .collect()
}

/// Whether each chat process (not an inline one) had the variable.
fn chat_has_variable(e: &agent_env::Env) -> Vec<bool> {
    processes(e).into_iter().filter(|(a, _)| !a.iter().any(|x| x.contains("inline code editing"))).map(|(_, v)| v).collect()
}

fn http_with(method: &str, path: &str, headers: Value, body: Option<&str>) -> Value {
    let mut r = json!({"method": method, "path": path, "headers": headers});
    if let Some(b) = body {
        r["body"] = json!(b);
    }
    json!({ "http": r })
}

/// The variables of every run: the token oracle's file.
fn url_out(e: &agent_env::Env) -> String {
    e.root.join("vault-url.txt").to_string_lossy().into_owned()
}

fn run(e: &agent_env::Env, script: &str) -> (i32, String) {
    let out = url_out(e);
    run_vault_env(e, script, &[("FAKE_CLAUDE_VAULT_URL_OUT", &out)])
}

/// Unlock, open the chat, send one message, wait for the turn, paint and dump `a.json`.
fn one_turn(e: &agent_env::Env) -> String {
    format!("{}{OPEN_CLAUDE}{SUBMIT}{}settle\ndump-painted {}\n{}", unlock_lines(), turn_done(0), e.root.join("p.json").display(), dump(e, "a.json"))
}

/// The answers the fake logged to its `http` steps, in order.
fn answers(e: &agent_env::Env) -> Vec<Value> {
    claude_log(e).into_iter().filter_map(|v| v.get("http").cloned()).collect()
}

fn status(a: &Value) -> u64 {
    a["status"].as_u64().unwrap_or_else(|| panic!("no status: {a}"))
}

fn header<'a>(a: &'a Value, name: &str) -> Option<&'a str> {
    a["headers"].as_array()?.iter().find(|h| h[0].as_str().is_some_and(|k| k.eq_ignore_ascii_case(name))).and_then(|h| h[1].as_str())
}

/// The refusal's `{"ferrum_error": {code, message}}`.
fn refusal(a: &Value) -> (String, String) {
    let v: Value = serde_json::from_str(a["body"].as_str().unwrap_or("")).unwrap_or_else(|_| panic!("not a refusal: {a}"));
    assert_eq!(header(a, "ferrum-vault"), Some("refused"), "{a}");
    (v["ferrum_error"]["code"].as_str().unwrap_or("?").to_string(), v["ferrum_error"]["message"].as_str().unwrap_or("?").to_string())
}

/// The addresses the fake processes got (one per process), from the oracle's file.
fn urls(e: &agent_env::Env) -> Vec<String> {
    std::fs::read_to_string(url_out(e)).unwrap_or_default().lines().map(str::to_string).collect()
}

/// The tokens of [`urls`].
fn tokens(e: &agent_env::Env) -> Vec<String> {
    urls(e).iter().filter_map(|u| u.rsplit_once("/k/").map(|(_, t)| t.to_string())).collect()
}

/// Every file under `dir`.
fn files_under(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for x in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = x.path();
        if p.is_dir() {
            files_under(&p, out);
        } else {
            out.push(p);
        }
    }
}

/// No form of the key and no token in any file under the test's root (the fake's
/// log, the dumps, the call log, the history and transcripts, the settings, the home: whatever
/// the app writes), nor in the app's output. Not read: the oracle's own file, and the fake's
/// script (the test wrote a key into it on purpose).
fn nothing_leaked(e: &agent_env::Env, out: &str) {
    let auth = bearer();
    let n = needles(1, Some(&auth));
    let mut t: Vec<Vec<u8>> = tokens(e).into_iter().map(String::into_bytes).collect();
    t.retain(|x| x.len() == 43);
    let mut files = Vec::new();
    files_under(&e.root, &mut files);
    let skip = [e.root.join("vault-url.txt"), e.root.join("bin/claude.json")];
    let mut read = 0;
    for f in files.iter().filter(|f| !skip.contains(f)) {
        let bytes = std::fs::read(f).unwrap_or_default();
        read += 1;
        assert_eq!(found(&bytes, &n), None, "{} holds a key", f.display());
        assert_eq!(found(&bytes, &t), None, "{} holds a chat's token", f.display());
    }
    assert!(read >= 5, "the walk read {read} files");
    assert_eq!(found(out.as_bytes(), &n), None, "the app's output holds a key");
    assert_eq!(found(out.as_bytes(), &t), None, "the app's output holds a chat's token");
}

/// The painted tool rows of the chat on screen.
fn tool_rows(a: &Value) -> Vec<Value> {
    a["agent"]["view"]["forge"]["tools"].as_array().cloned().unwrap_or_default()
}

fn vault_rows(a: &Value) -> Vec<Value> {
    tool_rows(a).into_iter().filter(|t| t["kind"] == "vaultCall").collect()
}

fn endpoint_of(a: &Value) -> &Value {
    &a["vault"]["endpoint"]
}

fn hub_of(a: &Value) -> &Value {
    &a["vault"]["hub"]
}

/// The `--append-system-prompt` values the fake processes were started with.
fn notes(e: &agent_env::Env) -> Vec<String> {
    claude_log(e)
        .iter()
        .filter_map(|v| v.get("argv").and_then(Value::as_array).cloned())
        .flat_map(|a| a.into_iter().filter_map(|x| x.as_str().and_then(|s| s.strip_prefix("--append-system-prompt=")).map(str::to_string)).collect::<Vec<_>>())
        .collect()
}

// ------------------------------------------------------------------ the read through the door

#[test]
fn the_agent_reads_through_a_quick_key_and_never_holds_the_key() {
    let srv = server();
    let e = setup(json!([[quiet("GET", "/staging-api/echo?limit=10"), {"text": "done"}]]), &srv.origin(), true, None);
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let got = srv.requests();
    assert_eq!(got.len(), 1, "one request reached the service");
    assert_eq!(got[0].header("authorization"), Some(bearer().as_str()), "Ferrum added the key");
    assert!(got[0].target.starts_with("/api/echo?limit=10"), "{}", got[0].target);
    let r = answers(&e);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(status(&r[0]), 200, "{}", r[0]);
    assert_eq!(header(&r[0], "ferrum-vault"), Some("response"), "{}", r[0]);
    assert!(r[0]["body"].as_str().unwrap_or("").contains("method: GET"), "the body arrived: {}", r[0]);
    assert_eq!(chat_has_variable(&e), vec![true], "the chat's process had the variable");
    assert!(urls(&e).iter().all(|u| ferrum_agent::launchguard::vault_url_port(u).is_some()), "the address's shape");
    let a = state(&e, "a.json");
    let rows = vault_rows(&a);
    assert_eq!(rows.len(), 1, "Ferrum's row in the chat: {:?}", tool_rows(&a));
    assert_eq!((rows[0]["source"].clone(), rows[0]["mark"].clone(), rows[0]["end"].clone()), (json!("ferrum"), json!("vault"), json!("check")), "{}", rows[0]);
    assert_eq!(rows[0]["texts"][0], "GET staging-api/default /echo?limit=\u{2026}", "{}", rows[0]);
    let log = std::fs::read_to_string(e.cfg.join("vault/log/staging-api.jsonl")).unwrap_or_default();
    assert_eq!(log.lines().count(), 1, "the call log: {log}");
    assert!(log.contains("allowed by rule"), "the call log: {log}");
    let ep = endpoint_of(&a);
    assert_eq!((ep["listening"].clone(), ep["chats"].clone(), ep["answered"].clone()), (json!(true), json!(1), json!(1)), "{ep}");
    nothing_leaked(&e, &out);
}

/// The hub's MCP server attached or not makes no difference to the local door:
/// its refusal for `Door::Local` never reads `Attached.told` or
/// `Attached.on`. This build attaches the hub in every window where the local door is open (the
/// attachment is verified and the local door's conditions are the hub's and more), and it has no
/// switch that turns the attachment off alone (there is no `FERRUM_TEST_VAULT_HUB`),
/// so the "not attached" half is pinned on the source of the decision:
/// the local door's refusal, and what decides whether a chat gets the address, read nothing of
/// the attachment. (The switch this test would need to run it end to end: a scripted-test-only
/// "hub off" that `attachment_enabled` honours in a debug build only.)
///
/// That switch exists now (`FERRUM_TEST_VAULT_HUB_OFF`,
/// off-only, debug scripted runs only, read once), so the test also runs end to end with the hub
/// not attached: the chat has the address, no prefer-tools sentence, and a read works.
#[test]
fn the_endpoint_works_with_the_hub_gate_off() {
    let fn_body = |src: &'static str, name: &str| -> &'static str {
        let code = &src[..src.find("#[cfg(test)]").expect("the tests")];
        let start = code.find(name).unwrap_or_else(|| panic!("{name}"));
        &code[start..start + code[start..].find("\n}\n").expect("its end")]
    };
    let hub = include_str!("../src/vault/hub.rs");
    let endpoint = include_str!("../src/vault/endpoint.rs");
    for body in [fn_body(hub, "fn local_refusal("), fn_body(hub, "pub fn local_door_open("), fn_body(endpoint, "pub fn extras_for(")] {
        for word in ["told", "a.on", ".on)", "VAULT_HUB_VERIFIED", "attachment_enabled", "servers_for"] {
            assert!(!body.contains(word), "the local door reads {word}: {body}");
        }
    }
    // its window conditions are `Door::Local`'s
    assert!(fn_body(hub, "fn local_refusal(").contains("why_not(wb, Door::Local)"));
    // and `Door::Local` skips the attachment rule
    let why = fn_body(hub, "pub fn why_not(");
    assert!(why.contains("door == Door::Sdk && !attachment_enabled(wb)"), "{why}");
    // end to end, the hub taken away by the test-only switch
    let srv = server();
    let e = setup(json!([[quiet("GET", "/staging-api/echo"), {"text": "done"}]]), &srv.origin(), true, None);
    let out_file = url_out(&e);
    let (code, out) = run_vault_env(&e, &one_turn(&e), &[("FAKE_CLAUDE_VAULT_URL_OUT", &out_file), ("FERRUM_TEST_VAULT_HUB_OFF", "1")]);
    assert_eq!(code, 0, "{out}");
    let inits = initializes(&e);
    assert!(!inits.is_empty());
    assert!(inits.iter().all(|i| i.pointer("/request/sdkMcpServers") == Some(&json!(["ferrum_editor"]))), "the hub is not attached (the editor tools' server is its own): {inits:?}");
    assert_eq!(chat_has_variable(&e), vec![true], "the address is given all the same");
    let n = notes(&e);
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(!n[0].contains("When you have the `ferrum` tools"), "no prefer-tools sentence without the hub: {}", n[0]);
    let r = answers(&e);
    assert_eq!(status(&r[0]), 200, "a read through the address: {}", r[0]);
    assert_eq!(srv.requests().len(), 1);
    let a = state(&e, "a.json");
    assert_eq!((hub_of(&a)["enabled"].clone(), hub_of(&a)["whyLocal"].clone()), (json!(false), Value::Null), "{}", hub_of(&a));
    nothing_leaked(&e, &out);
}

#[test]
fn the_endpoint_works_with_the_hub_attached_too() {
    let srv = server();
    let mcp = json!({"mcp_call": {"name": "fetch", "arguments": {"connection": NAME, "method": "GET", "path": "/list", "query": {"n": "1"}}}, "id": 41, "quiet": true});
    let e = setup(json!([[mcp, quiet("GET", "/staging-api/list?n=1"), {"text": "done"}]]), &srv.origin(), true, None);
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let inits = initializes(&e);
    assert!(inits.iter().all(|i| i.pointer("/request/sdkMcpServers") == Some(&json!(["ferrum", "ferrum_editor"]))), "the hub is attached: {inits:?}");
    assert_eq!(chat_has_variable(&e), vec![true], "and the variable is set");
    let n = notes(&e);
    assert_eq!(n.len(), 1, "{n:?}");
    let extras = n[0].find(ferrum_agent::runtime::VAULT_NOTE_PREFER_TOOLS).expect("the prefer-tools sentence");
    assert!(n[0][extras..].contains("stays open until the user approves it in Ferrum"), "the note follows it: {}", n[0]);
    let (v, err) = tool_answer(&e, &json!(41)).expect("the tool's answer");
    assert!(!err && v["status"] == 200, "a read through the tools: {v}");
    let r = answers(&e);
    assert_eq!(status(&r[0]), 200, "a read through the address: {}", r[0]);
    assert_eq!(srv.requests().len(), 2, "one request through each door");
    let a = state(&e, "a.json");
    assert_eq!(vault_rows(&a).len(), 2, "a row for each: {:?}", tool_rows(&a));
    nothing_leaked(&e, &out);
}

#[test]
fn the_note_holds_both_shell_forms_and_no_token() {
    let srv = server();
    let e = env_claude(json!({ "turns": [[{"text": "hi"}]], "unique_rids": true }));
    // beside the quick key, on for the folder: a name the grammar takes that has a
    // key's shape, and a template with more than one environment; neither is named
    let k = key();
    let mut keyish = quick(&srv.origin(), true);
    keyish.name = "sk-proj-abc".into();
    let keys: &[(&str, &[(&str, &str)])] = &[("staging-api/default", &[("token", k.as_str())]), ("sk-proj-abc/default", &[("token", k.as_str())])];
    let f = folder(&e);
    seed_vault(&e.cfg, &[quick(&srv.origin(), true), keyish, catalogs(&srv.origin())], keys, &[(f.as_str(), NAME), (f.as_str(), "sk-proj-abc"), (f.as_str(), "catalogs")]);
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let n = notes(&e);
    assert_eq!(n.len(), 1, "{n:?}");
    let note = &n[0];
    assert!(note.contains("\"$FERRUM_VAULT_URL/"), "{note}");
    assert!(note.contains("curl.exe -sS --noproxy '*' \"$env:FERRUM_VAULT_URL/"), "{note}");
    assert!(note.contains("curl -sS --noproxy '*' \"$FERRUM_VAULT_URL/"), "{note}");
    assert!(note.contains("stays open until the user approves it in Ferrum"), "{note}");
    assert!(note.contains("Connections on for this folder: staging-api."), "the names line names the quick key alone: {note}");
    assert!(!note.contains("sk-proj-abc") && !note.contains("catalogs"), "{note}");
    assert!(!note.contains("127.0.0.1") && !note.contains("/k/"), "{note}");
    let t = tokens(&e);
    assert_eq!(t.len(), 1);
    assert!(!note.contains(&t[0]), "the token is not in the note");
    nothing_leaked(&e, &out);
}

/// A Ferrum started from an agent's shell (it inherited an address): no terminal and no agent
/// of it gets that address.
#[test]
fn an_inherited_address_is_removed_at_start() {
    let srv = server();
    let e = setup(json!([[{"text": "hi"}]]), &srv.origin(), true, None);
    let inherited = format!("http://127.0.0.1:9/k/{}", "Q".repeat(43));
    let term = "key ctrl+`\nwait-term 20000 $\ntype echo \"v=${FERRUM_VAULT_URL:-none}\"\\n\nwait-term 10000 v=none\n";
    let s = format!("{term}{}", one_turn(&e));
    // a deterministic shell, as `terminal.rs` has it
    let mut settings: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    settings["terminal.integrated.shell.linux"] = json!("/bin/bash");
    settings["terminal.integrated.shellArgs.linux"] = json!(["--norc", "--noprofile"]);
    std::fs::write(e.cfg.join("settings.json"), settings.to_string()).unwrap();
    let out_file = url_out(&e);
    let needle = "Q".repeat(43);
    let (code, out) = run_vault_env(&e, &s, &[("FERRUM_VAULT_URL", &inherited), ("FAKE_CLAUDE_ENV_NEEDLES", &needle), ("FAKE_CLAUDE_VAULT_URL_OUT", &out_file)]);
    assert_eq!(code, 0, "the terminal had no variable: {out}");
    let needles: Vec<Value> = claude_log(&e).iter().filter_map(|v| v.get("env_needles").cloned()).collect();
    assert_eq!(needles, vec![json!([false])], "the agent's process did not inherit it");
    assert_eq!(chat_has_variable(&e), vec![true], "it got its own");
    assert!(urls(&e).iter().all(|u| *u != inherited));
}

// ------------------------------------------------------------------ what needs a card

#[test]
fn a_write_is_refused_in_slice_1_and_nothing_is_sent() {
    let srv = server();
    let post = http_with("POST", "/staging-api/items", json!([["Content-Type", "application/json"]]), Some("{\"a\":1}"));
    let e = setup(json!([[post, {"text": "done"}]]), &srv.origin(), true, None);
    let (code, out) = run(&e, &format!("{}{}{}{}", until_cards(1), deny(1), turn_done(0), dump(&e, "a.json"))); // (the write waits on its card; the user denies it)
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(status(&r[0]), 403, "{}", r[0]);
    assert_eq!(refusal(&r[0]), ("denied".to_string(), NO_CARDS.to_string())); // (the card's Deny; was NEEDS_CARD)
    assert!(srv.requests().is_empty(), "nothing was sent");
    let a = state(&e, "a.json");
    assert_eq!(hub_of(&a)["cards"], 1, "the card: {}", hub_of(&a));
    assert_eq!(vault_rows(&a).len(), 1, "the refusal has its row: {:?}", tool_rows(&a));
    nothing_leaked(&e, &out);
}

#[test]
fn a_get_with_a_method_parameter_is_refused() {
    let srv = server();
    let e = setup(json!([[http("GET", "/staging-api/items?_method=DELETE"), {"text": "done"}]]), &srv.origin(), true, None);
    let (code, out) = run(&e, &format!("{}{}{}", until_cards(1), deny(1), turn_done(0))); // (a write by its parameter waits on its card; the user denies it)
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(status(&r[0]), 403, "{}", r[0]);
    assert_eq!(refusal(&r[0]).1, NO_CARDS); // (the card's Deny; was NEEDS_CARD)
    assert!(srv.requests().is_empty(), "nothing was sent");
}

#[test]
fn a_read_set_to_ask_is_refused() {
    let srv = server();
    let e = setup(json!([[http("GET", "/staging-api/echo"), {"text": "done"}]]), &srv.origin(), false, None);
    let (code, out) = run(&e, &format!("{}{}{}", until_cards(1), deny(1), turn_done(0))); // (the ask-read waits on its card; the user denies it)
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(status(&r[0]), 403, "{}", r[0]);
    assert_eq!(refusal(&r[0]), ("denied".to_string(), NO_CARDS.to_string())); // (the card's Deny; was NEEDS_CARD)
    assert!(srv.requests().is_empty(), "nothing was sent");
}

#[test]
fn the_turn_s_201st_call_is_refused() {
    let srv = server();
    let mut steps: Vec<Value> = (0..201).map(|_| json!({"http": {"method": "GET", "path": "/staging-api/list?n=1"}, "quiet": true})).collect();
    steps.push(json!({"text": "done"}));
    let e = setup(json!([steps]), &srv.origin(), true, None);
    let s = format!("{}{OPEN_CLAUDE}{SUBMIT}wait-for 60000 /vault/hub/limitWaiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{}{}{}", unlock_lines(), deny(1), turn_done(0), dump(&e, "a.json")); // (the 201st waits on the limit card; the user picks Stop)
    let (code, out) = run(&e, &s); // (the script above; was one_turn)
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 201);
    assert!(r[..200].iter().all(|x| x["status"] == 200), "the first 200: {:?}", r.iter().filter(|x| x["status"] != 200).take(2).collect::<Vec<_>>());
    assert_eq!(status(&r[200]), 403, "{}", r[200]);
    assert_eq!(refusal(&r[200]), ("denied".to_string(), "the user stopped this chat at the limit of requests for one turn; nothing was sent".to_string())); // (the limit card's Stop; was NEEDS_CARD)
    assert_eq!(srv.requests().len(), 200, "the 201st was not sent");
    let a = state(&e, "a.json");
    assert_eq!(hub_of(&a)["limitCards"], 1, "the limit card: {}", hub_of(&a));
}

// ------------------------------------------------------------------ the hub's rules, through the door

/// The template is on for another folder only: the window's folder (the connection's, never the
/// request's) decides. The service answers a connection that is off as a missing one, so this is
/// `404 unknown_connection` (not "403 off_in_this_folder", which is not
/// what the service says for a `fetch`).
#[test]
fn a_connection_off_for_the_folder_is_refused() {
    let srv = server();
    let e = setup(json!([[http("GET", "/staging-api/echo"), {"text": "done"}]]), &srv.origin(), true, Some("/somewhere/else"));
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(status(&r[0]), 404, "{}", r[0]);
    assert_eq!(refusal(&r[0]).0, "unknown_connection");
    assert!(srv.requests().is_empty(), "nothing was sent");
}

#[test]
fn a_locked_vault_answers_423_and_the_chat_gets_the_notice_row() {
    let srv = server();
    let e = setup(json!([[http("GET", "/staging-api/echo"), {"text": "done"}]]), &srv.origin(), true, None);
    let s = format!("cmd vault.refresh\nwait-for 15000 /vault/loaded == true\n{OPEN_CLAUDE}{SUBMIT}{}settle\n{}", turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(status(&r[0]), 423, "{}", r[0]);
    assert_eq!(refusal(&r[0]).0, "vault_locked");
    assert!(srv.requests().is_empty());
    let a = state(&e, "a.json");
    let notices = a["agent"]["view"]["forge"]["notices"].to_string();
    assert!(notices.contains("The vault is locked."), "the notice row: {notices}");
    assert_eq!(hub_of(&a)["notices"], 1, "{}", hub_of(&a));
}

#[test]
fn the_path_rule_of_the_engine_applies() {
    let srv = server();
    let paths = ["/staging-api/a/../b", "/staging-api/a%2Fb", "/staging-api//x", "/staging-api/http://evil.example/x"];
    let mut steps: Vec<Value> = paths.iter().map(|p| http("GET", p)).collect();
    steps.push(json!({"text": "done"}));
    let e = setup(json!([steps]), &srv.origin(), true, None);
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 4);
    for (p, x) in paths.iter().zip(&r) {
        assert_eq!(status(x), 400, "{p}: {x}");
        assert_eq!(refusal(x).0, "bad_path", "{p}");
    }
    assert!(srv.requests().is_empty(), "nothing was sent");
}

#[test]
fn the_host_cannot_be_changed_and_a_redirect_is_not_followed() {
    let other = server();
    let srv = FakeServer::start(Script { other_origin: Some(other.origin()), ..Default::default() }).expect("the fake server");
    let raw = "GET {URLPATH}/staging-api/echo HTTP/1.1\r\nHost: evil.example\r\n\r\n";
    let e = setup(json!([[{"http_raw": raw}, http("GET", "/staging-api/redirect/other"), {"text": "done"}]]), &srv.origin(), true, None);
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(status(&r[0]), 403, "another Host: {}", r[0]);
    assert_eq!(status(&r[1]), 302, "the redirect is returned: {}", r[1]);
    assert_eq!(srv.requests().len(), 1, "only the redirect's request");
    assert!(other.requests().is_empty(), "the other origin got nothing");
}

#[test]
fn an_echoed_key_is_masked_in_body_and_headers() {
    let srv = server();
    let steps = json!([http("GET", "/staging-api/echo"), http("GET", "/staging-api/headers"), http("GET", "/staging-api/echo-escaped"), {"text": "done"}]);
    let e = setup(json!([steps]), &srv.origin(), true, None);
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 3);
    for x in &r {
        assert_eq!(status(x), 200, "{x}");
        assert!(header(x, "ferrum-masked").and_then(|m| m.parse::<u64>().ok()).is_some_and(|m| m > 0), "masked: {x}");
    }
    assert_eq!(srv.requests().len(), 3);
    // the fake's log holds every answer as it got it
    nothing_leaked(&e, &out);
}

/// Every header reaches the service's secret check: a stored key in a
/// query value, in a header the service drops (`User-Agent`), and in a header of an index address
/// is refused and spends the turn; nothing is sent.
#[test]
fn a_stored_key_in_the_request_is_refused_and_spends_the_turn() {
    let srv = server();
    let enc: String = key().bytes().map(|b| format!("%{b:02X}")).collect();
    let t0 = json!([http("GET", &format!("/staging-api/echo?q={enc}")), http("GET", "/staging-api/echo"), {"text": "a"}]);
    let t1 = json!([http_with("GET", "/staging-api/echo", json!([["User-Agent", key()]]), None), http("GET", "/staging-api/echo"), {"text": "b"}]);
    let t2 = json!([http_with("GET", "", json!([["X-Trace", key()]]), None), http("GET", "/staging-api/echo"), {"text": "c"}]);
    // and in a header of the describe address
    let t3 = json!([http_with("GET", "/staging-api", json!([["X-Trace", key()]]), None), http("GET", "/staging-api/echo"), {"text": "d"}]);
    let e = setup(json!([t0, t1, t2, t3]), &srv.origin(), true, None);
    let s = format!(
        "{}{OPEN_CLAUDE}{}{}{}{}{}{}{}{}settle\n{}",
        unlock_lines(),
        submit("one"),
        turn_done(0),
        submit("two"),
        turn_done(1),
        submit("three"),
        turn_done(2),
        submit("four"),
        turn_done(3),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 8, "{r:?}");
    for i in [0, 2, 4, 6] {
        assert_eq!(status(&r[i]), 403, "{i}: {}", r[i]);
        assert_eq!(refusal(&r[i]).0, "secret_in_request", "{i}");
        assert_eq!(status(&r[i + 1]), 403, "the turn is spent: {}", r[i + 1]);
        assert_eq!(refusal(&r[i + 1]).1, ferrum_vault::service::TURN_SPENT, "{i}");
    }
    assert!(srv.requests().is_empty(), "nothing was sent");
    let a = state(&e, "a.json");
    assert!(a.to_string().contains(ferrum::vault::hub::KEY_IN_REQUEST), "the chat's notice row");
    nothing_leaked(&e, &out);
}

/// A process the agent left running calls after the turn ended: refused, nothing sent.
#[test]
fn a_request_between_turns_is_refused() {
    let srv = server();
    let result = json!({"emit": {"type": "result", "subtype": "success", "is_error": false, "result": "", "session_id": "$SID"}});
    let e = setup(json!([[{"text": "a"}, result, {"sleep_ms": 1500}, {"http": {"method": "GET", "path": "/staging-api/echo"}, "quiet": true}]]), &srv.origin(), true, None);
    let s = format!("{}{OPEN_CLAUDE}{SUBMIT}{}wait 4000\nsettle\n{}", unlock_lines(), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(status(&r[0]), 403, "{}", r[0]);
    assert_eq!(refusal(&r[0]), ("denied".to_string(), ferrum::vault::endpoint::NO_TURN.to_string()));
    assert!(srv.requests().is_empty());
}

// ------------------------------------------------------------------ chats and tokens

/// A chat that left the Chat tab (New Chat) loses its address at once: its process, still
/// running, gets the unknown-token `404`.
#[test]
fn the_token_of_a_closed_chat_is_404() {
    let srv = server();
    let steps = json!([http("GET", "/staging-api/echo"), {"sleep_ms": 3000}, {"http": {"method": "GET", "path": "/staging-api/echo"}, "quiet": true}, {"text": "a"}]);
    let e = setup(json!([steps]), &srv.origin(), true, None);
    let s = format!("{}{OPEN_CLAUDE}{SUBMIT}wait-for 20000 /vault/endpoint/answered == 1\n{NEW_CHAT}wait 6000\nsettle\n{}", unlock_lines(), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 2, "{r:?}");
    assert_eq!(status(&r[0]), 200, "{}", r[0]);
    assert_eq!(status(&r[1]), 404, "{}", r[1]);
    assert_eq!(refusal(&r[1]).0, "not_found");
    assert_eq!(srv.requests().len(), 1);
    assert_eq!(endpoint_of(&state(&e, "a.json"))["chats"], 0, "{}", endpoint_of(&state(&e, "a.json")));
}

#[test]
fn one_chat_s_token_shows_the_row_in_that_chat_only() {
    let srv = server();
    let e = setup(json!([[quiet("GET", "/staging-api/echo?chat=1"), {"text": "a"}]]), &srv.origin(), true, None);
    let p1 = e.root.join("p1.json");
    let s = format!(
        "{}{OPEN_CLAUDE}{}{}settle\ndump-painted {}\n{}{NEW_CHAT}{}wait-for 120000 /agent/conns/0/turns/1/running == false\nsettle\n{}",
        unlock_lines(),
        submit("one"),
        turn_done(0),
        p1.display(),
        dump(&e, "b.json"),
        submit("two"),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 2, "{r:?}");
    assert!(r.iter().all(|x| x["status"] == 200), "{r:?}");
    let t = tokens(&e);
    assert_eq!(t.len(), 2, "a token per chat");
    assert_ne!(t[0], t[1]);
    let (b, a) = (state(&e, "b.json"), state(&e, "a.json"));
    assert_eq!(vault_rows(&b).len(), 1, "the first chat's row: {:?}", tool_rows(&b));
    assert_eq!(vault_rows(&a).len(), 1, "the second chat shows its own row only: {:?}", tool_rows(&a));
    assert_eq!(hub_of(&a)["recordRows"], 2, "{}", hub_of(&a));
    assert_eq!(srv.requests().len(), 2);
}

// ------------------------------------------------------------------ which chats get the variable

/// A window whose folder is not trusted: no agent runs, and the view says that agents cannot use
/// the key here (the local door's conditions include the folder's trust). A chat without a
/// project, and an Agent Mode window while Vault in Agent Mode is off: no variable. An Agent Mode
/// window with Vault in Agent Mode on: the variable.
#[test]
fn an_untrusted_folder_a_scratch_chat_and_an_agent_mode_window_get_no_variable() {
    let srv = server();
    // untrusted
    let e = agent_env::env_with(false, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    claude_with(&e, json!({"turns": [[{"text": "hi"}]]}));
    let k = key();
    let keys: &[(&str, &[(&str, &str)])] = &[("staging-api/default", &[("token", k.as_str())])];
    seed_vault(&e.cfg, &[quick(&srv.origin(), true)], keys, &[]);
    let select = "cmd workbench.view.vault\nwait-for 15000 /vault/tree/painted > 0\ncmd vault.test.select {\"key\": \"t:staging-api\"}\nwait-for 5000 /vault/tree/selected == \"t:staging-api\"\nsettle\n";
    let s = format!("{}{select}{}", unlock_lines(), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let details: Vec<String> = a["vault"]["tree"]["list"].as_array().into_iter().flatten().filter(|r| r["kind"] == "Detail").filter_map(|r| r["text"].as_str().map(str::to_string)).collect();
    assert!(details.iter().any(|d| d == ferrum::vault::view::NO_DOOR), "untrusted: no door: {details:?}");
    assert!(!details.iter().any(|d| d.contains("FERRUM_VAULT_URL")), "{details:?}");
    assert_eq!(endpoint_of(&a)["listening"], false);

    // an Agent Mode window, Vault in Agent Mode off, then on
    for on in [false, true] {
        let e = setup(json!([[{"text": "hi"}]]), &srv.origin(), true, None);
        if on {
            seed_agent_mode_on(&e);
        }
        let s = format!("{}{OPEN_CLAUDE}{SUBMIT}{}{}", unlock_lines(), turn_done(0), dump(&e, "a.json"));
        let out_file = url_out(&e);
        let h = e.root.join("home");
        std::fs::create_dir_all(&h).unwrap();
        let h = h.to_string_lossy().into_owned();
        let (code, out) = agent_env::run_local_env(&e, &s, &["--agent", &agent_env::p(&e.ws)], &[("HOME", &h), ("USERPROFILE", &h), ("FAKE_CLAUDE_VAULT_URL_OUT", &out_file)]);
        assert_eq!(code, 0, "{out}");
        assert_eq!(state(&e, "a.json")["mode"], "agent");
        assert_eq!(chat_has_variable(&e), vec![on], "Vault in Agent Mode {on}");
    }

    // a chat without a project (Vault in Agent Mode on)
    let e = setup(json!([[{"text": "hi"}]]), &srv.origin(), true, None);
    seed_agent_mode_on(&e);
    let root = e.root.join("scratch");
    let xdg = e.root.join("xdg");
    let s = format!("{}cmd ferrum.agentMode.test.newChatNoProject\n{OPEN_CLAUDE}{SUBMIT}{}{}", unlock_lines(), turn_done(0), dump(&e, "a.json"));
    let h = e.root.join("home");
    std::fs::create_dir_all(&h).unwrap();
    let (h, root_s, xdg_s) = (h.to_string_lossy().into_owned(), root.to_string_lossy().into_owned(), xdg.to_string_lossy().into_owned());
    let (code, out) = agent_env::run_local_env(&e, &s, &[], &[("HOME", &h), ("USERPROFILE", &h), ("FERRUM_SCRATCH_DIR", &root_s), ("XDG_DATA_HOME", &xdg_s)]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["agentMode"]["project"]["scratch"], true);
    assert_eq!(chat_has_variable(&e), vec![false], "a scratch chat");
}

/// Vault in Agent Mode turned on in the seeded vault through the service's own command.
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
            match rx.recv_timeout(std::time::Duration::from_secs(60)).expect("no event within 60 s") {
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

/// An inline session (Ctrl+I) of Claude Code gets no variable and no note; a routine's run
/// (`--run-routine`, no window: nothing of the endpoint exists there) gets none either: its
/// `claude -p` inherits Ferrum's environment, from which an inherited address was removed.
#[test]
fn an_inline_session_and_a_routine_get_no_variable() {
    let srv = server();
    let e = setup(json!([[{"text": "Here:\n```rust\nfn b() { 2 }\n```\n"}]]), &srv.origin(), true, None);
    std::fs::write(e.ws.join("b.rs"), "fn b() { 1 }\n").unwrap();
    let b = agent_env::p(&e.ws.join("b.rs"));
    let s = format!(
        "{}cmd workbench.test.open {{\"path\": \"{b}\"}}\nwait-for 15000 /active/loaded == true\nsettle\nkey ctrl+i\ntype return 2\nkey enter\nwait-for 15000 /agent/inline/hasProposal == true\n{}",
        unlock_lines(),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    // (the chat's own session may start with the window: it gets the address; the inline one not)
    let inline: Vec<(Vec<String>, bool)> = processes(&e).into_iter().filter(|(a, _)| a.iter().any(|x| x.contains("inline code editing"))).collect();
    assert_eq!(inline.len(), 1, "the inline session's process ran: {:?}", processes(&e).iter().map(|p| p.1).collect::<Vec<_>>());
    assert!(!inline[0].1, "an inline session gets no variable");
    let note = inline[0].0.iter().find_map(|a| a.strip_prefix("--append-system-prompt=")).unwrap_or("");
    assert!(!note.contains("FERRUM_VAULT_URL"), "and no note: {note}");
    // a routine: the headless entry point never starts the listener (no workbench); its source
    // has no extras
    let headless = include_str!("../src/routines/headless.rs");
    assert!(!headless.contains("SessionExtras") && !headless.contains("extras_for"), "a routine asks for no extras");
}

// ------------------------------------------------------------------ the listener's life

#[test]
fn turning_vault_off_closes_the_port() {
    let srv = server();
    let t0 = json!([http("GET", "/staging-api/echo"), {"text": "a"}]);
    let t1 = json!([{"http": {"method": "GET", "path": "/staging-api/echo"}, "quiet": true}, {"text": "b"}]);
    let e = setup(json!([t0, t1]), &srv.origin(), true, None);
    let off = format!("write-file {} {}\nwait-state 10000 /features/vault/on false\n", e.cfg.join("settings.json").display(), json!({"ferrum.agent.defaultAgent": "claude-code", "ferrum.features.vault": false}));
    let s = format!("{}{OPEN_CLAUDE}{}{}{}{off}settle\n{}{}{}", unlock_lines(), submit("one"), turn_done(0), dump(&e, "b.json"), dump(&e, "c.json"), submit("two"), turn_done(1));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let (b, c) = (state(&e, "b.json"), state(&e, "c.json"));
    assert_eq!(endpoint_of(&b)["listening"], true, "{}", endpoint_of(&b));
    assert_eq!((endpoint_of(&c)["listening"].clone(), endpoint_of(&c)["chats"].clone()), (json!(false), json!(0)), "{}", endpoint_of(&c));
    let r = answers(&e);
    assert_eq!(status(&r[0]), 200, "{}", r[0]);
    assert_eq!(r[1]["error"], "refused", "the port is closed: {}", r[1]);
    assert_eq!(srv.requests().len(), 1);
}

#[test]
fn the_app_is_idle_with_the_listener_open() {
    let srv = server();
    let e = setup(json!([[http("GET", "/staging-api/echo"), {"text": "a"}]]), &srv.origin(), true, None);
    // (The listener calls the waker after the
    // request is on the channel, so that wake may come after the UI took the request; the
    // window starts once it was counted, `wakerCalls == 1`, settled rather than slept)
    let s = format!(
        "{}{}{OPEN_CLAUDE}{}{SUBMIT}{}wait-for 20000 /agent/conns/0/turns/0/scanned == true\nwait-for 20000 /vault/endpoint/wakerCalls == 1\nwait-for 20000 /timers == []\nsettle\nwait 500\nblur\nwait 300\n{}wait 3000\n{}",
        dump(&e, "s.json"),
        unlock_lines(),
        dump(&e, "o.json"),
        turn_done(0),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    for f in ["s.json", "o.json"] {
        let x = state(&e, f);
        assert_eq!(endpoint_of(&x)["listening"], false, "no listener before a chat gets the address ({f}): {}", endpoint_of(&x));
    }
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(endpoint_of(&a)["listening"], true, "{}", endpoint_of(&a));
    assert_eq!(a["wakes"], b["wakes"], "the open listener woke the UI");
    assert_eq!(a["timers"], b["timers"], "no timer armed while idle: {}", b["timers"]);
    assert_eq!(endpoint_of(&a)["acceptReturns"], endpoint_of(&b)["acceptReturns"], "accept did not return while idle");
}

/// A collaboration session hosted AFTER the chat got its address. Only the local
/// door's own refusal stands here (the service knows nothing of hosting, and hosting stops no
/// agent and removes no slot): the next request is `403`, says why, and nothing is sent. A
/// malformed request then is refused at the door too, and leaves no row.
#[test]
fn hosting_a_collaboration_session_closes_the_local_door() {
    let srv = server();
    let t0 = json!([quiet("GET", "/staging-api/echo"), {"text": "a"}]);
    let t1 = json!([quiet("GET", "/staging-api/echo"), quiet("GET", "/staging-api/echo?verbose"), {"text": "b"}]);
    let e = setup(json!([t0, t1]), &srv.origin(), true, None);
    let link = e.root.join("link.txt");
    let start = format!("cmd ferrum.collab.start {{\"linkFile\": \"{}\"}}\nwait-for 20000 /collab/role == \"host\"\n", link.display());
    let s = format!("{}{OPEN_CLAUDE}{}{}{}{start}{}{}settle\n{}", unlock_lines(), submit("one"), turn_done(0), dump(&e, "b.json"), submit("two"), turn_done(1), dump(&e, "a.json"));
    let out_file = url_out(&e);
    let (code, out) = run_vault_env(&e, &s, &[("FAKE_CLAUDE_VAULT_URL_OUT", &out_file), ("FERRUM_TEST_COLLAB", "1")]);
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 3, "{r:?}");
    assert_eq!(status(&r[0]), 200, "{}", r[0]);
    for x in &r[1..] {
        assert_eq!(status(x), 403, "while hosting: {x}");
        assert_eq!(refusal(x), ("denied".to_string(), ferrum_vault::hub::NOT_AVAILABLE.to_string()), "the door's own sentence");
    }
    assert_eq!(srv.requests().len(), 1, "nothing sent while hosting");
    let (b, a) = (state(&e, "b.json"), state(&e, "a.json"));
    assert_eq!(hub_of(&b)["recordRows"], 1, "{}", hub_of(&b));
    assert_eq!(hub_of(&a)["recordRows"], 1, "a refused door leaves no row: {}", hub_of(&a));
    nothing_leaked(&e, &out);
}

/// The local address lists and describes single connections only, as it
/// fetches; the MCP door still lists a template with more environments.
#[test]
fn the_local_address_lists_and_describes_single_connections_only() {
    let srv = server();
    let e = env_claude(json!({ "turns": [[quiet("GET", ""), quiet("GET", "/catalogs"), quiet("GET", "/staging-api"), {"mcp_call": {"name": "list_connections", "arguments": {}}, "id": 41, "quiet": true}, {"text": "done"}]], "unique_rids": true }));
    let k = key();
    let keys: &[(&str, &[(&str, &str)])] = &[("staging-api/default", &[("token", k.as_str())])];
    let f = folder(&e);
    seed_vault(&e.cfg, &[quick(&srv.origin(), true), catalogs(&srv.origin())], keys, &[(f.as_str(), NAME), (f.as_str(), "catalogs")]);
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 3, "{r:?}");
    let list = r[0]["body"].as_str().unwrap_or("");
    assert_eq!(status(&r[0]), 200, "{}", r[0]);
    assert!(list.contains("staging-api") && !list.contains("catalogs"), "the listing: {list}");
    assert_eq!(status(&r[1]), 404, "{}", r[1]);
    assert_eq!(refusal(&r[1]), ("unknown_connection".to_string(), "that connection has more than one environment; the local address reaches connections that have one".to_string()));
    assert_eq!(status(&r[2]), 200, "a single connection is described: {}", r[2]);
    let (v, err) = tool_answer(&e, &json!(41)).expect("the tool's answer");
    assert!(!err && v.to_string().contains("catalogs"), "the MCP door lists it: {v}");
    assert!(srv.requests().is_empty());
    nothing_leaked(&e, &out);
}

/// `catalogs` (more than one environment) is on for ANOTHER
/// folder only. It must answer exactly as a name that does not exist (an off connection looks
/// absent), not with the one-environment sentence, which would tell that it exists.
#[test]
fn a_multi_environment_template_on_for_another_folder_looks_absent() {
    let srv = server();
    let e = env_claude(json!({ "turns": [[quiet("GET", "/catalogs"), quiet("GET", "/nosuchname"), quiet("GET", "/catalogs/x"), quiet("GET", "/nosuchname/x"), {"text": "done"}]], "unique_rids": true }));
    let k = key();
    let keys: &[(&str, &[(&str, &str)])] = &[("staging-api/default", &[("token", k.as_str())])];
    let f = folder(&e);
    seed_vault(&e.cfg, &[quick(&srv.origin(), true), catalogs(&srv.origin())], keys, &[(f.as_str(), NAME), ("/somewhere/else", "catalogs")]);
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 4, "{r:?}");
    for (off, missing) in [(&r[0], &r[1]), (&r[2], &r[3])] {
        assert_eq!(status(off), 404, "{off}");
        assert_eq!(status(off), status(missing));
        let (c1, m1) = refusal(off);
        let (c2, m2) = refusal(missing);
        assert_eq!(c1, "unknown_connection");
        assert_eq!(c1, c2);
        assert_eq!(m1.replace("catalogs", "{name}"), m2.replace("nosuchname", "{name}"), "the same sentence");
        assert!(!m1.contains("environment"), "it must not say that it exists: {m1}");
    }
    assert!(srv.requests().is_empty());
    nothing_leaked(&e, &out);
}

/// The connection's end removes its chats' addresses from the listener.
#[test]
fn the_connection_s_end_removes_its_addresses() {
    let srv = server();
    let e = setup(json!([[quiet("GET", "/staging-api/echo"), {"text": "a"}]]), &srv.origin(), true, None);
    let s = format!(
        "{}{OPEN_CLAUDE}{SUBMIT}{}{}cmd agent.test.endConnection\nwait-for 20000 /vault/endpoint/chats == 0\nsettle\n{}",
        unlock_lines(),
        turn_done(0),
        dump(&e, "b.json"),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "the slot went: {out}");
    let (b, a) = (state(&e, "b.json"), state(&e, "a.json"));
    assert_eq!((endpoint_of(&b)["chats"].clone(), endpoint_of(&b)["bound"].clone()), (json!(1), json!(1)), "{}", endpoint_of(&b));
    assert_eq!((endpoint_of(&a)["chats"].clone(), endpoint_of(&a)["bound"].clone(), endpoint_of(&a)["calls"].clone()), (json!(0), json!(0), json!(0)), "{}", endpoint_of(&a));
}

// ------------------------------------------------------------------ remote windows
//
// The window's folder on the remote test host (`--remote test+direct:Ubuntu`: the connection
// starts `ferrum-server` as a child process, every remote code path but `wsl.exe`). The fake
// `claude` runs under the server, and its `http` steps reach the address in its own
// `FERRUM_VAULT_URL`: the server's relay listener on that host, whose bytes come to the editor's
// endpoint over the link. Linux only: the remote host is this machine.

/// The window's folder key of `e.ws` on the remote test host (`WSL: Ubuntu:<path>`).
fn remote_folder(e: &agent_env::Env) -> String {
    format!("{}:{}", remote_label(), folder(e))
}

/// [`setup`] for a remote window: the folder trusted on the remote test host, the quick key on
/// for it there.
fn remote_setup(turns: Value, origin: &str, reads_allow: bool) -> agent_env::Env {
    let e = env_claude(json!({ "turns": turns, "unique_rids": true }));
    let trust = format!("test+Ubuntu:{}", e.ws.display());
    ferrum::trust::record_key_to(&e.cfg.join("workspace-trust.json"), &trust, ferrum::trust::identity_full(&e.ws), true, None).unwrap();
    std::fs::create_dir_all(e.root.join("home")).unwrap();
    let k = key();
    let f = remote_folder(&e);
    let keys: &[(&str, &[(&str, &str)])] = &[("staging-api/default", &[("token", k.as_str())])];
    seed_vault(&e.cfg, &[quick(origin, reads_allow)], keys, &[(f.as_str(), NAME)]);
    e
}

/// The app with `e.ws` opened on the remote test host; `extra`: more environment of the client
/// (the server it starts inherits it).
fn run_remote_window(e: &agent_env::Env, script: &str, extra: &[(&str, &str)]) -> (i32, String) {
    let out = url_out(e);
    let h = e.root.join("home").to_string_lossy().into_owned();
    let mut env: Vec<(&str, &str)> = vec![("HOME", &h), ("USERPROFILE", &h), ("FAKE_CLAUDE_VAULT_URL_OUT", &out)];
    env.extend_from_slice(extra);
    agent_env::run_remote(e, script, &[&agent_env::p(&e.ws)], &env)
}

/// The Vault view's details of `staging-api`, then `a.json`.
fn select_and_dump(e: &agent_env::Env) -> String {
    let select = "cmd workbench.view.vault\nwait-for 15000 /vault/tree/painted > 0\ncmd vault.test.select {\"key\": \"t:staging-api\"}\nwait-for 5000 /vault/tree/selected == \"t:staging-api\"\nsettle\n";
    format!("{select}{}", dump(e, "a.json"))
}

fn details(a: &Value) -> Vec<String> {
    a["vault"]["tree"]["list"].as_array().into_iter().flatten().filter(|r| r["kind"] == "Detail").filter_map(|r| r["text"].as_str().map(str::to_string)).collect()
}

#[test]
fn an_agent_on_a_remote_host_reads_through_the_relay() {
    let srv = server();
    let e = remote_setup(json!([[quiet("GET", "/staging-api/echo?limit=10"), {"text": "done"}]]), &srv.origin(), true);
    let (code, out) = run_remote_window(&e, &one_turn(&e), &[]);
    assert_eq!(code, 0, "{out}");
    let got = srv.requests();
    assert_eq!(got.len(), 1, "one request reached the service");
    assert_eq!(got[0].header("authorization"), Some(bearer().as_str()), "Ferrum added the key");
    assert!(got[0].target.starts_with("/api/echo?limit=10"), "{}", got[0].target);
    let r = answers(&e);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(status(&r[0]), 200, "{}", r[0]);
    assert_eq!(header(&r[0], "ferrum-vault"), Some("response"), "{}", r[0]);
    assert!(r[0]["body"].as_str().unwrap_or("").contains("method: GET"), "the body arrived: {}", r[0]);
    let a = state(&e, "a.json");
    let rows = vault_rows(&a);
    assert_eq!(rows.len(), 1, "Ferrum's row in the chat: {:?}", tool_rows(&a));
    assert_eq!(rows[0]["texts"][0], "GET staging-api/default /echo?limit=\u{2026}", "{}", rows[0]);
    // through the server's relay, never a connection to the editor's own port
    let ep = endpoint_of(&a);
    assert_eq!((ep["relay"]["listening"].clone(), ep["relayed"].clone(), ep["acceptReturns"].clone(), ep["answered"].clone()), (json!(true), json!(1), json!(0), json!(1)), "{ep}");
    nothing_leaked(&e, &out);
}

/// Through both filters (the editor's `agent/remote.rs` and the server's): the fake agent on the
/// remote host logs that it has the variable, holding the address of the server's relay
/// listener. The editor's filter lets the variable through only for the port
/// the server reported.
#[test]
fn the_remote_agent_s_process_really_has_the_variable() {
    use ferrum_agent::launchguard::vault_url_port;
    use std::ffi::OsString;
    let srv = server();
    let e = remote_setup(json!([[{"text": "hi"}]]), &srv.origin(), true);
    let (code, out) = run_remote_window(&e, &one_turn(&e), &[]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(chat_has_variable(&e), vec![true], "the chat's process on the remote host had the variable");
    let u = urls(&e);
    assert_eq!(u.len(), 1, "one address: {} of them", u.len());
    let port = vault_url_port(&u[0]).expect("the address's shape");
    let a = state(&e, "a.json");
    assert_eq!(endpoint_of(&a)["relay"]["listening"], true, "{}", endpoint_of(&a));
    // the editor's filter, as `RemoteSpawner::spawn` calls it
    let set = |v: &str| vec![(OsString::from("FERRUM_VAULT_URL"), OsString::from(v)), (OsString::from("KEEP_ME"), OsString::from("1"))];
    let names = |port: Option<u16>, v: &str| -> Vec<String> { ferrum::agent::remote::spawn_env(&set(v), port).into_iter().map(|(k, _)| k).collect() };
    assert!(names(Some(port), &u[0]).contains(&"FERRUM_VAULT_URL".to_string()), "the reported port passes");
    for (p, why) in [(None, "not listening"), (Some(port.wrapping_add(1)), "a port the server did not report"), (Some(port.wrapping_sub(1)), "another port")] {
        assert!(!names(p, &u[0]).contains(&"FERRUM_VAULT_URL".to_string()), "{why}");
    }
    let lower = vec![(OsString::from("ferrum_vault_url"), OsString::from(u[0].as_str()))];
    assert!(ferrum::agent::remote::spawn_env(&lower, Some(port)).is_empty(), "another spelling never passes");
    nothing_leaked(&e, &out);
}

#[test]
fn a_remote_write_is_refused() {
    let srv = server();
    let post = http_with("POST", "/staging-api/items", json!([["Content-Type", "application/json"]]), Some("{\"a\":1}"));
    let e = remote_setup(json!([[post, http("GET", "/staging-api/items?_method=DELETE"), {"text": "done"}]]), &srv.origin(), true);
    let s = format!("{}{}wait-for 20000 /agent/cards >= 2\nwait-for 20000 /vault/hub/waiting == 1\nsettle\n{}{}{}", until_cards(1), deny(1), deny(2), turn_done(0), dump(&e, "a.json")); // (each waits on its card; the user denies both)
    let (code, out) = run_remote_window(&e, &s, &[]); // (the script above; was one_turn)
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 2, "{r:?}");
    for a in &r {
        assert_eq!(status(a), 403, "{a}");
        assert_eq!(refusal(a), ("denied".to_string(), NO_CARDS.to_string())); // (the card's Deny; was NEEDS_CARD)
    }
    assert!(srv.requests().is_empty(), "nothing was sent");
    let a = state(&e, "a.json");
    assert_eq!(hub_of(&a)["cards"], 2, "a card each: {}", hub_of(&a));
    nothing_leaked(&e, &out);
}

/// On a relayed stream the `Host` must be the remote
/// listener's `127.0.0.1:<port>` (the one in the agent's address), and nothing else.
#[test]
fn the_host_header_must_name_the_remote_listener() {
    let srv = server();
    let raw = |host: &str| json!({"http_raw": format!("GET {{URLPATH}}/staging-api/echo HTTP/1.1\r\nHost: {host}\r\nUser-Agent: curl/8.5.0\r\n\r\n")});
    let e = remote_setup(json!([[raw("{HOSTPORT}"), raw("127.0.0.1:1"), raw("localhost"), raw("127.0.0.1"), {"text": "done"}]]), &srv.origin(), true);
    let (code, out) = run_remote_window(&e, &one_turn(&e), &[]);
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 4, "{r:?}");
    assert_eq!(status(&r[0]), 200, "the remote listener's address: {}", r[0]);
    for a in &r[1..] {
        assert!(status(a) >= 400, "another Host is refused: {a}");
        assert_eq!(header(a, "ferrum-vault"), Some("refused"), "{a}");
    }
    assert_eq!(srv.requests().len(), 1, "only the first was sent");
    let a = state(&e, "a.json");
    assert_eq!(endpoint_of(&a)["relayed"], 4, "{}", endpoint_of(&a));
    nothing_leaked(&e, &out);
}

/// An older server (no `vault-relay`): no variable, no relay, and the view says why.
#[test]
fn an_older_server_gives_no_variable_and_the_reason() {
    let srv = server();
    let e = remote_setup(json!([[http("GET", "/staging-api/items"), {"text": "done"}]]), &srv.origin(), true);
    let s = format!("{}{}", one_turn(&e), select_and_dump(&e));
    let (code, out) = run_remote_window(&e, &s, &[("FERRUM_SERVER_WITHOUT_CAPS", "vault-relay")]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(chat_has_variable(&e), vec![false], "no variable through an older server");
    let r = answers(&e);
    assert_eq!(r[0]["error"], "no variable", "{r:?}");
    assert!(srv.requests().is_empty());
    let a = state(&e, "a.json");
    let d = details(&a);
    // the hub's tools still reach the key there (an older server relays the hub's calls): the
    // sentence says both; with neither door, the one sentence alone
    assert!(d.iter().any(|x| *x == one(ferrum::vault::view::HUB_ONLY_OLD_SERVER)), "{d:?}");
    assert_eq!(ferrum::vault::view::agents_reach(false, false, true, true, false), vec!["Agents in this remote window cannot use keys: reconnect to update the server."]); // (one sentence per agent with the door)
    assert!(!d.iter().any(|x| x.contains("can use FERRUM_VAULT_URL")), "{d:?}");
    assert_eq!(endpoint_of(&a)["relay"]["listening"], false, "{}", endpoint_of(&a));
    assert_eq!(endpoint_of(&a)["relay"]["asked"], 0, "{}", endpoint_of(&a));
}

/// On the remote host: the server carries the agent's request (no key) and the
/// masked answer, nothing else. While the app runs, after the answer: no form of the key in the
/// memory of any `ferrum-server` of the test, nor in the bytes the agent got back (the service
/// echoed every form of the key it received), nor in any file.
#[cfg(target_os = "linux")]
#[test]
fn the_remote_host_never_receives_the_key() {
    use std::time::{Duration, Instant};
    let srv = server();
    let e = remote_setup(json!([[quiet("GET", "/staging-api/echo"), quiet("GET", "/staging-api/echo-json"), {"text": "done"}]]), &srv.origin(), true);
    let s = format!("{}wait 6000\n", one_turn(&e));
    let n = needles(1, Some(&bearer()));
    let (code, out) = std::thread::scope(|sc| {
        let run = sc.spawn(|| run_remote_window(&e, &s, &[]));
        let end = Instant::now() + Duration::from_secs(120);
        while answers(&e).len() < 2 {
            assert!(!run.is_finished(), "the run ended before the answers");
            assert!(Instant::now() < end, "the answers never came");
            std::thread::sleep(Duration::from_millis(20));
        }
        let servers = server_pids(&e);
        assert!(!servers.is_empty(), "no ferrum-server of this test was found");
        for pid in &servers {
            let hit = memory_find(*pid, &n).unwrap_or_else(|x| panic!("server {pid}'s memory could not be read: {x}"));
            assert_eq!(hit.map(|i| format!("a form {} bytes long", n[i].len())), None, "server {pid} holds a key in its memory");
        }
        run.join().expect("the run")
    });
    assert_eq!(code, 0, "{}", found(out.as_bytes(), &n).map_or(out.clone(), |_| "(the output holds a key)".into()));
    assert_eq!(srv.requests().len(), 2, "both requests carried the key to the service only");
    for a in answers(&e) {
        assert_eq!(status(&a), 200, "{a}");
        assert_eq!(found(a.to_string().as_bytes(), &n), None, "an answer relayed to the remote host holds a key");
    }
    nothing_leaked(&e, &out);
}

/// The link drops while a request is running: its handler ends (it is
/// told the address is gone), every token of the window is revoked, and the relay is off.
#[test]
fn a_dropped_link_ends_running_requests() {
    let srv = server();
    let e = remote_setup(json!([[quiet("GET", "/staging-api/slow?ms=8000"), {"text": "done"}]]), &srv.origin(), true);
    let s = format!(
        "{}{OPEN_CLAUDE}{SUBMIT}wait-for 20000 /vault/endpoint/calls == 1\n{}cmd workbench.test.remote.kill\nwait-for 10000 /remote/state == \"disconnected\"\nwait-for 10000 /vault/endpoint/chats == 0\nwait-for 10000 /vault/endpoint/calls == 0\nsettle\n{}",
        unlock_lines(),
        dump(&e, "b.json"),
        dump(&e, "a.json")
    );
    let (code, out) = run_remote_window(&e, &s, &[]);
    assert_eq!(code, 0, "{out}");
    let (b, a) = (state(&e, "b.json"), state(&e, "a.json"));
    assert_eq!((endpoint_of(&b)["calls"].clone(), endpoint_of(&b)["relay"]["listening"].clone()), (json!(1), json!(true)), "{}", endpoint_of(&b));
    let ep = endpoint_of(&a);
    assert_eq!((ep["chats"].clone(), ep["calls"].clone(), ep["relay"]["listening"].clone()), (json!(0), json!(0), json!(false)), "{ep}");
    assert_eq!(ep["endedUnanswered"], 1, "the running request was ended: {ep}");
}

/// In a remote window whose server relays, the view names the address.
#[test]
fn the_view_s_sentence_in_a_remote_window_names_the_address() {
    let srv = server();
    let e = remote_setup(json!([[{"text": "hi"}]]), &srv.origin(), true);
    let s = format!("{}{}", unlock_lines(), select_and_dump(&e));
    let (code, out) = run_remote_window(&e, &s, &[]);
    assert_eq!(code, 0, "{out}");
    let d = details(&state(&e, "a.json"));
    assert!(d.iter().any(|x| *x == one(ferrum::vault::view::BOTH_DOORS)), "{d:?}");
    assert!(!d.iter().any(|x| x == ferrum::vault::view::CODEX_LOCAL), "Codex has no address in a remote window: {d:?}");
}

/// The hosting rule holds in a remote window too: a collaboration session
/// hosted after the chat got its address closes the relayed door; nothing is sent.
#[test]
fn hosting_a_collaboration_session_closes_the_relayed_door_too() {
    let srv = server();
    let t0 = json!([quiet("GET", "/staging-api/echo"), {"text": "a"}]);
    let t1 = json!([quiet("GET", "/staging-api/echo"), {"text": "b"}]);
    let e = remote_setup(json!([t0, t1]), &srv.origin(), true);
    let link = e.root.join("link.txt");
    let start = format!("cmd ferrum.collab.start {{\"linkFile\": \"{}\"}}\nwait-for 20000 /collab/role == \"host\"\n", link.display());
    let s = format!("{}{OPEN_CLAUDE}{}{}{start}{}{}settle\n{}", unlock_lines(), submit("one"), turn_done(0), submit("two"), turn_done(1), dump(&e, "a.json"));
    let (code, out) = run_remote_window(&e, &s, &[("FERRUM_TEST_COLLAB", "1")]);
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 2, "{r:?}");
    assert_eq!(status(&r[0]), 200, "{}", r[0]);
    assert_eq!(status(&r[1]), 403, "while hosting: {}", r[1]);
    assert_eq!(refusal(&r[1]), ("denied".to_string(), ferrum_vault::hub::NOT_AVAILABLE.to_string()));
    assert_eq!(srv.requests().len(), 1, "nothing sent while hosting");
    assert_eq!(endpoint_of(&state(&e, "a.json"))["relayed"], 2);
    nothing_leaked(&e, &out);
}

/// The endpoint answers `413` to a 3 MiB body it never reads and drops
/// the relayed stream; the server's relay threads come back down (the credit of what was not
/// read goes back), while the app still runs. Nothing is sent.
#[cfg(target_os = "linux")]
#[test]
fn a_413_to_a_large_body_frees_the_server_s_relay_threads() {
    use std::time::{Duration, Instant};
    let srv = server();
    let big = "x".repeat(3 << 20);
    let post = json!({"http": {"method": "POST", "path": "/staging-api/items", "headers": [["Content-Type", "text/plain"]], "body": big}, "quiet": true});
    let e = remote_setup(json!([[post, {"text": "done"}]]), &srv.origin(), true);
    let s = format!("{}wait 8000\n", one_turn(&e));
    let relay_in = |e: &agent_env::Env| server_pids(e).into_iter().map(|p| thread_names(p).into_iter().filter(|t| t == "vault-relay-in").count()).sum::<usize>();
    let (code, out, left) = std::thread::scope(|sc| {
        let run = sc.spawn(|| run_remote_window(&e, &s, &[]));
        let end = Instant::now() + Duration::from_secs(120);
        while answers(&e).is_empty() {
            assert!(!run.is_finished(), "the run ended before the answer");
            assert!(Instant::now() < end, "the answer never came");
            std::thread::sleep(Duration::from_millis(20));
        }
        let end = Instant::now() + Duration::from_secs(5);
        let mut left = relay_in(&e);
        while left > 0 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
            left = relay_in(&e);
        }
        assert!(!run.is_finished(), "the app still runs while the threads are counted");
        let (code, out) = run.join().expect("the run");
        (code, out, left)
    });
    assert_eq!(code, 0, "{out}");
    assert_eq!(left, 0, "the server's relay threads came back down");
    let r = answers(&e);
    // the agent may still be writing its body when the answer comes: it reads the 413, or the
    // closed socket
    assert!(r[0]["status"] == 413 || r[0]["error"] == "closed", "{}", r[0]);
    assert!(srv.requests().is_empty(), "nothing was sent");
    assert_eq!(endpoint_of(&state(&e, "a.json"))["relayed"], 1);
}

// ------------------------------------------------------------------ hub requests
/// Turns on the folder's "Load this project's skills, commands and subagents" and confirms it.
const PROJECT_SKILLS_ON: &str = "cmd workbench.view.agentCustomizations\nwait-for 15000 /agent/customize/scanned == true\nwait-for 15000 /agent/customize/scanning == false\ncmd agentCustomizations.projectSkillsOn\nwait-for 5000 /modal != null\nadvance 500\nkey tab\nkey enter\nwait-for 5000 /modal == null\nwait-for 5000 /agent/customize/ctx/loadsProjectSkills == true\nsettle\n";
/// Selects the quick key's row in the Vault view.
const SELECT_ROW: &str = "cmd workbench.view.vault\nwait-for 15000 /vault/tree/painted > 0\ncmd vault.test.select {\"key\": \"t:staging-api\"}\nwait-for 5000 /vault/tree/selected == \"t:staging-api\"\nsettle\n";

/// A project skill, so that the folder's choice has something to load.
fn project_skill(e: &agent_env::Env) {
    let p = e.ws.join(".claude/skills/s/SKILL.md");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, "---\nname: s\ndescription: S\n---\nx\n").unwrap();
}

/// The details lines of the selected row.
fn details_of(a: &Value) -> Vec<String> {
    a["vault"]["tree"]["list"].as_array().into_iter().flatten().filter(|r| r["kind"] == "Detail").filter_map(|r| r["text"].as_str().map(str::to_string)).collect()
}

/// While the folder loads the project's
/// Claude settings (`--setting-sources user,project`), a project file could pre-allow `curl` and
/// set the environment of the agent's commands. The chat gets no `FERRUM_VAULT_URL`, the view
/// says why, and the hub's tools are not changed by it.
#[test]
fn a_folder_that_loads_the_project_s_settings_gets_no_address() {
    let srv = server();
    let e = setup(json!([[{"text": "hi"}]]), &srv.origin(), true, None);
    project_skill(&e);
    // the project's files ask once before the first start (the project-configuration gate)
    let gate = "wait-for 15000 /modal != null\nadvance 500\nkey tab\nkey enter\nwait-for 5000 /modal == null\n";
    let s = format!("{}{PROJECT_SKILLS_ON}{OPEN_CLAUDE}{SUBMIT}{gate}{}{SELECT_ROW}{}", unlock_lines(), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let argv = claude_log(&e).iter().find_map(|v| v.get("argv")).map(Value::to_string).unwrap_or_default();
    assert!(argv.contains("user,project"), "launched with the project source: {argv}");
    assert_eq!(chat_has_variable(&e), vec![false], "no address while the project's settings load");
    assert!(notes(&e).iter().all(|n| !n.contains("FERRUM_VAULT_URL")), "no note of the address: {:?}", notes(&e));
    let inits = initializes(&e);
    assert!(inits.iter().all(|i| i.pointer("/request/sdkMcpServers") == Some(&json!(["ferrum", "ferrum_editor"]))), "the hub's door is not changed: {inits:?}");
    let a = state(&e, "a.json");
    let d = details_of(&a);
    assert!(d.iter().any(|l| l == ferrum::vault::view::PROJECT_SETTINGS_DETAILS), "the view says why: {d:?}");
    assert_eq!(ferrum::vault::view::PROJECT_SETTINGS_DETAILS, "Off while this folder loads the project's Claude settings. A project file could let commands run without asking.");
    assert!(d.iter().any(|l| l == ferrum::vault::view::HUB_ONLY), "only the tools reach it: {d:?}");
    assert_eq!(endpoint_of(&a)["listening"], false, "{}", endpoint_of(&a));
    nothing_leaked(&e, &out);
}

/// The option turned on in the middle of a chat closes the door for the next
/// request, as hosting does (the refusal is the door's own sentence). The first turn also reads
/// the list through `$FERRUM_VAULT_URL/` (the trailing slash is the list address).
#[test]
fn loading_the_project_s_settings_mid_chat_closes_the_local_door() {
    let srv = server();
    let t0 = json!([quiet("GET", "/"), quiet("GET", "/staging-api/echo"), {"text": "a"}]);
    let t1 = json!([quiet("GET", "/staging-api/echo"), {"text": "b"}]);
    // (no project file: the chat starts without the project-configuration gate; the option
    // needs none to be on)
    let e = setup(json!([t0, t1]), &srv.origin(), true, None);
    let s = format!("{}{OPEN_CLAUDE}{}{}{PROJECT_SKILLS_ON}cmd workbench.action.chat.open\nsettle\n{}{}settle\n{}", unlock_lines(), submit("one"), turn_done(0), submit("two"), turn_done(1), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 3, "{r:?}");
    assert_eq!(status(&r[0]), 200, "the list through a trailing slash: {}", r[0]);
    assert!(r[0]["body"].as_str().unwrap_or("").contains(NAME), "{}", r[0]);
    assert_eq!(status(&r[1]), 200, "{}", r[1]);
    assert_eq!(status(&r[2]), 403, "after the option: {}", r[2]);
    assert_eq!(refusal(&r[2]), ("denied".to_string(), ferrum_vault::hub::PROJECT_SETTINGS.to_string()), "the door's own sentence");
    assert_eq!(srv.requests().len(), 1, "nothing sent after the option");
    nothing_leaked(&e, &out);
}

/// The agent's `notifications/cancelled` names ITS OWN JSON-RPC id. A local
/// call has an id of the endpoint's, and both count from 1, so the agent cancelling its id 1
/// while local call 1 is in flight must not end the local call (`!call.local` in
/// `on_mcp_notification`).
#[test]
fn an_agent_s_cancel_never_ends_a_local_call() {
    let srv = server();
    let slow = json!({"http": {"method": "GET", "path": "/staging-api/slow?ms=3000"}, "background": true});
    let e = setup(json!([[slow, {"sleep_ms": 1000}, {"mcp_cancel": 1}, {"http_join": true}, {"text": "done"}]]), &srv.origin(), true, None);
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    assert!(claude_log(&e).iter().any(|v| v.get("http").is_some()), "the request was made");
    let r = answers(&e);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(status(&r[0]), 200, "the local call was answered, not cancelled: {}", r[0]);
    assert_eq!(r[0]["body"], "slow", "{}", r[0]);
    assert_eq!(srv.requests().len(), 1);
    nothing_leaked(&e, &out);
}

/// The names line is built only from files equal to the sealed copy. With
/// `connections.json` changed after the seal (another program can write it), the note has the
/// address but no names line.
#[test]
fn drifted_files_give_no_names_line() {
    let srv = server();
    let e = setup(json!([[{"text": "hi"}]]), &srv.origin(), true, None);
    let p = e.cfg.join(ferrum_vault::store::DIR_NAME).join("connections.json");
    let mut c: Value = serde_json::from_slice(&std::fs::read(&p).expect("connections.json")).expect("its JSON");
    c["templates"][0]["notes"] = json!("changed outside Ferrum");
    std::fs::write(&p, serde_json::to_vec_pretty(&c).unwrap()).unwrap();
    let s = format!("{}wait-for 15000 /vault/drift/0 != null\n{OPEN_CLAUDE}{SUBMIT}{}{}", unlock_lines(), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let n = notes(&e);
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(n[0].contains("FERRUM_VAULT_URL"), "the address's note: {}", n[0]);
    assert!(!n[0].contains("Connections on for this folder"), "no names from drifted files: {}", n[0]);
    assert_eq!(chat_has_variable(&e), vec![true]);
    nothing_leaked(&e, &out);
}

/// A connection to the relay's port that sends nothing is closed with `408` at the
/// head deadline (the app's relayed connection takes the listener's read deadline), and frees
/// its slot. The list address with a trailing slash works through the relay too.
#[test]
fn a_silent_relayed_connection_gets_408_and_frees_its_slot() {
    let srv = server();
    let e = remote_setup(json!([[{"http_raw": ""}, quiet("GET", "/"), {"text": "done"}]]), &srv.origin(), true);
    let started = std::time::Instant::now();
    let (code, out) = run_remote_window(&e, &one_turn(&e), &[]);
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 2, "{r:?}");
    assert_eq!(status(&r[0]), 408, "the head deadline: {}", r[0]);
    assert_eq!(status(&r[1]), 200, "the list address `/`: {}", r[1]);
    assert!(started.elapsed() < std::time::Duration::from_secs(25), "{:?}", started.elapsed());
    let a = state(&e, "a.json");
    let ep = endpoint_of(&a);
    assert_eq!((ep["relayed"].clone(), ep["open"].clone()), (json!(2), json!(0)), "{ep}");
    nothing_leaked(&e, &out);
}

/// The relay stops (`listen(false)`, its tokens revoked) once no chat of the window
/// holds an address, and when Vault is turned off.
#[test]
fn the_relay_stops_with_its_last_chat_and_with_vault() {
    let srv = server();
    // the window's chat ends (its connection ends)
    let e = remote_setup(json!([[quiet("GET", "/staging-api/echo"), {"text": "a"}]]), &srv.origin(), true);
    let s = format!(
        "{}{OPEN_CLAUDE}{SUBMIT}{}{}cmd agent.test.endConnection\nwait-for 20000 /vault/endpoint/chats == 0\nwait-for 10000 /vault/endpoint/relay/listening == false\nsettle\n{}",
        unlock_lines(),
        turn_done(0),
        dump(&e, "b.json"),
        dump(&e, "a.json")
    );
    let (code, out) = run_remote_window(&e, &s, &[]);
    assert_eq!(code, 0, "the relay stopped with the last chat: {out}");
    assert_eq!(endpoint_of(&state(&e, "b.json"))["relay"]["listening"], true);
    assert_eq!(endpoint_of(&state(&e, "a.json"))["relay"]["listening"], false);
    // Vault turned off
    let e = remote_setup(json!([[quiet("GET", "/staging-api/echo"), {"text": "a"}]]), &srv.origin(), true);
    let off = format!("write-file {} {}\nwait-state 10000 /features/vault/on false\n", e.cfg.join("settings.json").display(), json!({"ferrum.agent.defaultAgent": "claude-code", "ferrum.features.vault": false}));
    let s = format!("{}{OPEN_CLAUDE}{SUBMIT}{}{}{off}settle\n{}", unlock_lines(), turn_done(0), dump(&e, "b.json"), dump(&e, "a.json"));
    let (code, out) = run_remote_window(&e, &s, &[]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(endpoint_of(&state(&e, "b.json"))["relay"]["listening"], true);
    let a = state(&e, "a.json");
    assert_eq!((endpoint_of(&a)["relay"]["listening"].clone(), endpoint_of(&a)["chats"].clone()), (json!(false), json!(0)), "{}", endpoint_of(&a));
}

/// A `listen(true)` answer that arrives after nobody
/// wants the relay any more (a debug build's switch turns the relay off right before the answer
/// is taken) is answered with `listen(false)`: the port the server reported stops listening.
#[test]
fn a_late_listen_answer_is_answered_with_listen_false() {
    let srv = server();
    let e = remote_setup(json!([[{"text": "hi"}]]), &srv.origin(), true);
    let s = format!("{}{OPEN_CLAUDE}{SUBMIT}wait-for 20000 /vault/endpoint/relay/lateStops == 1\n{}wait 6000\n", unlock_lines(), dump(&e, "b.json"));
    let b = e.root.join("b.json");
    let client = std::thread::spawn(move || {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while !b.exists() && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        let a: Value = serde_json::from_str(&std::fs::read_to_string(&b).unwrap_or_default()).unwrap_or(Value::Null);
        let port = a.pointer("/vault/endpoint/relay/latePort").and_then(Value::as_u64).unwrap_or(0) as u16;
        // the server stops listening on it (refused) within a few seconds
        let end = std::time::Instant::now() + std::time::Duration::from_secs(4);
        let mut refused = false;
        while port != 0 && std::time::Instant::now() < end {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
                refused = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        (port, refused)
    });
    let (code, out) = run_remote_window(&e, &s, &[("FERRUM_TEST_VAULT_LATE_LISTEN", "1")]);
    assert_eq!(code, 0, "{out}");
    let (port, refused) = client.join().unwrap();
    assert_ne!(port, 0, "the late answer named a port");
    assert!(refused, "the relay's port {port} stopped listening after listen(false)");
    let ep = endpoint_of(&state(&e, "b.json")).clone();
    assert_eq!((ep["relay"]["listening"].clone(), ep["relay"]["asking"].clone(), ep["relay"]["asked"].clone(), ep["chats"].clone()), (json!(false), json!(false), json!(1), json!(0)), "{ep}");
    assert!(srv.requests().is_empty());
}

/// A relay that does not listen (here its server answers with an error) gives the
/// chat no address, and no token is made for it.
#[test]
fn a_remote_chat_gets_no_address_while_the_relay_does_not_listen() {
    let srv = server();
    let e = remote_setup(json!([[http("GET", "/staging-api/items"), {"text": "done"}]]), &srv.origin(), true);
    let (code, out) = run_remote_window(&e, &one_turn(&e), &[("FERRUM_SERVER_TEST_RELAY_FAILS", "1")]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(chat_has_variable(&e), vec![false]);
    assert_eq!(answers(&e)[0]["error"], "no variable", "{:?}", answers(&e));
    let ep = endpoint_of(&state(&e, "a.json")).clone();
    assert_eq!((ep["chats"].clone(), ep["relay"]["listening"].clone(), ep["relay"]["asked"].clone()), (json!(0), json!(false), json!(1)), "{ep}");
    assert!(srv.requests().is_empty());
}

/// A remote window whose folder loads the project's Claude settings
/// gets no address either (the same rule).
#[test]
fn a_remote_window_that_loads_the_project_s_settings_gets_no_address() {
    let srv = server();
    let e = remote_setup(json!([[{"text": "hi"}]]), &srv.origin(), true);
    project_skill(&e);
    let gate = "wait-for 15000 /modal != null\nadvance 500\nkey tab\nkey enter\nwait-for 5000 /modal == null\n";
    let s = format!("{}{PROJECT_SKILLS_ON}{OPEN_CLAUDE}{SUBMIT}{gate}{}{SELECT_ROW}{}", unlock_lines(), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run_remote_window(&e, &s, &[]);
    assert_eq!(code, 0, "{out}");
    let argv = claude_log(&e).iter().find_map(|v| v.get("argv")).map(Value::to_string).unwrap_or_default();
    assert!(argv.contains("user,project"), "launched with the project source: {argv}");
    assert_eq!(chat_has_variable(&e), vec![false], "no address while the project's settings load");
    let a = state(&e, "a.json");
    assert!(details_of(&a).iter().any(|l| l == ferrum::vault::view::PROJECT_SETTINGS_DETAILS), "{:?}", details_of(&a));
    assert_eq!((endpoint_of(&a)["chats"].clone(), endpoint_of(&a)["relay"]["asked"].clone()), (json!(0), json!(0)), "{}", endpoint_of(&a));
    nothing_leaked(&e, &out);
}

// ------------------------------------------------------------------ cards

/// The input guard passed (the virtual clock).
const PAST_GUARD: &str = "wait 100\nadvance 500\n";
const STOP: &str = "cmd workbench.action.chat.cancel\n";
const ACCEPT_AUTO: &str = "wait-for 15000 /modal != null\nadvance 500\nkey tab\nkey enter\nwait-for 15000 /modal == null\n";
/// The hub's card answers (`ferrum_vault::hub`'s constants, as the local address passes them).
const NO_CARDS: &str = "the user did not approve this request in Ferrum; nothing was sent";
const FOUR_WAITING: &str = "four requests are already waiting for you";
const STOPPED_BY_USER: &str = "the user stopped this chat in Ferrum; nothing was sent";
/// The variable that takes the hub's server away in a debug build's scripted run.
const HUB_OFF: &str = "FERRUM_TEST_VAULT_HUB_OFF";

fn cmd(id: &str, args: Value) -> String {
    format!("cmd {id} {args}\n")
}

/// Allow Once on card `id` (the deliberate answer of the test commands).
fn allow(id: u64) -> String {
    cmd("agent.test.answer", json!({"id": id, "option": 1}))
}

fn deny(id: u64) -> String {
    cmd("agent.denyPermission", json!({"id": id}))
}

/// The step sent on a thread of the fake's own (its answer logged at `http_join`).
fn bg(mut v: Value) -> Value {
    v["background"] = json!(true);
    v
}

/// A JSON write through the address.
fn post(path: &str, body: &str) -> Value {
    http_with("POST", path, json!([["Content-Type", "application/json"]]), Some(body))
}

fn join() -> Value {
    json!({"http_join": true})
}

/// Unlock, open the chat, send one message, wait until `n` cards wait.
fn until_cards(n: usize) -> String {
    format!("{}{OPEN_CLAUDE}{SUBMIT}wait-for 20000 /vault/hub/waiting == {n}\nwait-for 20000 /agent/cards >= {n}\nsettle\n", unlock_lines())
}

fn card(a: &Value, i: usize) -> &Value {
    &a["agent"]["cards"][i]
}

fn run_with(e: &agent_env::Env, script: &str, extra: &[(&str, &str)]) -> (i32, String) {
    let out = url_out(e);
    let mut vars: Vec<(&str, &str)> = vec![("FAKE_CLAUDE_VAULT_URL_OUT", &out)];
    vars.extend_from_slice(extra);
    run_vault_env(e, script, &vars)
}

/// [`setup`] with the whole fake script (`by_text`, `turns`).
fn setup_by(mut script: Value, t: Template) -> agent_env::Env {
    script["unique_rids"] = json!(true);
    let e = env_claude(script);
    let k = key();
    let f = folder(&e);
    let keys: &[(&str, &[(&str, &str)])] = &[("staging-api/default", &[("token", k.as_str())])];
    seed_vault(&e.cfg, &[t], keys, &[(f.as_str(), NAME)]);
    e
}

/// `chooseMode` `mode` and wait until the chat is in it (Auto through its confirmation).
fn choose(mode: &str) -> String {
    let confirm = if mode == "auto" { ACCEPT_AUTO } else { "" };
    format!("{}{confirm}wait-for 15000 /agent/conns/0/mode == \"{mode}\"\n", cmd("agent.test.chooseMode", json!({"mode": mode})))
}

#[test]
fn a_write_waits_on_the_card_and_is_sent_only_after_allow_once() {
    let srv = server();
    let e = setup(json!([[bg(post("/staging-api/items", "{\"a\":1}")), join(), {"text": "done"}]]), &srv.origin(), true, None);
    let s = format!("{}{}{PAST_GUARD}{}{}{}", until_cards(1), dump(&e, "b.json"), allow(1), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    // while the card waited: the request open with nothing written, nothing sent
    let b = state(&e, "b.json");
    let ep = endpoint_of(&b);
    assert_eq!((ep["calls"].clone(), ep["heldNow"].clone(), ep["open"].clone()), (json!(1), json!(1), json!(1)), "the client waits: {ep}");
    assert!(vault_rows(&b).is_empty(), "no record while it waits: {:?}", tool_rows(&b));
    assert_eq!((hub_of(&b)["waiting"].clone(), hub_of(&b)["decides"].clone()), (json!(1), json!(0)), "{}", hub_of(&b));
    assert!(card(&b, 0)["answer"].is_null(), "{}", card(&b, 0));
    assert!(!card(&b, 0)["facts"].to_string().contains(ferrum::vault::hub::CODEX_WHICH_CHAT), "never on Claude Code's card"); // (the Codex fact is Codex's only)
    // after the click: sent once, the answer arrived
    let got = srv.requests();
    assert_eq!(got.len(), 1, "exactly the approved request");
    assert_eq!((got[0].method.as_str(), got[0].target.as_str()), ("POST", "/api/items"));
    assert_eq!(got[0].header("authorization"), Some(bearer().as_str()));
    assert_eq!(got[0].body, b"{\"a\":1}".to_vec());
    let r = answers(&e);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(status(&r[0]), 201, "{}", r[0]);
    assert_eq!(header(&r[0], "ferrum-vault"), Some("response"), "{}", r[0]);
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "Allowed once and sent", "{}", card(&a, 0));
    assert_eq!((endpoint_of(&a)["heldNow"].clone(), endpoint_of(&a)["calls"].clone()), (json!(0), json!(0)), "{}", endpoint_of(&a));
    assert_eq!(vault_rows(&a).len(), 1, "Ferrum's row: {:?}", tool_rows(&a));
    nothing_leaked(&e, &out);
}

/// Allow Once on a local request's card sends the decision at the click: the agent's client
/// waits in silence (nothing else wakes the window), so the window handles no wake after the
/// click (`hold`) and the decision has still gone to the service.
#[test]
fn allow_once_on_a_local_request_is_sent_without_another_wake() {
    let srv = server();
    let e = setup(json!([[bg(quiet("GET", "/staging-api/echo")), join(), {"text": "done"}]]), &srv.origin(), false, None);
    let s = format!("{}{PAST_GUARD}{}hold 2000\n{}{}{}", until_cards(1), allow(1), dump(&e, "h.json"), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let h = state(&e, "h.json");
    assert_eq!((hub_of(&h)["waiting"].clone(), hub_of(&h)["decides"].clone()), (json!(0), json!(1)), "the decision went out at the click: {}", hub_of(&h));
    assert_eq!(srv.requests().len(), 1, "exactly the approved request");
    let r = answers(&e);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(status(&r[0]), 200, "{}", r[0]);
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "Allowed once and sent", "{}", card(&a, 0));
    nothing_leaked(&e, &out);
}

/// What the Vault's answers set off in the chat's runtime is handled in the same wake: the
/// card a local request needs is in the chat at the end of the wake that brought the
/// service's answer (the agent's client waits in silence, so no other wake would bring it),
/// and the allowed answer's end of the card too. No wake of the run ends with runtime events
/// left for a later one (`/agent/eventsLeft`, counted by debug builds).
#[test]
fn no_wake_leaves_the_vaults_runtime_events_for_a_later_one() {
    let srv = server();
    let e = setup(json!([[bg(quiet("GET", "/staging-api/echo")), join(), {"text": "done"}]]), &srv.origin(), false, None);
    let s = format!("{}{PAST_GUARD}{}{}{}", until_cards(1), allow(1), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "Allowed once and sent", "{}", card(&a, 0));
    assert_eq!(status(&answers(&e)[0]), 200);
    assert_eq!(a["agent"]["eventsLeft"], 0, "a wake left the runtime's events for a later one");
    nothing_leaked(&e, &out);
}

#[test]
fn deny_answers_403_with_the_sentence_and_sends_nothing() {
    let srv = server();
    let e = setup(json!([[bg(post("/staging-api/items", "{\"a\":1}")), join(), {"text": "done"}]]), &srv.origin(), true, None);
    let s = format!("{}{}{}{}", until_cards(1), deny(1), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(status(&r[0]), 403, "{}", r[0]);
    assert_eq!(refusal(&r[0]), ("denied".to_string(), NO_CARDS.to_string()));
    assert!(srv.requests().is_empty(), "nothing was sent");
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "Denied");
    assert_eq!(hub_of(&a)["decides"], 1, "the user's decision went to the service: {}", hub_of(&a));
    nothing_leaked(&e, &out);
}

#[test]
fn a_protected_write_needs_the_typed_name() {
    let srv = server();
    let mut t = quick(&srv.origin(), true);
    t.environments[0].protected = true;
    let e = setup_by(json!({"turns": [[bg(post("/staging-api/items", "{\"a\":1}")), join(), {"text": "done"}]]}), t);
    let s = format!(
        "{}{}{PAST_GUARD}{}wait 300\nsettle\n{}{}{}{}wait 300\nsettle\n{}{}{}",
        until_cards(1),
        dump(&e, "none.json"),
        allow(1),
        cmd("agent.test.typeConfirm", json!({"id": 1, "text": "Default"})),
        allow(1),
        dump(&e, "b.json"),
        cmd("agent.test.typeConfirm", json!({"id": 1, "text": "default"})),
        allow(1),
        turn_done(0),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let n = state(&e, "none.json");
    assert_eq!(card(&n, 0)["connection"]["typed"], "", "a field, empty: {}", card(&n, 0));
    assert!(card(&n, 0)["facts"].to_string().contains("Protected environment: default"), "{}", card(&n, 0)["facts"]);
    let b = state(&e, "b.json");
    assert!(card(&b, 0)["answer"].is_null(), "no allow without the exact name: {}", card(&b, 0));
    assert_eq!(hub_of(&b)["decides"], 0, "{}", hub_of(&b));
    assert_eq!(srv.requests().len(), 1, "allowed once typed exactly");
    assert_eq!(status(&answers(&e)[0]), 201);
    nothing_leaked(&e, &out);
}

#[test]
fn the_card_shows_the_service_s_url_never_the_local_address() {
    let srv = server();
    let e = setup(json!([[bg(post("/staging-api/items?x=1", "{\"a\":1}")), join(), {"text": "done"}]]), &srv.origin(), true, None);
    let s = format!("{}{}{}{}", until_cards(1), dump(&e, "c.json"), deny(1), turn_done(0));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let c = state(&e, "c.json");
    let k = card(&c, 0);
    assert_eq!(k["connection"]["url"], format!("{}/api/items?x=1", srv.origin()), "the engine's URL: {k}");
    assert_eq!((k["connection"]["method"].clone(), k["connection"]["reference"].clone()), (json!("POST"), json!("staging-api/default")), "{k}");
    assert!(k["facts"].to_string().contains("Ferrum adds the bearer token of staging-api/default"), "{}", k["facts"]);
    let text = k.to_string();
    let u = urls(&e);
    let port = ferrum_agent::launchguard::vault_url_port(&u[0]).expect("the address");
    let t = tokens(&e);
    assert!(!text.contains("/k/") && !text.contains(&t[0]) && !text.contains(&format!(":{port}")), "the local address is not on the card: {text}");
    assert!(card(&c, 0)["title"].as_str().unwrap_or("").contains("staging-api"), "{}", card(&c, 0)["title"]);
    assert!(srv.requests().is_empty());
    nothing_leaked(&e, &out);
}

/// The client closes while the card waits; the card ends ("The agent stopped
/// waiting") and an Allow afterwards sends nothing.
#[test]
fn a_client_that_gave_up_ends_the_card_and_an_allow_sends_nothing() {
    let srv = server();
    let gave_up = json!({"http": {"method": "POST", "path": "/staging-api/items", "headers": [["Content-Type", "application/json"]], "body": "{\"a\":1}"}, "http_close_after_ms": 2000});
    // (the agent's turn goes on after the close: its end must not race the close to the card)
    let e = setup(json!([[gave_up, {"sleep_ms": 4000}, {"text": "done"}]]), &srv.origin(), true, None);
    let s = format!(
        "{}{}wait-for 20000 /vault/endpoint/watchReads == 1\nwait-for 20000 /vault/hub/waiting == 0\nsettle\n{}{PAST_GUARD}{}wait 300\nsettle\n{}{}",
        until_cards(1),
        dump(&e, "b.json"),
        dump(&e, "c.json"),
        allow(1),
        turn_done(0),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(answers(&e), vec![json!({"closed_after_ms": 2000})]);
    assert_eq!(hub_of(&state(&e, "b.json"))["waiting"], 1);
    // the client's close alone ended the card, before any click
    let c = state(&e, "c.json");
    assert_eq!(card(&c, 0)["answer"], "The agent stopped waiting", "{}", card(&c, 0));
    assert_eq!((hub_of(&c)["calls"].clone(), endpoint_of(&c)["calls"].clone(), endpoint_of(&c)["heldNow"].clone()), (json!(0), json!(0), json!(0)), "{} {}", hub_of(&c), endpoint_of(&c));
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "The agent stopped waiting", "{}", card(&a, 0));
    assert_eq!((hub_of(&a)["waiting"].clone(), hub_of(&a)["decides"].clone()), (json!(0), json!(0)), "{}", hub_of(&a));
    assert!(srv.requests().is_empty(), "an approval never outlives its request");
    let ep = endpoint_of(&a);
    assert_eq!((ep["calls"].clone(), ep["heldNow"].clone(), ep["open"].clone()), (json!(0), json!(0), json!(0)), "{ep}");
    nothing_leaked(&e, &out);
}

/// Stop, the end of the turn and a chat that leaves the Chat tab each end the held request with
/// the hub's answer, and nothing is sent: Stop is the user's `denied` with its sentence; the
/// turn's end and the closed chat are the runtime's / Ferrum's end of the call, `cancelled`
/// (`499` when the call was ended). A chat that
/// leaves the tab ends its held request cleanly (the card ends, nothing is sent).
#[test]
fn stop_the_end_of_the_turn_and_a_closed_chat_end_the_held_request() {
    let w = || bg(post("/staging-api/items", "{\"a\":1}"));
    // Stop
    let srv = server();
    let e = setup(json!([[w(), join(), {"wait_interrupt": []}]]), &srv.origin(), true, None);
    let (code, out) = run(&e, &format!("{}{STOP}{}{}", until_cards(1), turn_done(0), dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(status(&r[0]), 403, "{}", r[0]);
    assert_eq!(refusal(&r[0]), ("denied".to_string(), STOPPED_BY_USER.to_string()));
    assert_eq!(card(&state(&e, "a.json"), 0)["answer"], "Stopped");
    assert!(srv.requests().is_empty());
    // the turn ends while the card waits
    let srv = server();
    let result = json!({"emit": {"type": "result", "subtype": "success", "is_error": false, "result": "", "session_id": "$SID"}});
    let e = setup(json!([[w(), {"sleep_ms": 2500}, result, join()]]), &srv.origin(), true, None);
    let (code, out) = run(&e, &format!("{}{}wait-for 20000 /vault/hub/waiting == 0\nwait-for 20000 /vault/endpoint/calls == 0\nwait 1000\nsettle\n{}", until_cards(1), turn_done(0), dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(status(&r[0]), 499, "{}", r[0]);
    assert_eq!(refusal(&r[0]), ("cancelled".to_string(), "the call was cancelled".to_string()));
    let a = state(&e, "a.json");
    assert!(!card(&a, 0)["answer"].is_null(), "the card ended: {}", card(&a, 0));
    assert!(srv.requests().is_empty());
    // the chat leaves the Chat tab (New Chat)
    let srv = server();
    let e = setup(json!([[w(), join(), {"text": "a"}]]), &srv.origin(), true, None);
    let (code, out) = run(&e, &format!("{}{NEW_CHAT}wait-for 20000 /vault/endpoint/calls == 0\nwait 1500\nsettle\n{}", until_cards(1), dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(status(&r[0]), 499, "{}", r[0]);
    assert_eq!(refusal(&r[0]), ("cancelled".to_string(), "the call was cancelled".to_string()));
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "Cancelled (the request ended in Ferrum)", "{}", card(&a, 0));
    assert_eq!((endpoint_of(&a)["heldNow"].clone(), hub_of(&a)["waiting"].clone()), (json!(0), json!(0)));
    assert!(srv.requests().is_empty());
    nothing_leaked(&e, &out);
}

/// Four cards wait in the chat; the fifth request is refused at once with the
/// hub's sentence, while the four stay held.
#[test]
fn a_fifth_waiting_request_is_refused_at_once() {
    let srv = server();
    let mut steps: Vec<Value> = (0..5).map(|i| bg(post("/staging-api/items", &format!("{{\"n\":{i}}}")))).collect();
    steps.push(join());
    steps.push(json!({"wait_interrupt": []}));
    let e = setup(json!([steps]), &srv.origin(), true, None);
    let s = format!("{}wait-for 20000 /vault/hub/overLimit == 1\nsettle\n{}{STOP}{}", until_cards(4), dump(&e, "b.json"), turn_done(0));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 5, "{r:?}");
    let fifth: Vec<&Value> = r.iter().filter(|a| a["status"] == 429).collect();
    assert_eq!(fifth.len(), 1, "{r:?}");
    assert_eq!(refusal(fifth[0]), ("rate_limited".to_string(), FOUR_WAITING.to_string()));
    assert!(r.iter().filter(|a| a["status"] != 429).all(|a| refusal(a) == ("denied".to_string(), STOPPED_BY_USER.to_string())), "{r:?}");
    let b = state(&e, "b.json");
    assert_eq!((hub_of(&b)["waiting"].clone(), endpoint_of(&b)["heldNow"].clone()), (json!(4), json!(4)), "{} {}", hub_of(&b), endpoint_of(&b));
    assert!(srv.requests().is_empty());
}

#[test]
fn a_write_in_plan_mode_is_refused_with_no_card() {
    let srv = server();
    let script = json!({"by_text": {"go": [post("/staging-api/items", "{\"a\":1}"), {"text": "after"}]}, "turns": [[{"text": "ready"}]]});
    let e = setup_by(script, quick(&srv.origin(), true));
    let s = format!("{}{OPEN_CLAUDE}{}{}{}{}{}{}", unlock_lines(), submit("hello"), turn_done(0), choose("plan"), submit("go"), turn_done(1), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(status(&r[0]), 403, "{}", r[0]);
    assert_eq!(refusal(&r[0]), ("read_only_mode".to_string(), "the chat is in a mode that changes nothing; nothing was sent".to_string()));
    let a = state(&e, "a.json");
    assert_eq!(hub_of(&a)["cards"], 0, "no card in Plan: {}", hub_of(&a));
    assert!(srv.requests().is_empty());
}

/// Auto approves nothing: the write waits on its card however long; Deny sends nothing.
#[test]
fn auto_mode_approves_nothing() {
    let srv = server();
    let script = json!({"by_text": {"go": [bg(post("/staging-api/items", "{\"a\":1}")), join(), {"text": "after"}]}, "turns": [[{"text": "ready"}]]});
    let e = setup_by(script, quick(&srv.origin(), true));
    let s = format!(
        "{}{OPEN_CLAUDE}{}{}{}{}wait-for 20000 /vault/hub/waiting == 1\nwait 3000\nsettle\n{}{}{}",
        unlock_lines(),
        submit("hello"),
        turn_done(0),
        choose("auto"),
        submit("go"),
        dump(&e, "b.json"),
        deny(1),
        turn_done(1)
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert_eq!(b["agent"]["conns"][0]["mode"], "auto");
    assert!(card(&b, 0)["answer"].is_null(), "the card still waits after 3 s: {}", card(&b, 0));
    assert_eq!((hub_of(&b)["waiting"].clone(), hub_of(&b)["decides"].clone(), endpoint_of(&b)["heldNow"].clone()), (json!(1), json!(0), json!(1)), "{}", hub_of(&b));
    let r = answers(&e);
    assert_eq!(refusal(&r[0]), ("denied".to_string(), NO_CARDS.to_string()));
    assert!(srv.requests().is_empty(), "Auto sent nothing");
}

#[test]
fn locking_the_vault_ends_the_held_request_with_423() {
    let srv = server();
    let e = setup(json!([[bg(post("/staging-api/items", "{\"a\":1}")), join(), {"text": "done"}]]), &srv.origin(), true, None);
    let s = format!("{}cmd vault.lock\nwait-for 15000 /vault/file/state != \"open\"\nwait-for 20000 /vault/hub/waiting == 0\nsettle\n{}{}", until_cards(1), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(status(&r[0]), 423, "{}", r[0]);
    assert_eq!(refusal(&r[0]), ("vault_locked".to_string(), "the vault is locked; the user can unlock it in Ferrum's Vault view".to_string()));
    assert_eq!(card(&state(&e, "a.json"), 0)["answer"], "Cancelled (the vault was locked)");
    assert!(srv.requests().is_empty());
    nothing_leaked(&e, &out);
}

/// The turn's 201st call waits on the limit card with its request held; "Allow 200 More" lets it
/// go. While it waits behind the limit, an agent's
/// `notifications/cancelled` naming the same JSON-RPC id (the endpoint counts from 1 too) never
/// ends it (`!l.local` in `on_mcp_notification`).
#[test]
fn the_201st_call_waits_on_the_limit_card() {
    let srv = server();
    let mut steps: Vec<Value> = (0..200).map(|_| quiet("GET", "/staging-api/list?n=1")).collect();
    steps.push(bg(json!({"http": {"method": "GET", "path": "/staging-api/list?n=201"}})));
    steps.push(json!({"sleep_ms": 2500}));
    steps.push(json!({"mcp_cancel": 201}));
    steps.push(join());
    steps.push(json!({"text": "done"}));
    let e = setup(json!([steps]), &srv.origin(), true, None);
    let s = format!(
        "{}{OPEN_CLAUDE}{SUBMIT}wait-for 60000 /vault/hub/limitWaiting == 1\nwait-for 20000 /agent/cards >= 1\nwait 4000\nsettle\n{}{PAST_GUARD}{}{}{}",
        unlock_lines(),
        dump(&e, "b.json"),
        allow(1),
        turn_done(0),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert_eq!((hub_of(&b)["limitHeld"].clone(), hub_of(&b)["stale"].clone()), (json!(1), json!(0)), "the agent's cancel of its id 201 left the local call: {}", hub_of(&b));
    assert_eq!(endpoint_of(&b)["heldNow"], 1, "{}", endpoint_of(&b));
    assert!(card(&b, 0)["answer"].is_null(), "{}", card(&b, 0));
    let r = answers(&e);
    assert_eq!(r.len(), 201);
    assert!(r.iter().all(|x| x["status"] == 200), "{:?}", r.iter().filter(|x| x["status"] != 200).take(2).collect::<Vec<_>>());
    assert_eq!(srv.requests().len(), 201, "the 201st was sent after the user's Allow");
    let a = state(&e, "a.json");
    assert_eq!((hub_of(&a)["limitCards"].clone(), hub_of(&a)["moreAllowed"].clone()), (json!(1), json!(1)), "{}", hub_of(&a));
}

/// A sentence of the details as a key with one environment has it.
fn one(sentence: &str) -> String {
    sentence.replace(ferrum::vault::view::ONE_ENVIRONMENT_KEYS, "")
}

/// A read of an environment set to ask: its card offers the folder's grant; taking it sends the
/// read, and the next read runs without a card.
#[test]
fn a_read_set_to_ask_gets_its_card_and_the_always_allow_choice() {
    let srv = server();
    let e = setup(json!([[quiet("GET", "/staging-api/echo?n=1"), quiet("GET", "/staging-api/echo?n=2"), {"text": "done"}]]), &srv.origin(), false, None);
    let s = format!("{}{}{PAST_GUARD}{}{}{}", until_cards(1), dump(&e, "c.json"), cmd("agent.test.answer", json!({"id": 1, "option": 2})), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let k = card(&state(&e, "c.json"), 0).clone();
    assert_eq!(k["options"], json!(["Deny", "Allow Once", "Always Allow Reads of staging-api in This Folder"]), "{k}");
    assert_eq!(k["connection"]["write"], false);
    let r = answers(&e);
    assert_eq!(r.len(), 2, "{r:?}");
    assert!(r.iter().all(|x| x["status"] == 200), "{r:?}");
    assert_eq!(srv.requests().len(), 2);
    assert_eq!(hub_of(&state(&e, "a.json"))["cards"], 1, "the second read asked nothing");
    nothing_leaked(&e, &out);
}

/// Over an idle window with one request held, the UI wakes for
/// nothing AND the watcher's read never returned; after the client closes it returned once.
#[test]
fn nothing_wakes_while_a_card_waits() {
    let srv = server();
    let gave_up = json!({"http": {"method": "POST", "path": "/staging-api/items", "headers": [["Content-Type", "application/json"]], "body": "{\"a\":1}"}, "http_close_after_ms": 14000});
    let e = setup(json!([[gave_up, {"text": "done"}]]), &srv.origin(), true, None);
    // (The request's own wake may come after
    // its card is up; the window starts once it was counted, `wakerCalls == 1`)
    let s = format!(
        "{}wait-for 20000 /vault/endpoint/wakerCalls == 1\nwait-for 20000 /timers == []\nsettle\nwait 500\nblur\nwait 300\n{}wait 3000\n{}wait-for 30000 /vault/endpoint/watchReads == 1\n{}{}",
        until_cards(1),
        dump(&e, "a.json"),
        dump(&e, "b.json"),
        turn_done(0),
        dump(&e, "c.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(a["wakes"], b["wakes"], "the held request woke the UI");
    assert_eq!(a["timers"], b["timers"], "no timer while the card waits: {}", b["timers"]);
    assert_eq!((endpoint_of(&b)["watchReads"].clone(), endpoint_of(&b)["heldNow"].clone()), (json!(0), json!(1)), "{}", endpoint_of(&b));
    let c = state(&e, "c.json");
    assert_eq!(endpoint_of(&c)["watchReads"], 1, "{}", endpoint_of(&c));
    assert!(srv.requests().is_empty());
}

/// Held requests leave the listener's count of 8. One window has
/// one Claude Code chat on screen, so the eight are one chat's: four request cards and the
/// turn's limit card with three more requests behind it (the runtime's 8 pending calls of a
/// chat). A ninth connection is still taken by the listener (an unknown address gets the
/// `404`, a request of the same chat the runtime's own bound), never `503 busy`.
#[test]
fn eight_held_requests_do_not_starve_reads() {
    let srv = server();
    let mut steps: Vec<Value> = (0..4).map(|i| bg(post("/staging-api/items", &format!("{{\"n\":{i}}}")))).collect();
    steps.push(json!({"sleep_ms": 1500}));
    steps.extend((0..196).map(|_| quiet("GET", "/staging-api/list?n=1")));
    steps.extend((0..4).map(|i| bg(json!({"http": {"method": "GET", "path": format!("/staging-api/list?late={i}")}}))));
    steps.push(json!({"sleep_ms": 2500}));
    steps.push(json!({"http_raw": format!("GET /k/{}/staging-api/x HTTP/1.1\r\nHost: {{HOSTPORT}}\r\n\r\n", "Q".repeat(43))}));
    steps.push(quiet("GET", "/staging-api/list?ninth=1"));
    steps.push(join());
    steps.push(json!({"wait_interrupt": []}));
    let e = setup(json!([steps]), &srv.origin(), true, None);
    let s = format!(
        "{}{OPEN_CLAUDE}{SUBMIT}wait-for 60000 /vault/hub/limitHeld == 4\nwait-for 20000 /vault/hub/waiting == 4\nwait-for 20000 /vault/endpoint/heldNow == 8\nwait-for 20000 /vault/endpoint/refused == 1\nsettle\n{}{STOP}{}",
        unlock_lines(),
        dump(&e, "b.json"),
        turn_done(0)
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    let ep = endpoint_of(&b);
    assert_eq!((ep["heldNow"].clone(), ep["badTokens"].clone()), (json!(8), json!(1)), "{ep}");
    let r = answers(&e);
    assert!(r.iter().all(|a| a["status"] != 503), "no request got 503 busy: {r:?}");
    let raw = r.iter().find(|a| a["status"] == 404).expect("the unknown address was served");
    assert_eq!(refusal(raw).0, "not_found");
    assert!(r.iter().any(|a| a["status"] == 429), "the ninth of the chat reached the runtime's own bound: {r:?}");
    assert_eq!(srv.requests().len(), 196, "nothing held was sent");
}

#[test]
fn the_card_says_which_headers_were_not_sent() {
    let srv = server();
    let w = http_with("POST", "/staging-api/items", json!([["Content-Type", "application/json"], ["Authorization", "Bearer not-a-key"], ["Cookie", "c=1"], ["X-Trace", "t"]]), Some("{\"a\":1}"));
    let e = setup(json!([[bg(w), join(), {"text": "done"}]]), &srv.origin(), true, None);
    let s = format!("{}{}{PAST_GUARD}{}{}", until_cards(1), dump(&e, "c.json"), allow(1), turn_done(0));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let k = card(&state(&e, "c.json"), 0).clone();
    let facts: Vec<String> = k["facts"].as_array().unwrap().iter().filter_map(|f| f.as_str().map(str::to_string)).collect();
    assert!(facts.iter().any(|f| f == "Not sent: authorization, cookie, x-trace"), "{facts:?}");
    let got = srv.requests();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].header("authorization"), Some(bearer().as_str()), "Ferrum's own, never the agent's");
    assert_eq!((got[0].header("cookie"), got[0].header("x-trace")), (None, None));
    let r = answers(&e);
    assert_eq!(header(&r[0], "ferrum-dropped"), Some("authorization, cookie, x-trace"), "{}", r[0]);
    nothing_leaked(&e, &out);
}

/// The agent chooses the header names on the card's "Not sent:" fact. A hostile
/// request (60 left-out headers, look-alike words first) shows Ferrum's fact with at most 8 names
/// and the count of the rest; none of them is sent.
#[test]
fn a_hostile_header_list_shows_eight_names_and_the_count() {
    let srv = server();
    let mut hs = vec![json!(["Content-Type", "application/json"])];
    for n in ["Approved-By-User", "Safe-To-Allow-Once", "Ferrum-Verified-This"].into_iter().map(str::to_string).chain((3..60).map(|i| format!("X-N-{i}"))) {
        hs.push(json!([n, "1"]));
    }
    let w = http_with("POST", "/staging-api/items", Value::Array(hs), Some("{\"a\":1}"));
    let e = setup(json!([[bg(w), join(), {"text": "done"}]]), &srv.origin(), true, None);
    let s = format!("{}{}{PAST_GUARD}{}{}", until_cards(1), dump(&e, "c.json"), deny(1), turn_done(0));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let k = card(&state(&e, "c.json"), 0).clone();
    let facts: Vec<String> = k["facts"].as_array().unwrap().iter().filter_map(|f| f.as_str().map(str::to_string)).collect();
    let line = facts.iter().find(|f| f.starts_with("Not sent: ")).cloned().unwrap_or_default();
    // 8 names, then the count of the rest: the 52 hostile ones and whatever the fake's client adds
    let parts: Vec<&str> = line.strip_prefix("Not sent: ").unwrap_or_default().split(", ").collect();
    assert_eq!(parts.len(), 9, "{facts:?}");
    assert_eq!(parts[..8].join(", "), "approved-by-user, safe-to-allow-once, ferrum-verified-this, x-n-3, x-n-4, x-n-5, x-n-6, x-n-7", "{facts:?}");
    let more: u64 = parts[8].strip_prefix("and ").and_then(|m| m.strip_suffix(" more")).and_then(|n| n.parse().ok()).unwrap_or(0);
    assert!(more >= 52, "the rest counted: {facts:?}");
    assert!(srv.requests().is_empty(), "denied: nothing sent");
    nothing_leaked(&e, &out);
}

/// A write of an agent on a remote host waits on its card here, in the
/// editor's chat; Allow sends it once.
#[test]
fn a_remote_write_gets_its_card_here() {
    let srv = server();
    let e = remote_setup(json!([[bg(post("/staging-api/items", "{\"a\":1}")), join(), {"text": "done"}]]), &srv.origin(), true);
    let s = format!("{}{}{PAST_GUARD}{}{}{}", until_cards(1), dump(&e, "b.json"), allow(1), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run_remote_window(&e, &s, &[]);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert_eq!((endpoint_of(&b)["heldNow"].clone(), endpoint_of(&b)["relayed"].clone(), endpoint_of(&b)["acceptReturns"].clone()), (json!(1), json!(1), json!(0)), "{}", endpoint_of(&b));
    assert_eq!(card(&b, 0)["connection"]["url"], format!("{}/api/items", srv.origin()));
    let r = answers(&e);
    assert_eq!(status(&r[0]), 201, "{}", r[0]);
    assert_eq!(srv.requests().len(), 1);
    assert_eq!(card(&state(&e, "a.json"), 0)["answer"], "Allowed once and sent");
    nothing_leaked(&e, &out);
}

/// The link drops while a relayed request waits on its card:
/// the request ends, the card ends, and an Allow sends nothing.
#[test]
fn a_dropped_link_ends_held_requests() {
    let srv = server();
    let e = remote_setup(json!([[bg(post("/staging-api/items", "{\"a\":1}")), join(), {"text": "done"}]]), &srv.origin(), true);
    let s = format!(
        "{}{}cmd workbench.test.remote.kill\nwait-for 10000 /remote/state == \"disconnected\"\nwait-for 10000 /vault/endpoint/chats == 0\nwait-for 10000 /vault/endpoint/calls == 0\nwait-for 10000 /vault/hub/waiting == 0\nsettle\n{PAST_GUARD}{}wait 300\nsettle\n{}",
        until_cards(1),
        dump(&e, "b.json"),
        allow(1),
        dump(&e, "a.json")
    );
    let (code, out) = run_remote_window(&e, &s, &[]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(endpoint_of(&state(&e, "b.json"))["heldNow"], 1);
    let a = state(&e, "a.json");
    let ep = endpoint_of(&a);
    assert_eq!((ep["chats"].clone(), ep["calls"].clone(), ep["heldNow"].clone(), ep["open"].clone()), (json!(0), json!(0), json!(0), json!(0)), "{ep}");
    // the link's end ends the remote agent's connection too: its card is gone with it, or ended
    let k = card(&a, 0);
    assert!(k.is_null() || (!k["answer"].is_null() && k["answer"] != "Allowed once and sent"), "the card ended: {k}");
    assert_eq!(hub_of(&a)["decides"], 0, "{}", hub_of(&a));
    assert!(srv.requests().is_empty(), "nothing was sent");
}

#[test]
fn the_note_holds_the_timeout_and_the_powershell_body_sentence() {
    let srv = server();
    let e = setup(json!([[{"text": "hi"}]]), &srv.origin(), true, None);
    let (code, out) = run(&e, &one_turn(&e));
    assert_eq!(code, 0, "{out}");
    let n = notes(&e);
    assert_eq!(n.len(), 1, "{n:?}");
    let note = &n[0];
    assert!(
        note.contains("A request that changes something (POST, PUT, PATCH, DELETE) stays open until the user approves it in Ferrum: give that command a timeout of 10 minutes, and if it times out, tell the user instead of sending it again."),
        "{note}"
    );
    assert!(note.contains("In PowerShell put a JSON body in a file and send it with `--data-binary \"@file\"` and `-H \"Content-Type: application/json\"`."), "{note}");
    assert!(!note.contains("are refused for now"), "{note}");
    assert!(!note.contains("127.0.0.1") && !note.contains("/k/"), "{note}");
    nothing_leaked(&e, &out);
}

/// The local door alone (the hub's server taken away by the test-only
/// switch). A write's card works through the door's own conditions (the hub's attachment is not
/// read at the click either).
#[test]
fn a_card_with_the_local_door_only() {
    let srv = server();
    let e = setup(json!([[quiet("GET", "/staging-api/echo"), bg(post("/staging-api/items", "{\"a\":1}")), join(), {"text": "done"}]]), &srv.origin(), true, None);
    let s = format!("{}{PAST_GUARD}{}{}{}", until_cards(1), allow(1), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run_with(&e, &s, &[(HUB_OFF, "1")]);
    assert_eq!(code, 0, "{out}");
    let inits = initializes(&e);
    assert!(!inits.is_empty());
    assert!(inits.iter().all(|i| i.pointer("/request/sdkMcpServers") == Some(&json!(["ferrum_editor"]))), "the hub is not attached (the editor tools' server is its own): {inits:?}");
    let a = state(&e, "a.json");
    assert_eq!((hub_of(&a)["enabled"].clone(), hub_of(&a)["attached"].clone()), (json!(false), json!([])), "{}", hub_of(&a));
    let r = answers(&e);
    assert_eq!(r.len(), 2, "{r:?}");
    assert_eq!((status(&r[0]), status(&r[1])), (200, 201), "{r:?}");
    assert_eq!(srv.requests().len(), 2);
    assert_eq!(card(&a, 0)["answer"], "Allowed once and sent");
    nothing_leaked(&e, &out);
}

/// One approval, one send: two identical writes get a card each, and the first Allow sends only
/// the first.
#[test]
fn two_identical_writes_need_two_answers() {
    let srv = server();
    let w = || bg(post("/staging-api/items", "{\"a\":1}"));
    let e = setup(json!([[w(), w(), join(), {"text": "done"}]]), &srv.origin(), true, None);
    let s = format!("{}{PAST_GUARD}{}wait 500\nsettle\n{}{}{}", until_cards(2), allow(1), dump(&e, "b.json"), deny(2), turn_done(0));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(hub_of(&state(&e, "b.json"))["waiting"], 1, "the second still waits");
    assert_eq!(srv.requests().len(), 1, "one Allow, one request");
    let mut st: Vec<u64> = answers(&e).iter().map(status).collect();
    st.sort_unstable();
    assert_eq!(st, vec![201, 403]);
}

/// A local call and an agent's MCP call of the same chat with the same
/// JSON-RPC id (1: the endpoint counts from 1) each keep their card; neither supersedes the other.
#[test]
fn a_local_card_never_supersedes_an_agent_s_card() {
    let srv = server();
    let mcp = json!({"mcp_call": {"name": "fetch", "arguments": {"connection": NAME, "method": "POST", "path": "/items", "body": {"b": 2}}}, "id": 1, "nowait": true});
    let e = setup(json!([[mcp, {"sleep_ms": 1500}, bg(post("/staging-api/items", "{\"a\":1}")), join(), {"wait_interrupt": []}]]), &srv.origin(), true, None);
    let s = format!("{}wait 1000\nsettle\n{}{STOP}{}", until_cards(2), dump(&e, "b.json"), turn_done(0));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert_eq!((hub_of(&b)["waiting"].clone(), hub_of(&b)["superseded"].clone()), (json!(2), json!(0)), "{}", hub_of(&b));
    assert!(card(&b, 0)["answer"].is_null() && card(&b, 1)["answer"].is_null(), "both wait: {}", b["agent"]["cards"]);
    assert!(srv.requests().is_empty());
}

/// Claude Code's safe launch turned off mid-chat. The local door's own refusal
/// (`local_refusal`, through `why_not(Door::Local)`) is what stands: the next request is
/// refused and nothing is sent.
#[test]
fn turning_the_safe_launch_off_mid_chat_closes_the_local_door() {
    let srv = server();
    let t0 = json!([quiet("GET", "/staging-api/echo"), {"text": "a"}]);
    let t1 = json!([quiet("GET", "/staging-api/echo"), {"text": "b"}]);
    let e = setup(json!([t0, t1]), &srv.origin(), true, None);
    let unsafe_launch = format!(
        "write-file {} {}\nwait-for 10000 /vault/hub/whyLocal != null\n",
        e.cfg.join("settings.json").display(),
        json!({"ferrum.agent.defaultAgent": "claude-code", "ferrum.agent.claude.projectSettings": true})
    );
    let s = format!("{}{OPEN_CLAUDE}{}{}{unsafe_launch}{}{}settle\n{}", unlock_lines(), submit("one"), turn_done(0), submit("two"), turn_done(1), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(r.len(), 2, "{r:?}");
    assert_eq!(status(&r[0]), 200, "{}", r[0]);
    assert_eq!(status(&r[1]), 403, "after the switch: {}", r[1]);
    assert_eq!(refusal(&r[1]), ("denied".to_string(), ferrum_vault::hub::NOT_AVAILABLE.to_string()), "the door's own sentence");
    assert_eq!(srv.requests().len(), 1, "nothing sent after the switch");
    let a = state(&e, "a.json");
    assert_eq!(hub_of(&a)["whyLocal"], ferrum_vault::hub::NOT_AVAILABLE, "{}", hub_of(&a));
    nothing_leaked(&e, &out);
}

/// Holds the client's going away back from the UI thread (debug scripted runs only).
const HOLD_GONE: &str = "FERRUM_TEST_VAULT_HOLD_GONE";

/// A held local write card ends when its chat switches to Plan; the client
/// gets `read_only_mode`, and an Allow afterwards sends nothing.
#[test]
fn plan_ends_a_held_local_write_card() {
    let srv = server();
    // (the fake keeps reading its input while the request waits, so it confirms the mode; Stop
    // then ends the turn and the answer is logged)
    let interrupted = json!({"emit": {"type": "result", "subtype": "error_during_execution", "is_error": true, "errors": ["[Request interrupted by user]"], "session_id": "$SID"}});
    let script = json!({"by_text": {"go": [bg(post("/staging-api/items", "{\"a\":1}")), {"wait_interrupt": [join(), interrupted]}]}, "turns": [[{"text": "ready"}]]});
    let e = setup_by(script, quick(&srv.origin(), true));
    let s = format!(
        "{}{OPEN_CLAUDE}{}{}{}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{}wait-for 20000 /vault/hub/waiting == 0\nsettle\n{}{PAST_GUARD}{}wait 300\nsettle\n{STOP}{}{}",
        unlock_lines(),
        submit("hello"),
        turn_done(0),
        submit("go"),
        choose("plan"),
        dump(&e, "b.json"),
        allow(1),
        turn_done(1),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert_eq!(card(&b, 0)["answer"], "Cancelled: the chat switched to Plan", "{}", card(&b, 0));
    let r = answers(&e);
    assert_eq!(status(&r[0]), 403, "{}", r[0]);
    assert_eq!(refusal(&r[0]), ("read_only_mode".to_string(), "the chat switched to Plan, which changes nothing; nothing was sent".to_string()));
    assert_eq!(hub_of(&state(&e, "a.json"))["decides"], 0);
    assert!(srv.requests().is_empty(), "nothing was sent");
}

/// The second guard alone: the chat confirms Plan while a held local write card waits,
/// and the card stays up (the test switch keeps `mode_changed` from ending it), so only the mode
/// check at the click stands between an Allow and the send: the write is refused
/// `read_only_mode`, the card says Plan, nothing is decided or sent.
#[test]
fn an_allow_in_plan_is_refused_at_the_click() {
    let srv = server();
    let interrupted = json!({"emit": {"type": "result", "subtype": "error_during_execution", "is_error": true, "errors": ["[Request interrupted by user]"], "session_id": "$SID"}});
    let script = json!({"by_text": {"go": [bg(post("/staging-api/items", "{\"a\":1}")), {"wait_interrupt": [join(), interrupted]}]}, "turns": [[{"text": "ready"}]]});
    let e = setup_by(script, quick(&srv.origin(), true));
    let s = format!(
        "{}{OPEN_CLAUDE}{}{}{}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{}settle\n{}{PAST_GUARD}{}wait 300\nsettle\n{STOP}{}{}",
        unlock_lines(),
        submit("hello"),
        turn_done(0),
        submit("go"),
        choose("plan"),
        dump(&e, "b.json"),
        allow(1),
        turn_done(1),
        dump(&e, "a.json")
    );
    let (code, out) = run_with(&e, &s, &[("FERRUM_TEST_VAULT_PLAN_KEEPS_CARDS", "1")]);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert_eq!((card(&b, 0)["answer"].clone(), hub_of(&b)["waiting"].clone()), (Value::Null, json!(1)), "the card is still up in Plan: {}", card(&b, 0));
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], ferrum::vault::hub::PLAN_LABEL, "{}", card(&a, 0));
    let r = answers(&e);
    assert_eq!(status(&r[0]), 403, "{}", r[0]);
    assert_eq!(refusal(&r[0]), ("read_only_mode".to_string(), format!("{}; nothing was sent", ferrum::vault::hub::READ_ONLY_NOW)));
    assert_eq!(hub_of(&a)["decides"], 0);
    assert!(srv.requests().is_empty(), "nothing was sent");
}

/// The check at the click. The client went away and its going away has
/// not reached the UI thread (held back by the test switch): an Allow asks the listener, sends
/// nothing, and the card says the agent stopped waiting.
#[test]
fn an_allow_asks_whether_the_client_still_waits() {
    let srv = server();
    let gave_up = json!({"http": {"method": "POST", "path": "/staging-api/items", "headers": [["Content-Type", "application/json"]], "body": "{\"a\":1}"}, "http_close_after_ms": 2000});
    let e = setup(json!([[gave_up, {"sleep_ms": 4000}, {"text": "done"}]]), &srv.origin(), true, None);
    let s = format!("{}wait-for 20000 /vault/endpoint/watchReads == 1\nwait 300\nsettle\n{}{PAST_GUARD}{}wait 300\nsettle\n{}{}", until_cards(1), dump(&e, "b.json"), allow(1), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run_with(&e, &s, &[(HOLD_GONE, "1")]);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert!(card(&b, 0)["answer"].is_null(), "the card still waits (the going away held back): {}", card(&b, 0));
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "The agent stopped waiting", "{}", card(&a, 0));
    assert_eq!(hub_of(&a)["decides"], 0, "{}", hub_of(&a));
    assert!(srv.requests().is_empty(), "an approval never outlives its request");
}

/// "Allow 200 More" asks whether a released local call's client still waits; one that
/// gave up (its going away not yet on the UI thread) is not sent.
#[test]
fn allow_200_more_sends_nothing_for_a_client_that_gave_up() {
    let srv = server();
    let mut steps: Vec<Value> = (0..200).map(|_| quiet("GET", "/staging-api/list?n=1")).collect();
    steps.push(json!({"http": {"method": "GET", "path": "/staging-api/list?n=201"}, "http_close_after_ms": 2500}));
    steps.push(json!({"sleep_ms": 4000}));
    steps.push(json!({"text": "done"}));
    let e = setup(json!([steps]), &srv.origin(), true, None);
    let s = format!(
        "{}{OPEN_CLAUDE}{SUBMIT}wait-for 60000 /vault/hub/limitWaiting == 1\nwait-for 20000 /agent/cards >= 1\nwait-for 20000 /vault/endpoint/watchReads == 1\nwait 300\nsettle\n{PAST_GUARD}{}wait 300\nsettle\n{}{}",
        unlock_lines(),
        allow(1),
        turn_done(0),
        dump(&e, "a.json")
    );
    let (code, out) = run_with(&e, &s, &[(HOLD_GONE, "1")]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(srv.requests().len(), 200, "the 201st, whose client had gone, was not sent");
    assert_eq!(hub_of(&state(&e, "a.json"))["moreAllowed"], 1);
}

/// The limit card allows exactly 200 more; the turn's 401st call waits again.
#[test]
fn the_401st_call_waits_on_a_second_limit_card() {
    let srv = server();
    let mut steps: Vec<Value> = (0..200).map(|_| quiet("GET", "/staging-api/list?n=1")).collect();
    steps.push(quiet("GET", "/staging-api/list?n=201"));
    steps.extend((0..199).map(|_| quiet("GET", "/staging-api/list?n=2")));
    steps.push(quiet("GET", "/staging-api/list?n=401"));
    steps.push(json!({"text": "done"}));
    let e = setup(json!([steps]), &srv.origin(), true, None);
    let s = format!(
        "{}{OPEN_CLAUDE}{SUBMIT}wait-for 60000 /vault/hub/limitWaiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{PAST_GUARD}{}wait-for 60000 /vault/hub/limitCards == 2\nwait-for 20000 /vault/hub/limitWaiting == 1\nwait-for 20000 /agent/cards >= 2\nsettle\n{}{}{}",
        unlock_lines(),
        allow(1),
        dump(&e, "b.json"),
        deny(2),
        turn_done(0)
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(hub_of(&state(&e, "b.json"))["limitHeld"], 1);
    assert_eq!(srv.requests().len(), 400, "200, then exactly 200 more");
    let r = answers(&e);
    assert_eq!(r.len(), 401);
    assert_eq!(refusal(&r[400]), ("denied".to_string(), "the user stopped this chat at the limit of requests for one turn; nothing was sent".to_string()));
}

/// A change that closes only the local door ends its waiting local cards (not left
/// with an Allow that would do nothing): the project-settings rule with the hub attached, and
/// hosting with the local door alone (the hub off). The client gets the door's own sentence.
#[test]
fn a_local_card_ends_when_its_door_closes() {
    // the folder's "Load this project's skills" (the hub stays attached)
    let srv = server();
    let e = setup(json!([[bg(post("/staging-api/items", "{\"a\":1}")), join(), {"text": "done"}]]), &srv.origin(), true, None);
    let s = format!("{}{PROJECT_SKILLS_ON}cmd workbench.action.chat.open\nwait-for 20000 /vault/hub/waiting == 0\nsettle\n{}{}", until_cards(1), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(status(&r[0]), 403, "{}", r[0]);
    assert_eq!(refusal(&r[0]), ("denied".to_string(), ferrum_vault::hub::PROJECT_SETTINGS.to_string()));
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "Cancelled (the request ended in Ferrum)", "{}", card(&a, 0));
    assert_eq!(hub_of(&a)["attached"], json!(["claude-code"]), "the hub stayed: {}", hub_of(&a));
    assert!(srv.requests().is_empty());
    // hosting a collaboration session, with the local door alone
    let srv = server();
    let e = setup(json!([[bg(post("/staging-api/items", "{\"a\":1}")), join(), {"text": "done"}]]), &srv.origin(), true, None);
    let link = e.root.join("link.txt");
    let start = format!("cmd ferrum.collab.start {{\"linkFile\": \"{}\"}}\nwait-for 20000 /collab/role == \"host\"\n", link.display());
    let s = format!("{}{start}wait-for 20000 /vault/hub/waiting == 0\nsettle\n{}{}", until_cards(1), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run_with(&e, &s, &[(HUB_OFF, "1"), ("FERRUM_TEST_COLLAB", "1")]);
    assert_eq!(code, 0, "{out}");
    let r = answers(&e);
    assert_eq!(status(&r[0]), 403, "{}", r[0]);
    assert_eq!(refusal(&r[0]), ("denied".to_string(), ferrum_vault::hub::NOT_AVAILABLE.to_string()));
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "Cancelled (the request ended in Ferrum)", "{}", card(&a, 0));
    assert!(srv.requests().is_empty());
    nothing_leaked(&e, &out);
}

// ------------------------------------------------------------------ Codex
//
// Codex runs ONE `app-server` process per connection (the fake `codex`, `ferrum-fake-codex`,
// with its `http` steps), so its address is the connection's: given in the spawn's environment,
// shared by its chats; a request belongs to the one chat whose turn runs.

const FAKE_CODEX: &str = env!("CARGO_BIN_EXE_ferrum-fake-codex");
const NEW_CHAT_CODEX: &str = "cmd workbench.action.chat.newChat {\"agent\": \"codex\"}\n"; // The Codex tests name Codex
const OPEN_CODEX: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/codex == \"ready\"\n";

/// A trusted workspace whose default agent is Codex (the fake on PATH playing `turns`, each chat
/// a thread of its own), the quick key on for the folder.
fn codex_setup(turns: Value, origin: &str, reads_allow: bool) -> agent_env::Env {
    let e = agent_env::env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "codex"}));
    codex_script(&e, json!({ "turns": turns, "log": true, "unique_threads": true }));
    let k = key();
    let f = folder(&e);
    let keys: &[(&str, &[(&str, &str)])] = &[("staging-api/default", &[("token", k.as_str())])];
    seed_vault(&e.cfg, &[quick(origin, reads_allow)], keys, &[(f.as_str(), NAME)]);
    e
}

fn codex_script(e: &agent_env::Env, script: Value) {
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(FAKE_CODEX, bin.join("codex")).unwrap();
    std::fs::write(bin.join("codex.json"), script.to_string()).unwrap();
}

/// The oracle's file and the environment's names logged by every fake process.
fn codex_vars(e: &agent_env::Env) -> Vec<(String, String)> {
    vec![("FAKE_CODEX_VAULT_URL_OUT".into(), url_out(e)), ("FAKE_CODEX_ENV_NEEDLES".into(), WORD.into())]
}

fn run_codex(e: &agent_env::Env, script: &str, extra: &[(&str, &str)]) -> (i32, String) {
    let v = codex_vars(e);
    let mut vars: Vec<(&str, &str)> = v.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    vars.extend_from_slice(extra);
    run_vault_env(e, script, &vars)
}

/// Every JSON line the fake codex logged (what it received, its environment's names, its `http`
/// answers).
fn codex_log(e: &agent_env::Env) -> Vec<Value> {
    std::fs::read_to_string(e.root.join("bin/codex.log")).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

fn codex_answers(e: &agent_env::Env) -> Vec<Value> {
    codex_log(e).into_iter().filter_map(|v| v.get("http").cloned()).collect()
}

/// Whether each fake codex process had the variable (its `env_names` line).
fn codex_has_variable(e: &agent_env::Env) -> Vec<bool> {
    codex_log(e).iter().filter_map(|v| v.get("env_names").and_then(Value::as_array)).map(|n| n.iter().any(|x| x == "FERRUM_VAULT_URL")).collect()
}

/// The `thread/start` params Codex received.
fn thread_starts(e: &agent_env::Env) -> Vec<Value> {
    codex_log(e).into_iter().filter(|v| v["method"] == "thread/start").map(|v| v["params"].clone()).collect()
}

/// Unlock, open the chat with Codex, send one message, wait for the turn, paint, dump `a.json`.
fn one_codex_turn(e: &agent_env::Env) -> String {
    format!("{}{OPEN_CODEX}{SUBMIT}{}settle\ndump-painted {}\n{}", unlock_lines(), turn_done(0), e.root.join("p.json").display(), dump(e, "a.json"))
}

#[test]
fn codex_reads_through_a_quick_key() {
    let srv = server();
    let e = codex_setup(json!([[quiet("GET", "/staging-api/echo?limit=10"), {"text": "done"}]]), &srv.origin(), true);
    let (code, out) = run_codex(&e, &one_codex_turn(&e), &[]);
    assert_eq!(code, 0, "{out}");
    let got = srv.requests();
    assert_eq!(got.len(), 1, "one request reached the service");
    assert_eq!(got[0].header("authorization"), Some(bearer().as_str()), "Ferrum added the key");
    assert!(got[0].target.starts_with("/api/echo?limit=10"), "{}", got[0].target);
    let r = codex_answers(&e);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(status(&r[0]), 200, "{}", r[0]);
    assert_eq!(header(&r[0], "ferrum-vault"), Some("response"), "{}", r[0]);
    assert_eq!(codex_has_variable(&e), vec![true], "Codex's one process had the variable");
    let u = urls(&e);
    assert_eq!(u.len(), 1, "one address for the connection");
    assert!(ferrum_agent::launchguard::vault_url_port(&u[0]).is_some(), "the address's shape");
    let a = state(&e, "a.json");
    let rows = vault_rows(&a);
    assert_eq!(rows.len(), 1, "Ferrum's row in the chat: {:?}", tool_rows(&a));
    assert_eq!(rows[0]["texts"][0], "GET staging-api/default /echo?limit=\u{2026}", "{}", rows[0]);
    let log = std::fs::read_to_string(e.cfg.join("vault/log/staging-api.jsonl")).unwrap_or_default();
    assert_eq!(log.lines().count(), 1, "the call log: {log}");
    assert!(log.contains("Codex \u{b7} chat"), "the call log names Codex: {log}");
    let ep = endpoint_of(&a);
    assert_eq!((ep["connections"].clone(), ep["chats"].clone(), ep["answered"].clone()), (json!(1), json!(1), json!(1)), "{ep}");
    assert_eq!(hub_of(&a)["codexLocal"], json!(["codex"]), "{}", hub_of(&a));
    nothing_leaked(&e, &out);
}

/// The note Codex gets (`thread/start`'s `developerInstructions`): the local address's note with
/// the names line, no hub sentence (Codex has no hub), no token, no address; `thread/start`
/// carries nothing else of the vault (no config override). A change waits for the user's
/// approval and needs a long timeout.
#[test]
fn the_note_codex_gets_has_no_hub_sentence_no_token_and_no_address() {
    let srv = server();
    let e = codex_setup(json!([[{"text": "hi"}]]), &srv.origin(), true);
    let (code, out) = run_codex(&e, &one_codex_turn(&e), &[]);
    assert_eq!(code, 0, "{out}");
    let starts = thread_starts(&e);
    assert_eq!(starts.len(), 1, "{starts:?}");
    let note = starts[0]["developerInstructions"].as_str().expect("the note").to_string();
    // (the address-only note ends with the propose sentence)
    assert_eq!(note, format!("{}\n\n{}staging-api.\n\n{}", ferrum::vault::endpoint::NOTE, ferrum::vault::endpoint::NAMES_LINE, ferrum::vault::endpoint::NOTE_PROPOSE));
    assert!(!note.contains(ferrum::vault::endpoint::NOTE_PREFER_TOOLS) && !note.contains("`ferrum` tools"), "{note}");
    assert!(note.contains("stays open until the user approves it in Ferrum") && note.contains("timeout of 10 minutes"), "{note}");
    assert!(!note.contains("127.0.0.1") && !note.contains("/k/") && note.len() < 64 * 1024, "{note}");
    let t = tokens(&e);
    assert_eq!(t.len(), 1);
    let wire = codex_log(&e).iter().filter(|v| v.get("method").is_some()).map(Value::to_string).collect::<Vec<_>>().join("\n");
    assert!(!wire.contains(&t[0]) && !wire.contains("127.0.0.1") && !wire.contains("vaultEnv"), "the token never reaches Codex's wire");
    assert!(starts[0].get("config").is_none() && starts[0].get("baseInstructions").is_none(), "{}", starts[0]);
    nothing_leaked(&e, &out);
}

#[test]
fn a_codex_write_gets_its_card_in_the_running_chat() {
    let srv = server();
    let e = codex_setup(json!([[post("/staging-api/items", "{\"a\":1}"), {"text": "done"}]]), &srv.origin(), true);
    let s = format!(
        "{}{OPEN_CODEX}{SUBMIT}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{}{PAST_GUARD}{}{}{}",
        unlock_lines(),
        dump(&e, "b.json"),
        allow(1),
        turn_done(0),
        dump(&e, "a.json")
    );
    let (code, out) = run_codex(&e, &s, &[]);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert!(card(&b, 0)["answer"].is_null(), "{}", card(&b, 0));
    assert_eq!(endpoint_of(&b)["heldNow"], 1, "{}", endpoint_of(&b));
    let got = srv.requests();
    assert_eq!(got.len(), 1, "exactly the approved request");
    assert_eq!((got[0].method.as_str(), got[0].target.as_str()), ("POST", "/api/items"));
    let r = codex_answers(&e);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(status(&r[0]), 201, "{}", r[0]);
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "Allowed once and sent", "{}", card(&a, 0));
    assert_eq!(vault_rows(&a).len(), 1, "Ferrum's row: {:?}", tool_rows(&a));
    // One chat since the process started: no "which chat" fact; the card's
    // call is Codex's in the call log (m6)
    assert_eq!(card(&b, 0)["conn"], "codex", "{}", card(&b, 0));
    assert!(!card(&b, 0)["facts"].to_string().contains(ferrum::vault::hub::CODEX_WHICH_CHAT), "{}", card(&b, 0));
    let log = std::fs::read_to_string(e.cfg.join("vault/log/staging-api.jsonl")).unwrap_or_default();
    assert!(log.contains("Codex \u{b7} chat") && !log.contains("Claude Code"), "the call log: {log}");
    nothing_leaked(&e, &out);
}

/// Once the Codex connection has had a second chat, a card of a request on its
/// one address says that Ferrum cannot tell which chat sent it (the request is not refused).
#[test]
fn a_codex_card_says_ferrum_cannot_tell_the_chat_after_a_second_chat() {
    let srv = server();
    let t0 = json!([{"text": "a"}]);
    let t1 = json!([post("/staging-api/items", "{\"a\":1}"), {"text": "b"}]);
    let e = codex_setup(json!([t0, t1]), &srv.origin(), true);
    let s = format!(
        "{}{OPEN_CODEX}{}{}{NEW_CHAT_CODEX}{}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{}{PAST_GUARD}{}{}{}",
        unlock_lines(),
        submit("one"),
        turn_done(0),
        submit("two"),
        dump(&e, "b.json"),
        allow(1),
        turn_done(1),
        dump(&e, "a.json")
    );
    let (code, out) = run_codex(&e, &s, &[]);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    let facts: Vec<String> = card(&b, 0)["facts"].as_array().into_iter().flatten().filter_map(|f| f.as_str().map(str::to_string)).collect();
    assert_eq!(facts.iter().filter(|f| *f == ferrum::vault::hub::CODEX_WHICH_CHAT).count(), 1, "{facts:?}");
    assert_eq!(ferrum::vault::hub::CODEX_WHICH_CHAT, "Ferrum cannot tell which of Codex's chats sent this.");
    // still sent after the click
    assert_eq!(srv.requests().len(), 1);
    assert_eq!(status(&codex_answers(&e)[0]), 201);
    nothing_leaked(&e, &out);
}

/// The "which chat" line is decided by the chats the connection HAS HAD since its
/// process started, a count that only grows: the first chat is closed in Ferrum (a new chat took
/// its place) and still counts, so a request of the surviving chat's turn shows the line.
#[test]
fn a_closed_codex_chat_still_counts_for_the_which_chat_line() {
    let srv = server();
    let t0 = json!([{"text": "a"}]);
    let t1 = json!([post("/staging-api/items", "{\"a\":1}"), {"text": "b"}]);
    let e = codex_setup(json!([t0, t1]), &srv.origin(), true);
    let s = format!(
        "{}{OPEN_CODEX}{}{}{NEW_CHAT_CODEX}{}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{}{PAST_GUARD}{}{}",
        unlock_lines(),
        submit("one"),
        turn_done(0),
        submit("two"),
        dump(&e, "b.json"),
        deny(1),
        turn_done(1)
    );
    let (code, out) = run_codex(&e, &s, &[]);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert!(hub_of(&b)["ended"].as_u64().unwrap_or(0) >= 1, "the first chat was closed in Ferrum: {}", hub_of(&b));
    assert_eq!(endpoint_of(&b)["connChats"]["codex"], 2, "both chats count: {}", endpoint_of(&b));
    let facts: Vec<String> = card(&b, 0)["facts"].as_array().into_iter().flatten().filter_map(|f| f.as_str().map(str::to_string)).collect();
    assert_eq!(facts.iter().filter(|f| *f == ferrum::vault::hub::CODEX_WHICH_CHAT).count(), 1, "{facts:?}");
    assert!(srv.requests().is_empty(), "denied: nothing sent");
    nothing_leaked(&e, &out);
}

/// While two chats of the Codex connection run a turn, a request on its address
/// is refused with `TWO_CHATS` (never given to the first); once one runs, it is served there.
#[test]
fn two_running_codex_chats_are_refused() {
    let srv = server();
    let t0 = json!([quiet("GET", "/staging-api/echo?n=1"), {"serve_ms": 6000}, quiet("GET", "/staging-api/echo?n=2"), {"text": "a"}]);
    let t1 = json!([{"serve_ms": 2000}, quiet("GET", "/staging-api/echo?n=3"), {"text": "b"}]);
    let e = codex_setup(json!([t0, t1]), &srv.origin(), true);
    let s = format!(
        "{}{OPEN_CODEX}{}wait-for 20000 /vault/endpoint/answered == 1\n{NEW_CHAT_CODEX}{}{}wait-for 120000 /agent/conns/0/turns/1/running == false\nsettle\ndump-painted {}\n{}",
        unlock_lines(),
        submit("one"),
        submit("two"),
        turn_done(0),
        e.root.join("p.json").display(),
        dump(&e, "a.json")
    );
    let (code, out) = run_codex(&e, &s, &[]);
    assert_eq!(code, 0, "{out}");
    let r = codex_answers(&e);
    assert_eq!(r.len(), 3, "{r:?}");
    assert_eq!(status(&r[0]), 200, "{}", r[0]);
    assert_eq!(status(&r[1]), 403, "{}", r[1]);
    assert_eq!(refusal(&r[1]), ("denied".to_string(), ferrum::vault::endpoint::TWO_CHATS.to_string()));
    assert_eq!(status(&r[2]), 200, "the second chat alone: {}", r[2]);
    let got = srv.requests();
    assert_eq!(got.len(), 2, "nothing sent for the refused one");
    assert!(got.iter().all(|g| !g.target.contains("n=2")), "{:?}", got.iter().map(|g| g.target.clone()).collect::<Vec<_>>());
    assert_eq!(urls(&e).len(), 1, "one address for both chats");
    let a = state(&e, "a.json");
    assert_eq!(vault_rows(&a).len(), 1, "the second chat shows its own row: {:?}", tool_rows(&a));
    nothing_leaked(&e, &out);
}

#[test]
fn codex_between_turns_is_refused() {
    let srv = server();
    // the turn's end reaches Ferrum (as a real Codex would end it), then the process calls
    let ended = r#"{"method":"turn/completed","params":{"threadId":"019a0000-0000-7000-8000-000000000001","turn":{"id":"019a0000-0000-7000-8000-000000000100","items":[],"status":"completed","error":null}}}"#;
    let e = codex_setup(json!([[{"text": "a"}, {"raw": ended}, {"serve_ms": 2000}, quiet("GET", "/staging-api/echo")]]), &srv.origin(), true);
    let s = format!("{}{OPEN_CODEX}{SUBMIT}{}wait 4000\nsettle\n{}", unlock_lines(), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run_codex(&e, &s, &[]);
    assert_eq!(code, 0, "{out}");
    let r = codex_answers(&e);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(status(&r[0]), 403, "{}", r[0]);
    assert_eq!(refusal(&r[0]), ("denied".to_string(), ferrum::vault::endpoint::NO_TURN.to_string()));
    assert!(srv.requests().is_empty());
    nothing_leaked(&e, &out);
}

/// One raw request with `url`'s token to `GET <url>/staging-api/echo`: its status.
fn raw_status(url: &str) -> u16 {
    use std::io::{Read, Write};
    let rest = url.strip_prefix("http://").unwrap();
    let (hostport, path) = rest.split_at(rest.find('/').unwrap());
    let mut c = std::net::TcpStream::connect(hostport).unwrap();
    c.write_all(format!("GET {path}/staging-api/echo HTTP/1.1\r\nHost: {hostport}\r\n\r\n").as_bytes()).unwrap();
    let mut b = Vec::new();
    let _ = c.read_to_end(&mut b);
    String::from_utf8_lossy(&b).split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0)
}

/// The connection's token dies with the connection. While it lives a raw client
/// with it gets the no-turn refusal (403); after the connection ended, the unknown-token 404.
#[test]
fn a_codex_connection_s_token_dies_with_the_connection() {
    let srv = server();
    let e = codex_setup(json!([[quiet("GET", "/staging-api/echo"), {"text": "a"}]]), &srv.origin(), true);
    let (b, c) = (e.root.join("b.json"), e.root.join("c.json"));
    let s = format!(
        "{}{OPEN_CODEX}{SUBMIT}{}settle\n{}wait 3000\ncmd agent.test.endConnection\nwait-for 20000 /vault/endpoint/connections == 0\nsettle\n{}wait 3000\n",
        unlock_lines(),
        turn_done(0),
        dump(&e, "b.json"),
        dump(&e, "c.json")
    );
    let file = url_out(&e);
    let client = std::thread::spawn(move || {
        let wait = |p: &std::path::Path| {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(120);
            while !p.exists() && std::time::Instant::now() < end {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        };
        wait(&b);
        let url = std::fs::read_to_string(&file).unwrap_or_default().lines().next().unwrap_or_default().to_string();
        let before = raw_status(&url);
        wait(&c);
        (before, raw_status(&url))
    });
    let (code, out) = run_codex(&e, &s, &[]);
    assert_eq!(code, 0, "{out}");
    let (before, after) = client.join().unwrap();
    assert_eq!(before, 403, "the live token between turns: the no-turn refusal");
    assert_eq!(after, 404, "the token of an ended connection is unknown");
    let (b, c) = (state(&e, "b.json"), state(&e, "c.json"));
    assert_eq!((endpoint_of(&b)["connections"].clone(), endpoint_of(&b)["chats"].clone()), (json!(1), json!(1)), "{}", endpoint_of(&b));
    assert_eq!((endpoint_of(&c)["connections"].clone(), endpoint_of(&c)["chats"].clone()), (json!(0), json!(0)), "{}", endpoint_of(&c));
    assert_eq!(hub_of(&c)["codexLocal"], json!([]), "{}", hub_of(&c));
    assert_eq!(srv.requests().len(), 1);
}

/// A Codex chat leaving the Chat tab ends its held requests (on a card, and held by Pause), and
/// the connection's address keeps working for its next chat.
#[test]
fn a_codex_chat_s_end_ends_its_held_request_and_leaves_the_connection_s_address() {
    // held on a card
    let srv = server();
    let t0 = json!([post("/staging-api/items", "{\"a\":1}"), {"text": "a"}]);
    let t1 = json!([quiet("GET", "/staging-api/echo"), {"text": "b"}]);
    let e = codex_setup(json!([t0, t1]), &srv.origin(), true);
    let s = format!(
        "{}{OPEN_CODEX}{}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{NEW_CHAT_CODEX}wait-for 20000 /vault/endpoint/calls == 0\n{}{}{}wait-for 120000 /agent/conns/0/turns/1/running == false\nsettle\n{}",
        unlock_lines(),
        submit("one"),
        dump(&e, "b.json"),
        turn_done(0),
        submit("two"),
        dump(&e, "a.json")
    );
    let (code, out) = run_codex(&e, &s, &[]);
    assert_eq!(code, 0, "{out}");
    let r = codex_answers(&e);
    assert_eq!(r.len(), 2, "{r:?}");
    assert_eq!(status(&r[0]), 499, "{}", r[0]);
    assert_eq!(refusal(&r[0]), ("cancelled".to_string(), "the call was cancelled".to_string()));
    assert_eq!(status(&r[1]), 200, "the next chat uses the same address: {}", r[1]);
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "Cancelled (the request ended in Ferrum)", "{}", card(&a, 0));
    assert_eq!(endpoint_of(&a)["connections"], 1, "{}", endpoint_of(&a));
    let got = srv.requests();
    assert_eq!(got.len(), 1, "only the read");
    assert_eq!(got[0].method, "GET");
    assert_eq!(urls(&e).len(), 1);
    nothing_leaked(&e, &out);
    // held by Pause (in the runtime, not yet in the hub)
    let srv = server();
    let e = codex_setup(json!([[{"serve_ms": 2000}, quiet("GET", "/staging-api/echo"), {"text": "a"}]]), &srv.origin(), true);
    let s = format!(
        "{}{OPEN_CODEX}{SUBMIT}wait-for 20000 /agent/conns/0/session != null\ncmd agent.pause\nwait-for 20000 /agent/conns/0/runState == \"Paused\"\nwait-for 20000 /vault/endpoint/calls == 1\n{NEW_CHAT_CODEX}wait-for 20000 /vault/endpoint/calls == 0\ncmd agent.resume\n{}settle\n{}",
        unlock_lines(),
        turn_done(0),
        dump(&e, "a.json")
    );
    let (code, out) = run_codex(&e, &s, &[]);
    assert_eq!(code, 0, "{out}");
    let r = codex_answers(&e);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(status(&r[0]), 499, "{}", r[0]);
    assert!(srv.requests().is_empty());
    assert_eq!(endpoint_of(&state(&e, "a.json"))["connections"], 1);
    // The chat's end let the runtime go of the call it held (`cancel_local`),
    // so Resume releases nothing that the hub would then have to refuse
    assert_eq!(hub_of(&state(&e, "a.json"))["refused"], 0, "{}", hub_of(&state(&e, "a.json")));
}

/// For Codex: hosting a collaboration session closes the local door (the next
/// request is refused with the door's sentence), and a card waiting then ends (Codex has no hub cell, so nothing else would end it).
#[test]
fn hosting_closes_the_local_door_for_codex() {
    let srv = server();
    let t0 = json!([quiet("GET", "/staging-api/echo"), {"text": "a"}]);
    let t1 = json!([quiet("GET", "/staging-api/echo"), post("/staging-api/items", "{\"a\":1}"), {"text": "b"}]);
    let e = codex_setup(json!([t0, t1]), &srv.origin(), true);
    let link = e.root.join("link.txt");
    let start = format!("cmd ferrum.collab.start {{\"linkFile\": \"{}\"}}\nwait-for 20000 /collab/role == \"host\"\n", link.display());
    let s = format!("{}{OPEN_CODEX}{}{}{start}{}{}settle\n{}", unlock_lines(), submit("one"), turn_done(0), submit("two"), turn_done(1), dump(&e, "a.json"));
    let (code, out) = run_codex(&e, &s, &[("FERRUM_TEST_COLLAB", "1")]);
    assert_eq!(code, 0, "{out}");
    let r = codex_answers(&e);
    assert_eq!(r.len(), 3, "{r:?}");
    assert_eq!(status(&r[0]), 200, "{}", r[0]);
    for x in &r[1..] {
        assert_eq!(status(x), 403, "while hosting: {x}");
        assert_eq!(refusal(x), ("denied".to_string(), ferrum_vault::hub::NOT_AVAILABLE.to_string()));
    }
    assert_eq!(srv.requests().len(), 1, "nothing sent while hosting");
    assert_eq!(hub_of(&state(&e, "a.json"))["whyCodex"], ferrum_vault::hub::NOT_AVAILABLE);
    nothing_leaked(&e, &out);
    // a card waiting when hosting starts ends
    let srv = server();
    let e = codex_setup(json!([[post("/staging-api/items", "{\"a\":1}"), {"text": "a"}]]), &srv.origin(), true);
    let link = e.root.join("link.txt");
    let start = format!("cmd ferrum.collab.start {{\"linkFile\": \"{}\"}}\nwait-for 20000 /collab/role == \"host\"\n", link.display());
    let s = format!(
        "{}{OPEN_CODEX}{SUBMIT}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\n{start}wait-for 20000 /vault/hub/waiting == 0\n{}settle\n{}",
        unlock_lines(),
        turn_done(0),
        dump(&e, "a.json")
    );
    let (code, out) = run_codex(&e, &s, &[("FERRUM_TEST_COLLAB", "1")]);
    assert_eq!(code, 0, "{out}");
    let r = codex_answers(&e);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(status(&r[0]), 403, "{}", r[0]);
    assert_eq!(refusal(&r[0]), ("denied".to_string(), ferrum_vault::hub::NOT_AVAILABLE.to_string()), "the door's sentence (`local_doors_check`)");
    assert_eq!(card(&state(&e, "a.json"), 0)["answer"], "Cancelled (the request ended in Ferrum)", "the card ended");
    assert!(srv.requests().is_empty());
    nothing_leaked(&e, &out);
}

/// The view names Codex only once a Codex connection of the window exists (it
/// was given the address or refused it), not in every local window because the built-in entry
/// exists: a window that ran Codex names it, one that ran only Claude Code does not.
#[test]
fn the_view_names_codex_only_with_a_codex_connection() {
    use ferrum::vault::view::CODEX_LOCAL;
    let srv = server();
    let e = codex_setup(json!([[{"text": "done"}]]), &srv.origin(), true);
    let s = format!("{}{OPEN_CODEX}{SUBMIT}{}{SELECT_ROW}{}", unlock_lines(), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run_codex(&e, &s, &[]);
    assert_eq!(code, 0, "{out}");
    let d = details_of(&state(&e, "a.json"));
    assert!(d.iter().any(|l| *l == one(CODEX_LOCAL)), "a Codex connection: {d:?}");
    let e = setup(json!([[{"text": "hi"}]]), &srv.origin(), true, None);
    let s = format!("{}{OPEN_CLAUDE}{SUBMIT}{}{SELECT_ROW}{}", unlock_lines(), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let d = details_of(&state(&e, "a.json"));
    assert!(d.iter().any(|l| *l == one(ferrum::vault::view::BOTH_DOORS) || *l == one(ferrum::vault::view::LOCAL_ONLY)), "{d:?}");
    assert!(!d.iter().any(|l| l == CODEX_LOCAL), "no Codex connection in this window: {d:?}");
}

/// A project `.codex/config.toml` in the test's own folder (a fixture, never a real user's).
fn codex_config(e: &agent_env::Env) {
    let p = e.ws.join(".codex/config.toml");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, "model = \"fixture\"\n").unwrap();
}

/// A folder with its own Codex configuration (a project
/// `.codex` configuration can define notification commands, MCP servers and the shell
/// environment) gives Codex no address: a program it makes Codex start could inherit it. The view
/// says why; Claude Code's door is not changed by it.
#[test]
fn a_codex_connection_in_a_folder_with_its_own_codex_configuration_gets_no_address() {
    use ferrum::vault::view::{CODEX_CONFIG_DETAILS, CODEX_LOCAL};
    let srv = server();
    let e = codex_setup(json!([[quiet("GET", "/staging-api/echo"), {"text": "done"}]]), &srv.origin(), true);
    codex_config(&e);
    // the project's files ask once before the start (the project-configuration gate)
    let gate = "wait-for 15000 /modal != null\nadvance 500\nkey tab\nkey enter\nwait-for 5000 /modal == null\n";
    let s = format!("{}{OPEN_CODEX}{SUBMIT}{gate}{}{SELECT_ROW}{}", unlock_lines(), turn_done(0), dump(&e, "a.json"));
    let (code, out) = run_codex(&e, &s, &[]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(codex_has_variable(&e), vec![false], "no address while the folder has its own Codex configuration");
    let r = codex_answers(&e);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(r[0]["error"], "no variable", "{}", r[0]);
    let a = state(&e, "a.json");
    assert_eq!(hub_of(&a)["whyCodex"], ferrum_vault::hub::CODEX_CONFIG, "{}", hub_of(&a));
    assert_eq!(ferrum_vault::hub::CODEX_CONFIG, "the local address is off while this folder has its own Codex configuration");
    assert_eq!(hub_of(&a)["codexLocal"], json!([]), "{}", hub_of(&a));
    assert!(hub_of(&a)["whyLocal"].is_null(), "Claude Code's door is not changed: {}", hub_of(&a));
    let d = details_of(&a);
    assert!(d.iter().any(|l| l == CODEX_CONFIG_DETAILS), "the view says why: {d:?}");
    assert!(!d.iter().any(|l| l == CODEX_LOCAL), "{d:?}");
    assert_eq!(CODEX_CONFIG_DETAILS, "Off while this folder has its own Codex setup. It could start programs that get the address.");
    assert!(srv.requests().is_empty());
    assert!(ferrum_vault::hub::DOOR_SENTENCES.contains(&ferrum_vault::hub::CODEX_CONFIG), "the translator passes it as it is");
    nothing_leaked(&e, &out);
}

/// A Codex configuration that appears while the connection runs (the
/// watcher sees the folder's `.codex`) closes the door for the next request and ends a card that
/// waits, each with the door's own sentence; nothing is sent. The first request, in the folder
/// without it, is served as before.
#[test]
fn a_codex_configuration_appearing_mid_connection_closes_the_door() {
    let srv = server();
    let t0 = json!([quiet("GET", "/staging-api/echo"), post("/staging-api/items", "{\"a\":1}"), quiet("GET", "/staging-api/echo"), {"text": "a"}]);
    let e = codex_setup(json!([t0]), &srv.origin(), true);
    let dir = e.ws.join(".codex");
    let s = format!(
        "{}{OPEN_CODEX}{SUBMIT}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\nsettle\nmkdir {}\nwrite-file {} model = 1\nwait-for 20000 /vault/hub/waiting == 0\n{}settle\n{SELECT_ROW}{}",
        unlock_lines(),
        dir.display(),
        dir.join("config.toml").display(),
        turn_done(0),
        dump(&e, "a.json")
    );
    let (code, out) = run_codex(&e, &s, &[]);
    assert_eq!(code, 0, "{out}");
    let r = codex_answers(&e);
    assert_eq!(r.len(), 3, "{r:?}");
    assert_eq!(status(&r[0]), 200, "before the configuration: {}", r[0]);
    for x in &r[1..] {
        assert_eq!(status(x), 403, "{x}");
        assert_eq!(refusal(x), ("denied".to_string(), ferrum_vault::hub::CODEX_CONFIG.to_string()), "the door's own sentence");
    }
    let a = state(&e, "a.json");
    assert_eq!(card(&a, 0)["answer"], "Cancelled (the request ended in Ferrum)", "the waiting card ended: {}", card(&a, 0));
    assert_eq!(hub_of(&a)["codexClosed"], json!(["codex"]), "{}", hub_of(&a));
    assert!(details_of(&a).iter().any(|l| l == ferrum::vault::view::CODEX_CONFIG_DETAILS), "{:?}", details_of(&a));
    assert_eq!(srv.requests().len(), 1, "only the first read was sent");
    nothing_leaked(&e, &out);
}

/// One Codex turn reading `/staging-api/echo`: whether the process had the variable, and
/// `whyCodex`. `extra`: more environment of the app.
fn codex_read_once(e: &agent_env::Env, extra: &[(&str, &str)]) -> (bool, Value) {
    let s = format!("{}{OPEN_CODEX}{SUBMIT}{}settle\n{}", unlock_lines(), turn_done(0), dump(e, "a.json"));
    let (code, out) = run_codex(e, &s, extra);
    assert_eq!(code, 0, "{out}");
    nothing_leaked(e, &out);
    (codex_has_variable(e) == vec![true], hub_of(&state(e, "a.json"))["whyCodex"].clone())
}

/// A Codex configuration in a parent folder, up to the repository's root,
/// closes the address too (the opened folder is a subfolder of a repository whose root holds
/// `.codex/config.toml`); the same layout without it gets the address; a `.codex` in the user's
/// home (a temp HOME above the folder) never blocks.
#[test]
fn a_codex_configuration_in_a_parent_folder_closes_the_address() {
    let srv = server();
    let turn = json!([[quiet("GET", "/staging-api/echo"), {"text": "done"}]]);
    // e.root is the repository's root, e.ws its subfolder
    let e = codex_setup(turn.clone(), &srv.origin(), true);
    std::fs::create_dir_all(e.root.join(".git")).unwrap();
    std::fs::create_dir_all(e.root.join(".codex")).unwrap();
    std::fs::write(e.root.join(".codex/config.toml"), "model = \"fixture\"\n").unwrap();
    let (has, why) = codex_read_once(&e, &[]);
    assert!(!has, "a parent's .codex: no address");
    assert_eq!(why, ferrum_vault::hub::CODEX_CONFIG);
    assert!(srv.requests().is_empty());
    // the same layout without it
    let e = codex_setup(turn.clone(), &srv.origin(), true);
    std::fs::create_dir_all(e.root.join(".git")).unwrap();
    let (has, why) = codex_read_once(&e, &[]);
    assert!(has, "no .codex: the address");
    assert!(why.is_null(), "{why}");
    // the user's own ~/.codex above the folder (HOME is e.root here)
    let e = codex_setup(turn, &srv.origin(), true);
    std::fs::create_dir_all(e.root.join(".codex")).unwrap();
    std::fs::write(e.root.join(".codex/config.toml"), "model = \"fixture\"\n").unwrap();
    let home = e.root.to_string_lossy().into_owned();
    let (has, why) = codex_read_once(&e, &[("HOME", &home), ("USERPROFILE", &home)]);
    assert!(has, "the home's .codex is the user's own: {why}");
}

/// A `.codex` entry the project scan does not report as an item still
/// blocks: an empty `.codex` folder, and a file named `.Codex` (the name without case).
#[test]
fn a_codex_entry_the_scan_does_not_report_still_closes_the_address() {
    let srv = server();
    let turn = json!([[quiet("GET", "/staging-api/echo"), {"text": "done"}]]);
    let e = codex_setup(turn.clone(), &srv.origin(), true);
    std::fs::create_dir_all(e.root.join(".git")).unwrap();
    std::fs::create_dir_all(e.ws.join(".codex")).unwrap();
    let (has, why) = codex_read_once(&e, &[]);
    assert!(!has, "an empty .codex folder");
    assert_eq!(why, ferrum_vault::hub::CODEX_CONFIG);
    let e = codex_setup(turn, &srv.origin(), true);
    std::fs::create_dir_all(e.root.join(".git")).unwrap();
    std::fs::write(e.ws.join(".Codex"), "x").unwrap();
    let (has, why) = codex_read_once(&e, &[]);
    assert!(!has, "a file named .Codex");
    assert_eq!(why, ferrum_vault::hub::CODEX_CONFIG);
    assert!(srv.requests().is_empty());
}

/// A `.CODEX` that appears mid-connection (the watcher, the name
/// without case) and goes again: the same process stays refused (closed until it starts again);
/// a restarted connection, in the folder without it, gets an address and is served.
#[test]
fn a_connection_closed_by_a_codex_entry_stays_closed_until_it_restarts() {
    let srv = server();
    let t0 = json!([quiet("GET", "/staging-api/echo"), {"text": "a"}]);
    let t1 = json!([quiet("GET", "/staging-api/echo"), {"text": "b"}]);
    let e = codex_setup(json!([t0, t1]), &srv.origin(), true);
    std::fs::create_dir_all(e.root.join(".git")).unwrap();
    let f = e.ws.join(".CODEX");
    let s = format!(
        "{}{OPEN_CODEX}{}{}write-file {} x\nwait-for 20000 /vault/hub/codexClosed/0 == \"codex\"\nremove-file {}\nwait 1500\nsettle\n{}{}{}cmd agent.test.endConnection\nwait-for 20000 /vault/endpoint/connections == 0\nsettle\n{}wait-for 120000 /vault/endpoint/requests == 3\nwait 1500\nsettle\n{}",
        unlock_lines(),
        submit("one"),
        turn_done(0),
        f.display(),
        f.display(),
        dump(&e, "b.json"),
        submit("two"),
        turn_done(1),
        submit("three"),
        dump(&e, "a.json")
    );
    let (code, out) = run_codex(&e, &s, &[]);
    assert_eq!(code, 0, "{out}");
    let b = state(&e, "b.json");
    assert_eq!(hub_of(&b)["codexConfig"], false, "the folder's own flag is not what refuses: {}", hub_of(&b));
    let r = codex_answers(&e);
    assert_eq!(r.len(), 3, "{r:?}");
    assert_eq!(status(&r[0]), 200, "{}", r[0]);
    assert_eq!(status(&r[1]), 403, "the same process after the entry went: {}", r[1]);
    assert_eq!(refusal(&r[1]), ("denied".to_string(), ferrum_vault::hub::CODEX_CONFIG.to_string()));
    assert_eq!(status(&r[2]), 200, "a restarted connection: {}", r[2]);
    assert_eq!(codex_has_variable(&e), vec![true, true], "both processes had the variable");
    assert_eq!(srv.requests().len(), 2);
    nothing_leaked(&e, &out);
}

/// The local door is named for Claude Code and Codex through Ferrum's bridges only: a custom ACP
/// agent never gets the address (the door does not widen).
#[test]
fn a_custom_acp_agent_gets_no_variable() {
    let srv = server();
    let e = agent_env::env(true, "generic", json!([[{"has_env": "FERRUM_VAULT_URL"}, {"text": "done"}]]));
    let k = key();
    let f = folder(&e);
    let keys: &[(&str, &[(&str, &str)])] = &[("staging-api/default", &[("token", k.as_str())])];
    seed_vault(&e.cfg, &[quick(&srv.origin(), true)], keys, &[(f.as_str(), NAME)]);
    let s = format!("{}{}{SUBMIT}{}settle\n{}", unlock_lines(), agent_env::OPEN, turn_done(0), dump(&e, "a.json"));
    let (code, out) = run_vault(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let tr = a["agent"]["conns"][0]["transcript"].to_string();
    assert!(tr.contains("has_env:FERRUM_VAULT_URL:false"), "{tr}");
    assert_eq!((endpoint_of(&a)["listening"].clone(), endpoint_of(&a)["chats"].clone()), (json!(false), json!(0)), "{}", endpoint_of(&a));
    assert_eq!((hub_of(&a)["local"].clone(), hub_of(&a)["codexLocal"].clone()), (json!([]), json!([])), "{}", hub_of(&a));
}

/// Remote Codex is refused with a fixed reason (its one process would need the relay's port at
/// its start): no variable, the http step finds none.
#[test]
fn codex_in_a_remote_window_gets_no_address() {
    let srv = server();
    let e = agent_env::env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "codex"}));
    codex_script(&e, json!({ "turns": [[quiet("GET", "/staging-api/echo"), {"text": "done"}]], "log": true, "unique_threads": true }));
    let trust = format!("test+Ubuntu:{}", e.ws.display());
    ferrum::trust::record_key_to(&e.cfg.join("workspace-trust.json"), &trust, ferrum::trust::identity_full(&e.ws), true, None).unwrap();
    std::fs::create_dir_all(e.root.join("home")).unwrap();
    let k = key();
    let f = remote_folder(&e);
    let keys: &[(&str, &[(&str, &str)])] = &[("staging-api/default", &[("token", k.as_str())])];
    seed_vault(&e.cfg, &[quick(&srv.origin(), true)], keys, &[(f.as_str(), NAME)]);
    let v = codex_vars(&e);
    let vars: Vec<(&str, &str)> = v.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let (code, out) = run_remote_window(&e, &one_codex_turn(&e), &vars);
    assert_eq!(code, 0, "{out}");
    assert_eq!(codex_has_variable(&e), vec![false], "no address for Codex in a remote window");
    let r = codex_answers(&e);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(r[0]["error"], "no variable", "{}", r[0]);
    let a = state(&e, "a.json");
    assert_eq!(hub_of(&a)["whyCodex"], ferrum::vault::hub::CODEX_REMOTE, "{}", hub_of(&a));
    assert_eq!(endpoint_of(&a)["connections"], 0, "{}", endpoint_of(&a));
    assert!(srv.requests().is_empty());
}
