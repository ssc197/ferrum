//! Vault: a key proposed by the agent, the proposal's row in the chat. The real `ferrum` in scripted headless mode and the
//! fake `claude` (its `mcp_call` step). The row is painted from `vault::propose`'s state; its
//! buttons are clicked where the dump says they were painted (`/agent/view/forge/proposals`),
//! after the cards' input guard (`advance 500` on the virtual clock).
//!
//! No key ever reaches an agent. The row shows only Ferrum's labels and the
//! proposal's bounded members, never a key, never a sentence of the agent's; it moves no UI by
//! itself; it is never text for a model or a file.
#![cfg(unix)]

#[path = "agent_env/mod.rs"]
mod agent_env;
#[path = "agent_vault_env/mod.rs"]
mod agent_vault_env;

use agent_env::{dump, state, turn_done};
use agent_vault_env::*;
use ferrum::vault::propose as p;
use ferrum_vault::propose::Refused;
use serde_json::{Value, json};

const NEW_CHAT: &str = "cmd workbench.action.chat.newChat {\"agent\": \"claude-code\"}\n"; // Names the agent it gets
const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"set up a key for the stage API\"}\n";
const ORIGIN: &str = "https://api.example.com";
/// A window wide and tall enough that a waiting row is never scrolled.
const WIDE: &str = "resize 1400 1000\n";
/// A key as typed (key-shaped; the leak oracle in it).
const KEY: &str = "sk-zq7canary-Q2xV9pLmN4tR8sWkY1zB6cH3dF7gJ0aE5";
/// The cards' input guard over, on the virtual clock.
const GUARD: &str = "settle\nadvance 500\n";

fn submit(text: &str) -> String {
    format!("cmd workbench.action.chat.submit {{\"text\": \"{text}\"}}\n")
}

/// The fixture: a header `api-key`, one version header, an example.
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

/// A trusted workspace whose default agent is Claude Code playing `turns`.
fn claude(turns: Value) -> agent_env::Env {
    env_claude(json!({"turns": turns, "unique_rids": true, "notes": "the notes of the turn"}))
}

fn run(e: &agent_env::Env, script: &str) -> (i32, String) {
    run_with(e, script, &[])
}

fn run_with(e: &agent_env::Env, script: &str, extra: &[(&str, &str)]) -> (i32, String) {
    let out = e.root.join("vault-url.txt").to_string_lossy().into_owned();
    let mut vars: Vec<(&str, &str)> = vec![("FAKE_CLAUDE_VAULT_URL_OUT", &out)];
    vars.extend_from_slice(extra);
    run_vault_env(e, script, &vars)
}

fn ok(e: &agent_env::Env, script: &str) -> String {
    let (code, out) = run(e, script);
    assert_eq!(code, 0, "{out}");
    out
}

fn painted(e: &agent_env::Env, name: &str) -> String {
    format!("dump-painted {}\n", e.root.join(name).display())
}

/// Every painted item of one paint.
fn painted_items(e: &agent_env::Env, name: &str) -> Vec<Value> {
    serde_json::from_str(&std::fs::read_to_string(e.root.join(name)).unwrap_or_default()).unwrap_or_default()
}

/// The painted texts of one paint, in order.
fn painted_texts(e: &agent_env::Env, name: &str) -> Vec<String> {
    painted_items(e, name).iter().filter_map(|p| p["text"].as_str().map(str::to_string)).collect()
}

/// The row `id` as the chat painted it (Null: not painted).
fn row_of(a: &Value, id: u64) -> Value {
    a["agent"]["view"]["forge"]["proposals"][id.to_string()].clone()
}

fn texts_of(a: &Value, id: u64) -> Vec<String> {
    row_of(a, id)["texts"].as_array().cloned().unwrap_or_default().iter().filter_map(|t| t.as_str().map(str::to_string)).collect()
}

/// `vault::propose`'s rows (the dump).
fn rows(a: &Value) -> Vec<Value> {
    a["vault"]["propose"]["rows"].as_array().cloned().unwrap_or_default()
}

/// A click on button `what` (`review`, `dismiss`, `openAgain`) of row `id`, after the guard.
fn click(id: u64, what: &str) -> String {
    format!("{GUARD}click-at /agent/view/forge/proposals/{id}/{what}\nsettle\n")
}

/// The same click at once (inside the guard).
fn click_now(id: u64, what: &str) -> String {
    format!("click-at /agent/view/forge/proposals/{id}/{what}\nsettle\n")
}

/// The texts a waiting row of [`proposal`] shows, before the warning.
fn fixture_head(name: &str) -> Vec<String> {
    ["Claude Code proposes a key", "Name", name, "Sent to", "api.example.com", "over https, under /public/v1", "Sent as", "A header: api-key", "Also sent", "api-version: 2024-02-01"].iter().map(|s| s.to_string()).collect()
}

/// Open the chat, send one message, wait for its turn, paint, dump `a.json`.
fn one_turn(e: &agent_env::Env) -> String {
    format!("{WIDE}{OPEN_CLAUDE}{SUBMIT}{}settle\n{}{}", turn_done(0), painted(e, "p.json"), dump(e, "a.json"))
}

/// The chat's extras (the dump's `"<at>:<Debug>"` strings) other than the turns' stop rows.
fn extras(a: &Value) -> Vec<String> {
    a["agent"]["extras"].as_object().into_iter().flat_map(|m| m.values()).flat_map(|v| v.as_array().cloned().unwrap_or_default()).filter_map(|x| x.as_str().map(str::to_string)).filter(|x| !x.contains(":Stop {")).collect()
}

// ------------------------------------------------------------------ what the row shows

#[test]
fn the_row_shows_ferrums_labels_and_the_bounded_members_and_nothing_else() {
    let basic = json!({"name": "billing", "address": "https://billing.example.org:8443", "sent_as": "basic", "user_name": "svc-reader"});
    let e = claude(json!([[propose(proposal("staging-api"), 41), {"text": "done"}], [propose(basic, 42), {"text": "done"}]]));
    let s = format!("{}{}{}{}settle\n{}{}", one_turn(&e), click(1, "dismiss"), submit("two"), turn_done(1), painted(&e, "q.json"), dump(&e, "b.json"));
    ok(&e, &s);
    let a = state(&e, "a.json");
    let t = texts_of(&a, 1);
    // Ferrum's title and labels, each member after its label, Ferrum's warning, the buttons
    assert_eq!(t[..10].to_vec(), fixture_head("staging-api"), "{t:?}");
    assert_eq!(t[10..t.len() - 2].join(" "), p::ROW_WARNING, "{t:?}");
    assert_eq!(t[t.len() - 2..].to_vec(), vec![p::REVIEW.to_string(), p::DISMISS.to_string()]);
    // nothing else of the proposal: not its example, not its query names
    let all = painted_texts(&e, "p.json").join("\n");
    for n in ["Example", "/runs", "changed_since", "limit"] {
        assert!(!all.contains(n), "{n} is painted");
    }
    // what the chat painted inside the row is exactly what the dump says it painted
    let card = row_of(&a, 1)["rect"].as_array().cloned().unwrap();
    let (cx, cy, cw, ch) = (card[0].as_f64().unwrap(), card[1].as_f64().unwrap(), card[2].as_f64().unwrap(), card[3].as_f64().unwrap());
    let inside: Vec<String> = painted_items(&e, "p.json")
        .into_iter()
        .filter(|i| i["text"].is_string())
        .filter(|i| i["x"].as_f64().is_some_and(|x| x >= cx && x < cx + cw) && i["y"].as_f64().is_some_and(|y| y >= cy && y < cy + ch))
        .map(|i| i["text"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(inside, t, "the row painted something the dump does not name");
    // both buttons secondary: the same fill, none of them a primary button
    let fill_at = |r: &Value| -> String {
        let r = r.as_array().unwrap();
        painted_items(&e, "p.json").into_iter().filter(|i| i["kind"] == "rect" && i["rect"].as_array() == Some(r)).map(|i| i["fill"].as_str().unwrap_or("").to_string()).next().unwrap_or_default()
    };
    let (f1, f2) = (fill_at(&row_of(&a, 1)["review"]), fill_at(&row_of(&a, 1)["dismiss"]));
    assert!(!f1.is_empty() && f1 == f2, "{f1} {f2}");
    // the other kinds of "Sent as", a port in the warning colour
    let b = state(&e, "b.json");
    let t = texts_of(&b, 2);
    assert_eq!(t[..7].to_vec(), ["Claude Code proposes a key", "Name", "billing", "Sent to", "billing.example.org:8443", "over https, port 8443", "Sent as"], "{t:?}");
    assert_eq!(t[7], "Basic (user name svc-reader and key)");
    assert!(!t.iter().any(|x| x == "Also sent"), "{t:?}");
    let fields = row_of(&b, 2)["fields"].as_array().cloned().unwrap();
    assert_eq!((fields[2]["rows"][0].clone(), fields[2]["warning"].clone()), (json!("over https, port 8443"), json!(true)), "{fields:?}");
    assert_eq!((fields[0]["mono"].clone(), fields[1]["mono"].clone(), fields[3]["mono"].clone()), (json!(false), json!(true), json!(false)), "the host alone is monospace: {fields:?}");
    assert_eq!(row_of(&b, 2)["hostRows"], json!(["billing.example.org:8443"]));
}

#[test]
fn the_row_takes_no_focus_opens_no_form_and_shows_no_notification() {
    // the user is typing in the chat's input when the proposal comes
    let e = claude(json!([[sleep(1500), propose(proposal("staging-api"), 41), {"text": "done"}]]));
    let s = format!("{WIDE}{OPEN_CLAUDE}{SUBMIT}settle\nclick-at /agent/view/forge/composer/textRect\nsettle\n{}text half a sent\nwait-for 20000 /vault/propose/shown == 1\nsettle\n{}{}", dump(&e, "b.json"), turn_done(0), dump(&e, "a.json"));
    ok(&e, &s);
    let (b, a) = (state(&e, "b.json"), state(&e, "a.json"));
    assert_eq!(rows(&a)[0]["state"], "waiting");
    assert!(row_of(&a, 1)["review"].is_array(), "the row is painted: {}", row_of(&a, 1));
    // the focus did not move: the input keeps it, no button of the row is focused
    let v = &a["agent"]["view"];
    assert!(v["focus"].is_null(), "{}", v["focus"]);
    assert_eq!(v["forge"]["composer"]["inputFocused"], true);
    assert_eq!(v["input"], "half a sent", "the typing went on into the input");
    assert_eq!(a["focus"], b["focus"]);
    // no form, no modal, no notification, no attention, no other view
    assert!(a["vault"]["quick"].is_null(), "{}", a["vault"]["quick"]);
    assert!(a["modal"].is_null());
    assert_eq!(a["notifications"], b["notifications"], "{}", a["notifications"]);
    assert_eq!(a["agent"]["attention"], json!([]));
    assert_eq!(a["sidebarViews"], b["sidebarViews"]);
    assert_eq!(a["vault"]["started"], false);
}

#[test]
fn the_host_line_of_the_row_is_whole_at_a_narrow_width() {
    // 80 bytes, five labels, letters and hyphens only (no piece of it looks like a key)
    let host = "exampleapp-stage-web-api-westeurope-gateway.central-north.region.cloudapp.azure.com";
    let host = &host[host.len() - 80..];
    let host = host.trim_start_matches(['-', '.']);
    let host = format!("{}{}", &"abcdefgh"[..80 - host.len()], host);
    assert_eq!(host.len(), 80, "{host}");
    let mut pr = proposal("staging-api");
    pr["address"] = json!(format!("https://{host}"));
    assert!(ferrum_vault::propose::check(pr.as_object().unwrap()).is_ok(), "the fixture is a proposal Ferrum takes");
    let e = claude(json!([[propose(pr, 41), {"text": "done"}]]));
    // the chat at its narrowest
    let s = format!("resize 900 900\n{OPEN_CLAUDE}{SUBMIT}{}settle\n{}{}", turn_done(0), painted(&e, "p.json"), dump(&e, "a.json"));
    ok(&e, &s);
    let a = state(&e, "a.json");
    let r = row_of(&a, 1);
    let host_rows: Vec<String> = r["hostRows"].as_array().cloned().unwrap_or_default().iter().map(|x| x.as_str().unwrap().to_string()).collect();
    assert!(host_rows.len() >= 2, "the host is wrapped at this width: {host_rows:?} (aux {})", a["auxWidth"]);
    assert_eq!(host_rows.concat(), host, "every byte of the host, in order");
    // painted: each of its rows a text of its own, in the monospace font, inside the row,
    // and no cut mark anywhere in the row
    let card = r["rect"].as_array().cloned().unwrap();
    let right = card[0].as_f64().unwrap() + card[2].as_f64().unwrap();
    let items = painted_items(&e, "p.json");
    for hr in &host_rows {
        let it = items.iter().find(|i| i["text"].as_str() == Some(hr.as_str())).unwrap_or_else(|| panic!("{hr} is not painted"));
        assert!(it["x"].as_f64().unwrap() + it["width"].as_f64().unwrap() <= right, "{hr} runs out of the row: {it}");
    }
    // (the members' rows: "Review in Add key…" is Ferrum's own label)
    for f in r["fields"].as_array().cloned().unwrap_or_default() {
        for t in f["rows"].as_array().cloned().unwrap_or_default() {
            let t = t.as_str().unwrap_or("");
            assert!(!t.contains('\u{2026}') && !t.contains("..."), "a cut mark: {t}");
        }
    }
}

#[test]
fn a_chat_not_on_screen_gets_its_row_and_nothing_else_moves() {
    let e = claude(json!([[sleep(2500), propose(proposal("staging-api"), 41), {"text": "done"}]]));
    let s = format!(
        "{WIDE}{OPEN_CLAUDE}{SUBMIT}settle\ncmd workbench.action.chat.close\nsettle\n{}wait-for 20000 /vault/propose/shown == 1\n{}settle\n{}cmd workbench.action.chat.open\nsettle\n{}",
        dump(&e, "b.json"),
        turn_done(0),
        dump(&e, "a.json"),
        dump(&e, "c.json")
    );
    ok(&e, &s);
    let (b, a, c) = (state(&e, "b.json"), state(&e, "a.json"), state(&e, "c.json"));
    assert_eq!(b["auxVisible"], false, "the chat was hidden");
    assert_eq!(a["auxVisible"], false, "the proposal did not show the chat");
    assert_eq!((a["focus"].clone(), a["sidebarViews"].clone()), (b["focus"].clone(), b["sidebarViews"].clone()));
    assert_eq!(a["notifications"], b["notifications"]);
    assert_eq!(a["agent"]["attention"], json!([]), "no attention for a proposal");
    assert!(a["vault"]["quick"].is_null() && a["modal"].is_null());
    assert_eq!(rows(&a).len(), 1);
    // shown again: the row is there, waiting
    assert_eq!(rows(&c)[0]["state"], "waiting");
    assert_eq!(texts_of(&c, 1)[..10].to_vec(), fixture_head("staging-api"));
}

// ------------------------------------------------------------------ the buttons

#[test]
fn review_opens_the_form_and_the_row_says_opened_with_open_again() {
    let e = claude(json!([[propose(proposal("staging-api"), 41), {"text": "done"}]]));
    let s = format!("{}{}wait-for 5000 /vault/quick/focus == \"address\"\nsettle\n{}{}", one_turn(&e), click(1, "review"), painted(&e, "q.json"), dump(&e, "b.json"));
    ok(&e, &s);
    let b = state(&e, "b.json");
    assert_eq!(rows(&b)[0]["state"], "opened");
    let q = &b["vault"]["quick"];
    assert_eq!((q["name"]["value"].clone(), q["address"]["value"].clone(), q["key"]["filled"].clone()), (json!("staging-api"), json!(format!("{ORIGIN}/public/v1")), json!(false)), "{q}");
    // one line: "Opened in Add key" and its link; no button of the waiting row
    assert_eq!(texts_of(&b, 1), vec![p::OPENED.to_string(), p::OPEN_AGAIN.to_string()]);
    let r = row_of(&b, 1);
    assert!(r["review"].is_null() && r["dismiss"].is_null() && r["openAgain"].is_array(), "{r}");
    let waiting = row_of(&state(&e, "a.json"), 1)["rect"][3].as_f64().unwrap();
    assert!(r["rect"][3].as_f64().unwrap() < waiting / 2.0, "one line: {}", r["rect"]);
    let acts = b["agent"]["view"]["acts"].to_string();
    assert!(!acts.contains("ProposalReview") && acts.contains("ProposalOpenAgain(1)"), "{acts}");
}

#[test]
fn open_again_on_the_rows_own_open_form_only_shows_it_and_keeps_the_typed_key() {
    let e = claude(json!([[propose(proposal("staging-api"), 41), {"text": "done"}]]));
    let s = format!(
        "{}{}wait-for 5000 /vault/quick/focus == \"address\"\nsettle\nclick-at /vault/quick/key/rect\nsettle\ntext {KEY}\nsettle\n{}{}{}",
        one_turn(&e),
        click(1, "review"),
        dump(&e, "b.json"),
        click(1, "openAgain"),
        dump(&e, "c.json")
    );
    let out = ok(&e, &s);
    let (b, c) = (state(&e, "b.json"), state(&e, "c.json"));
    assert_eq!(b["vault"]["quick"]["key"]["filled"], true);
    assert!(c["modal"].is_null(), "no question: {}", c["modal"]);
    assert_eq!(c["vault"]["quick"]["key"]["filled"], true, "the typed key is kept");
    assert_eq!(c["vault"]["quick"]["id"], b["vault"]["quick"]["id"], "the same form");
    assert_eq!(rows(&c)[0]["state"], "opened");
    assert!(!out.contains("zq7canary"));
    assert!(!std::fs::read_to_string(e.root.join("bin/claude.log")).unwrap_or_default().contains("zq7canary"), "the agent was sent the typed key");
}

#[test]
fn dismiss_makes_the_row_one_line_and_its_buttons_go() {
    let e = claude(json!([[propose(proposal("staging-api"), 41), {"text": "done"}]]));
    let s = format!("{}{}{}{}", one_turn(&e), click(1, "dismiss"), painted(&e, "q.json"), dump(&e, "b.json"));
    ok(&e, &s);
    let b = state(&e, "b.json");
    assert_eq!((rows(&b)[0]["state"].clone(), rows(&b)[0]["facts"].clone()), (json!("dismissed"), Value::Null));
    assert_eq!(texts_of(&b, 1), vec![p::DISMISSED.to_string()]);
    let r = row_of(&b, 1);
    assert!(r["review"].is_null() && r["dismiss"].is_null() && r["openAgain"].is_null(), "{r}");
    let acts = b["agent"]["view"]["acts"].to_string();
    assert!(!acts.contains("Proposal"), "{acts}");
    // the proposal's facts are painted nowhere any more
    let all = painted_texts(&e, "q.json").join("\n");
    assert!(!all.contains("staging-api") && !all.contains("api.example.com"), "{all}");
    assert!(b["vault"]["quick"].is_null());
}

#[test]
fn the_buttons_wait_for_the_input_guard_and_enter_in_the_chat_never_presses_them() {
    let e = claude(json!([[propose(proposal("staging-api"), 41), {"text": "done"}], [{"text": "two"}]]));
    let s = format!(
        "{WIDE}{OPEN_CLAUDE}{SUBMIT}{}settle\n{}{}{}{}click-at /agent/view/forge/composer/textRect\ntext go on\nkey enter\n{}settle\n{}{}{}{}",
        turn_done(0),
        dump(&e, "a.json"),
        click_now(1, "review"),
        click_now(1, "dismiss"),
        dump(&e, "b.json"),
        turn_done(1),
        dump(&e, "c.json"),
        click(1, "review"),
        "wait-for 5000 /vault/quick != null\n",
        dump(&e, "d.json")
    );
    ok(&e, &s);
    let (a, b, c, d) = (state(&e, "a.json"), state(&e, "b.json"), state(&e, "c.json"), state(&e, "d.json"));
    assert_eq!(row_of(&a, 1)["ready"], false, "the guard runs when the row appears");
    // a click inside the guard does nothing
    assert_eq!(rows(&b)[0]["state"], "waiting", "{:?}", rows(&b));
    assert!(b["vault"]["quick"].is_null());
    // Enter in the chat's input sends the message and never reaches the row
    assert_eq!(c["agent"]["conns"][0]["turns"].as_array().map(Vec::len), Some(2), "the message was sent");
    assert_eq!(rows(&c)[0]["state"], "waiting");
    assert!(c["vault"]["quick"].is_null());
    assert!(c["agent"]["view"]["focus"].is_null());
    // after the guard the click works
    assert_eq!(rows(&d)[0]["state"], "opened");
}

/// Tab onto the row's button, then Enter: taken only after the guard (the keyboard too).
#[test]
fn enter_on_a_focused_button_of_the_row_waits_for_the_guard() {
    let e = claude(json!([[propose(proposal("staging-api"), 41), {"text": "done"}]]));
    // Tab from the input walks the chat's actions until the row's Dismiss has the focus
    let mut tabs = String::new();
    for _ in 0..40 {
        tabs.push_str("key tab\n");
    }
    let s = format!("{WIDE}{OPEN_CLAUDE}{SUBMIT}{}settle\n{}", turn_done(0), dump(&e, "a.json"));
    ok(&e, &s);
    let acts: Vec<String> = state(&e, "a.json")["agent"]["view"]["acts"].as_array().cloned().unwrap_or_default().iter().map(|a| a["act"].as_str().unwrap_or("").to_string()).collect();
    let n = acts.iter().filter(|a| !a.starts_with("Input")).position(|a| a == "ProposalDismiss(1)").expect("the row's Dismiss is an action") + 1;
    let tabs: String = "key tab\n".repeat(n);
    let e = claude(json!([[propose(proposal("staging-api"), 41), {"text": "done"}]]));
    let s = format!("{WIDE}{OPEN_CLAUDE}{SUBMIT}{}settle\nclick-at /agent/view/forge/composer/textRect\n{tabs}{}key enter\nsettle\n{}{GUARD}key enter\nsettle\n{}", turn_done(0), dump(&e, "f.json"), dump(&e, "b.json"), dump(&e, "c.json"));
    ok(&e, &s);
    let f = state(&e, "f.json");
    assert_eq!(f["agent"]["view"]["focus"], "ProposalDismiss(1)", "{}", f["agent"]["view"]["focus"]);
    assert_eq!(rows(&state(&e, "b.json"))[0]["state"], "waiting", "Enter inside the guard does nothing");
    assert_eq!(rows(&state(&e, "c.json"))[0]["state"], "dismissed");
}

// ------------------------------------------------------------------ never text

#[test]
fn a_proposal_row_is_not_written_to_the_chats_history_and_is_gone_after_a_reload() {
    let e = claude(json!([[propose(proposal("rowneedle-api"), 41), {"text": "done"}]]));
    let s = format!("{}{}wait-for 5000 /vault/quick != null\n{}", one_turn(&e), click(1, "review"), dump(&e, "b.json"));
    ok(&e, &s);
    assert_eq!(rows(&state(&e, "b.json"))[0]["state"], "opened");
    // no file Ferrum wrote holds the row
    let needles = ["rowneedle", "proposes a key", p::OPENED, p::ROW_WARNING, "KeyProposal"];
    for dir in [e.cfg.clone(), e.root.join("state")] {
        for f in walk(&dir) {
            let t = String::from_utf8_lossy(&std::fs::read(&f).unwrap_or_default()).into_owned();
            for n in needles {
                assert!(!t.contains(n), "{} holds {n}", f.display());
            }
        }
    }
    // a new run of Ferrum: the chat and its history come back, the row does not
    let s = format!("{WIDE}{OPEN_CLAUDE}settle\nwait 1500\nsettle\n{}{}", painted(&e, "r.json"), dump(&e, "r.json.state"));
    ok(&e, &s);
    let r = state(&e, "r.json.state");
    assert!(rows(&r).is_empty(), "{:?}", rows(&r));
    assert!(!r["agent"]["extras"].to_string().contains("KeyProposal"), "{}", r["agent"]["extras"]);
    assert_eq!(r["agent"]["view"]["forge"]["proposals"], json!({}));
    let all = painted_texts(&e, "r.json").join("\n");
    assert!(!all.contains("proposes a key") && !all.contains(p::OPENED), "{all}");
}

fn walk(d: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

#[test]
fn copying_the_chat_or_handing_it_off_carries_no_proposal_row() {
    let e = claude(json!([[propose(proposal("rowneedle-api"), 41), {"text": "the agent's answer"}], [propose(proposal("other-api"), 42), {"text": "second"}]]));
    let s = format!(
        "{}{}{}{}settle\ncmd workbench.action.chat.selectAll\nsettle\ncmd workbench.action.chat.copySelection\nsettle\n{}click-at /agent/view/forge/composer/textRect\nkey ctrl+v\nsettle\n{}cmd workbench.action.chat.handoff\nwait-for 30000 /agent/handoff/stage == \"review\"\nsettle\n{}",
        one_turn(&e),
        click(1, "dismiss"),
        submit("two"),
        turn_done(1),
        dump(&e, "s.json"),
        dump(&e, "c.json"),
        dump(&e, "h.json")
    );
    ok(&e, &s);
    let sel = state(&e, "s.json")["agent"]["view"]["forge"]["transcript"]["selection"]["text"].as_str().unwrap_or_default().to_string();
    assert!(sel.contains("set up a key for the stage API") && sel.contains("the agent's answer"), "select all took the chat: {sel}");
    let pasted = state(&e, "c.json")["agent"]["view"]["input"].as_str().unwrap_or_default().to_string();
    assert!(pasted.contains("the agent's answer"), "the copy reached the clipboard: {pasted}");
    let h = state(&e, "h.json");
    let doc = std::fs::read_to_string(h["agent"]["handoff"]["doc"].as_str().expect("a handoff document")).unwrap_or_default();
    assert!(doc.contains("## Facts"), "{doc}");
    for (what, text) in [("the selection", &sel), ("the copy", &pasted), ("the handoff", &doc)] {
        for n in ["proposes a key", "rowneedle", "other-api", p::ROW_WARNING, p::REVIEW, p::DISMISSED, p::OPENED, "Sent as", "api-version"] {
            assert!(!text.contains(n), "{what} holds {n}: {text}");
        }
    }
}

#[test]
fn the_row_says_how_many_more_were_not_shown() {
    let t0 = json!([propose(proposal("staging-api"), 41), propose(proposal("other-api"), 42), {"text": "a"}]);
    let t1 = json!([propose(proposal("third-api"), 43), propose(proposal("fourth-api"), 44), propose(proposal("fifth-api"), 45), {"text": "b"}]);
    let e = claude(json!([t0, t1]));
    let s = format!("{}{}{}{}settle\n{}", one_turn(&e), click(1, "dismiss"), submit("two"), turn_done(1), dump(&e, "b.json"));
    ok(&e, &s);
    let a = state(&e, "a.json");
    assert!(texts_of(&a, 1).contains(&p::ONE_MORE.to_string()), "{:?}", texts_of(&a, 1));
    let b = state(&e, "b.json");
    let t = texts_of(&b, 2);
    assert!(t.contains(&"2 more proposals were not shown.".to_string()), "{t:?}");
    assert_eq!(t[2], "third-api", "the first of the turn stays: {t:?}");
    // the dismissed row says nothing more
    assert_eq!(texts_of(&b, 1), vec![p::DISMISSED.to_string()]);
}

// ------------------------------------------------------------------ the door, the chat's rows

/// Vault turned off after the row came: the row stays; Review opens nothing and says the door
/// is closed; no service starts (m1).
#[test]
fn with_vault_turned_off_the_row_stays_and_review_opens_nothing() {
    let e = claude(json!([[propose(proposal("staging-api"), 41), {"text": "done"}]]));
    let settings = json!({"ferrum.agent.defaultAgent": "claude-code", "ferrum.features.vault": false});
    let s = format!("{}write-file {} {settings}\nwait-state 10000 /features/vault/on false\nsettle\n{}{}{}", one_turn(&e), e.cfg.join("settings.json").display(), dump(&e, "b.json"), click(1, "review"), dump(&e, "c.json"));
    ok(&e, &s);
    let b = state(&e, "b.json");
    assert_eq!(rows(&b).len(), 1, "the row survives Vault off: {:?}", rows(&b));
    assert_eq!(texts_of(&b, 1)[..10].to_vec(), fixture_head("staging-api"));
    let c = state(&e, "c.json");
    assert_eq!((rows(&c)[0]["state"].clone(), rows(&c)[0]["noDoor"].clone()), (json!("waiting"), json!(true)), "{:?}", rows(&c));
    assert!(c["vault"]["quick"].is_null(), "nothing opens: {}", c["vault"]["quick"]);
    assert_eq!(c["vault"]["started"], false, "no service with Vault off");
    assert!(texts_of(&c, 1).contains(&p::NO_DOOR.to_string()), "{:?}", texts_of(&c, 1));
}

/// Another chat shown, then this one again through History: its row and its key notice are
/// still there, and the notice does not come twice (m2). Deleting the chat
/// takes its rows.
#[test]
fn switching_chats_through_history_keeps_the_rows_and_the_notice() {
    let mut shaped = proposal("staging-api");
    shaped["header_name"] = json!("Authorization-sk-proj-abcdefgh12345678");
    let by = json!({
        "one": [propose(shaped.clone(), 40), propose(proposal("staging-api"), 41), {"text": "a"}],
        "again": [propose(shaped, 42), {"text": "c"}],
        "other": [{"text": "b"}],
    });
    let e = env_claude(json!({"by_text": by, "unique_rids": true}));
    let back = "cmd agent.test.history {\"do\": \"open\", \"agent\": \"claude-code\", \"of\": \"previous\"}\nsettle\n";
    let s = format!(
        "{WIDE}{OPEN_CLAUDE}{}{}settle\n{}{NEW_CHAT}{}wait-for 120000 /agent/conns/0/turns/1/running == false\nsettle\n{}{back}{}{}wait-for 120000 /agent/conns/0/turns/2/running == false\nsettle\n{}{NEW_CHAT}settle\ncmd agent.test.history {{\"do\": \"delete\", \"agent\": \"claude-code\", \"of\": \"previous\"}}\nsettle\n{}",
        submit("one"),
        turn_done(0),
        dump(&e, "a.json"),
        submit("other"),
        dump(&e, "o.json"),
        dump(&e, "b.json"),
        submit("again"),
        dump(&e, "c.json"),
        dump(&e, "d.json")
    );
    ok(&e, &s);
    assert_refused(&e, 40, Refused::HoldsKey);
    let a = state(&e, "a.json");
    assert_eq!((rows(&a).len(), a["vault"]["propose"]["notices"].clone()), (1, json!(1)));
    let o = state(&e, "o.json");
    assert_eq!(rows(&o).len(), 1, "another chat on screen: the row is kept with its chat");
    assert!(o["agent"]["view"]["forge"]["proposals"].as_object().is_some_and(|m| m.is_empty()), "not painted in the other chat");
    let b = state(&e, "b.json");
    assert_eq!(rows(&b)[0]["state"], "waiting", "{:?}", rows(&b));
    assert_eq!(texts_of(&b, 1)[..10].to_vec(), fixture_head("staging-api"), "painted again");
    let c = state(&e, "c.json");
    assert_refused(&e, 42, Refused::HoldsKey);
    assert_eq!(c["vault"]["propose"]["notices"], 1, "the notice once a chat, also after the switch");
    let held = p::with_agent(p::HELD_KEY, ferrum_vault::model::Proposer::ClaudeCode);
    assert_eq!(extras(&c).iter().filter(|x| x.contains(&held)).count(), 1, "{:?}", extras(&c));
    let d = state(&e, "d.json");
    assert!(rows(&d).is_empty(), "a deleted chat's rows go: {:?}", rows(&d));
}

fn assert_refused(e: &agent_env::Env, id: u64, r: Refused) {
    let (v, err) = tool_answer(e, &json!(id)).unwrap_or_else(|| panic!("no tool answer to {id}"));
    assert!(err, "call {id}: {v}");
    assert_eq!((v["error"]["code"].as_str(), v["error"]["message"].as_str()), (Some(r.code()), Some(r.sentence())), "call {id}");
}

/// Add key holds typed text; Review asks first; Cancel: the row still waits (it does not say
/// "Opened" when nothing opened); Replace: it opens.
#[test]
fn a_cancelled_replace_question_leaves_the_row_waiting() {
    let e = claude(json!([[propose(proposal("staging-api"), 41), {"text": "done"}]]));
    let typed = "cmd vault.addKey\nwait-for 5000 /vault/quick != null\nsettle\nclick-at /vault/quick/name/rect\ntext my-own\nsettle\n";
    let cancel = "wait-for 5000 /modal/guarded == true\nadvance 500\nkey enter\nsettle\n";
    let replace = "wait-for 5000 /modal/guarded == true\nadvance 500\nkey left\nkey enter\nsettle\n";
    let s = format!("{}{typed}{}{}{cancel}{}{}{replace}{}", one_turn(&e), click(1, "review"), dump(&e, "m.json"), dump(&e, "b.json"), click(1, "review"), dump(&e, "c.json"));
    ok(&e, &s);
    assert_eq!(state(&e, "m.json")["modal"]["message"], ferrum::vault::quick::REPLACE_TITLE);
    let b = state(&e, "b.json");
    assert_eq!(rows(&b)[0]["state"], "waiting", "Cancel: nothing opened");
    assert_eq!(b["vault"]["quick"]["name"]["value"], "my-own", "the typed form is kept");
    assert!(row_of(&b, 1)["review"].is_array(), "the row's buttons are still there");
    let c = state(&e, "c.json");
    assert_eq!(rows(&c)[0]["state"], "opened");
    assert_eq!(c["vault"]["quick"]["name"]["value"], "staging-api");
}

/// Replace answered while Add key is saving: nothing is replaced, the user is told
/// (`quick::REPLACE_SAVING`), and the row of the proposal not opened still waits.
#[test]
fn replace_while_add_key_saves_says_so_and_opens_nothing() {
    let t0 = json!([propose(proposal("staging-api"), 41), {"text": "a"}]);
    let t1 = json!([propose(proposal("billing-api"), 42), {"text": "b"}]);
    let e = claude(json!([t0, t1]));
    seed_vault(&e.cfg, &[], &[], &[]);
    let s = format!(
        "{WIDE}{}{OPEN_CLAUDE}{SUBMIT}{}settle\n{}wait-for 5000 /vault/quick/focus == \"address\"\nsettle\nclick-at /vault/quick/key/rect\nsettle\ntext {KEY}\nsettle\n{}{}settle\n\
         scroll-at /vault/quick/name/rect -3000\nsettle\nscroll-at /vault/quick/notes/rect 3000\nsettle\nwait-for 5000 /vault/quick/save/enabled == true\n\
         click-at /vault/quick/save/rect\nadvance 500\nclick-at /agent/view/forge/proposals/2/review\nadvance 500\nkey left\nkey enter\n{}settle\nwait-for 15000 /vault/counts/templates == 1\nsettle\n{}",
        unlock_lines(),
        turn_done(0),
        click(1, "review"),
        submit("two"),
        turn_done(1),
        dump(&e, "m.json"),
        dump(&e, "a.json")
    );
    let out = ok(&e, &s);
    let m = state(&e, "m.json");
    assert_eq!((m["vault"]["quick"]["name"]["value"].clone(), m["vault"]["quick"]["saving"].clone()), (json!("staging-api"), json!(true)), "nothing was replaced: {}", m["vault"]["quick"]);
    assert!(m["notifications"].to_string().contains(ferrum::vault::quick::REPLACE_SAVING), "{}", m["notifications"]);
    let a = state(&e, "a.json");
    assert_eq!(rows(&a)[1]["state"], "waiting", "{:?}", rows(&a));
    assert!(!out.contains("zq7canary"));
}

// ------------------------------------------------------------------ no text in the log

/// With the app's log at debug: no text of a proposal, taken or refused, through the tool or
/// the address, is in the app's output or a file Ferrum wrote (m4).
#[test]
fn no_proposal_text_is_in_the_app_log_through_either_door() {
    let mut taken = proposal("zq7canary");
    taken["address"] = json!("https://zq7canary.example.com/zq7canary");
    assert!(ferrum_vault::propose::check(taken.as_object().unwrap()).is_ok(), "the fixture is a proposal Ferrum takes");
    let mut refused = proposal("staging-api");
    refused["notes"] = json!("zq7canary-in-a-note");
    let body = |v: &Value| v.to_string();
    let post = |b: String| json!({"http": {"method": "POST", "path": "/_propose", "headers": [["Content-Type", "application/json"]], "body": b}, "quiet": true});
    let mut taken2 = taken.clone();
    taken2["name"] = json!("zq7canary-two");
    let steps = json!([propose(taken.clone(), 41), propose(refused.clone(), 42), post(body(&taken2)), post(body(&refused)), post("{\"zq7canary\": ".to_string()), {"text": "done"}]);
    let e = claude(json!([steps]));
    let (code, out) = run_with(&e, &one_turn(&e), &[("FERRUM_LOG", "debug")]);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!((a["vault"]["propose"]["taken"].clone(), a["vault"]["propose"]["refused"].clone(), a["vault"]["propose"]["local"].clone()), (json!(2), json!(3), json!(3)), "{}", a["vault"]["propose"]);
    assert!(out.contains("DEBUG") || out.contains("debug") || out.contains("INFO"), "the log ran at debug");
    assert!(!out.contains("zq7canary"), "the app's log holds a proposal's text");
    for dir in [e.cfg.clone(), e.root.join("state")] {
        for f in walk(&dir) {
            let t = std::fs::read(&f).unwrap_or_default();
            assert!(!t.windows(9).any(|w| w == b"zq7canary"), "{} holds a proposal's text", f.display());
        }
    }
}


// ------------------------------------------------------------------ a row partly in view

fn rect4(v: &Value) -> (f64, f64, f64, f64) {
    let a = v.as_array().cloned().unwrap_or_default();
    let n = |i: usize| a.get(i).and_then(Value::as_f64).unwrap_or(f64::NAN);
    (n(0), n(1), n(2), n(3))
}

/// A waiting row scrolled so that its buttons lie under the chat's input: they are clipped away,
/// so they take no click; a click at the input's place reaches the input, never the row.
#[test]
fn a_rows_buttons_under_the_chat_input_take_no_click() {
    let long: String = (0..60).map(|i| format!("line {i} of the answer\n\n")).collect();
    let turns = json!([[{"text": long}], [propose(proposal("staging-api"), 41), {"text": "done"}]]);
    let head = format!("{WIDE}{OPEN_CLAUDE}{SUBMIT}{}settle\n{}{}settle\n", turn_done(0), submit("two"), turn_done(1));
    // where the row's Review and the input are when the row is in view
    let e = claude(turns.clone());
    ok(&e, &format!("{}{}", head, dump(&e, "a.json")));
    let a = state(&e, "a.json");
    let (rx, ry, _, rh) = rect4(&row_of(&a, 1)["review"]);
    let (_, ty, _, th) = rect4(&a["agent"]["view"]["forge"]["composer"]["textRect"]);
    assert!(rx.is_finite() && ty.is_finite(), "{}", a["agent"]["view"]["forge"]);
    // scrolled up so that Review's middle is at the input's middle; then a click there
    let d = ((ty + th / 2.0) - (ry + rh / 2.0)).round();
    assert!(d > 0.0, "the row is above the input: {d}");
    let (x, y) = (rx + 10.0, ty + th / 2.0);
    let e = claude(turns);
    let s = format!("{}scroll 1100 400 -{d}\nsettle\n{}{GUARD}click {x} {y}\nsettle\n{GUARD}settle\n{}", head, dump(&e, "b.json"), dump(&e, "c.json"));
    ok(&e, &s);
    let b = state(&e, "b.json");
    assert_eq!(rect4(&row_of(&b, 1)["rect"]).1.round(), (rect4(&row_of(&a, 1)["rect"]).1 + d).round(), "the row moved down under the input");
    let acts: Vec<String> = b["agent"]["view"]["acts"].as_array().cloned().unwrap_or_default().iter().filter_map(|a| a["act"].as_str().map(str::to_string)).collect();
    assert!(!acts.iter().any(|a| a.starts_with("Proposal")), "a clipped button is an action: {acts:?}");
    assert!(row_of(&b, 1)["review"].is_null(), "a clipped Review is not a button: {}", row_of(&b, 1));
    let c = state(&e, "c.json");
    assert_eq!(rows(&c)[0]["state"], "waiting", "{:?}", rows(&c));
    assert!(c["vault"]["quick"].is_null(), "Add key opened");
    assert_eq!(c["agent"]["view"]["forge"]["composer"]["inputFocused"], true, "the click reached the input");
}

/// The guard starts again when the row moves (a scroll, a window resize) or comes back (the chat
/// switched away through History and back): a click at once does nothing, a click after the
/// guard works.
#[test]
fn the_guard_starts_again_after_a_scroll_a_resize_and_a_chat_switch() {
    let long: String = (0..60).map(|i| format!("line {i} of the answer\n\n")).collect();
    let tall = json!([[{"text": long}], [propose(proposal("staging-api"), 41), {"text": "done"}]]);
    let two = format!("{WIDE}{OPEN_CLAUDE}{SUBMIT}{}settle\n{}{}settle\n", turn_done(0), submit("two"), turn_done(1));
    let one = format!("{WIDE}{OPEN_CLAUDE}{SUBMIT}{}settle\n", turn_done(0));
    let back = "cmd agent.test.history {\"do\": \"open\", \"agent\": \"claude-code\", \"of\": \"previous\"}\nsettle\n";
    let by = json!({"one": [propose(proposal("staging-api"), 41), {"text": "a"}], "other": [{"text": "b"}]});
    let cases: Vec<(&str, agent_env::Env, String, String)> = vec![
        ("a scroll", claude(tall), two, "scroll 1100 400 -40\nsettle\n".to_string()),
        ("a resize", claude(json!([[propose(proposal("staging-api"), 41), {"text": "done"}]])), one, "resize 1300 1000\nsettle\n".to_string()),
        (
            "a chat switch",
            env_claude(json!({"by_text": by, "unique_rids": true})),
            format!("{WIDE}{OPEN_CLAUDE}{}{}settle\n", submit("one"), turn_done(0)),
            format!("{NEW_CHAT}{}wait-for 120000 /agent/conns/0/turns/1/running == false\nsettle\n{back}", submit("other")),
        ),
    ];
    for (what, e, head, change) in cases {
        let s = format!("{head}{GUARD}settle\n{}{change}{}{}{}{}{}", dump(&e, "a.json"), dump(&e, "b.json"), click_now(1, "review"), dump(&e, "c.json"), click(1, "review"), dump(&e, "d.json"));
        ok(&e, &s);
        let (a, b, c, d) = (state(&e, "a.json"), state(&e, "b.json"), state(&e, "c.json"), state(&e, "d.json"));
        assert_eq!(row_of(&a, 1)["ready"], true, "{what}: the guard was over before");
        assert_ne!(row_of(&a, 1)["rect"], json!(null), "{what}");
        assert_eq!(row_of(&b, 1)["ready"], false, "{what}: the guard starts again");
        assert_eq!(rows(&c)[0]["state"], "waiting", "{what}: a click at once does nothing: {:?}", rows(&c));
        assert!(c["vault"]["quick"].is_null(), "{what}");
        assert_eq!(rows(&d)[0]["state"], "opened", "{what}: after the guard the click works");
    }
}

/// The chat's `@` popup open over a waiting row: a click on a popup row that lies over the row's
/// Review picks the file and presses nothing under it (merge of main).
#[test]
fn the_at_popup_over_a_row_takes_the_click() {
    // a long answer first, so the row sits right above the input, where the popup opens
    let long: String = (0..60).map(|i| format!("line {i} of the answer\n\n")).collect();
    let turns = json!([[{"text": long}], [propose(proposal("staging-api"), 41), {"text": "done"}]]);
    let head = format!("{WIDE}{OPEN_CLAUDE}{SUBMIT}{}settle\n{}{}settle\n", turn_done(0), submit("two"), turn_done(1));
    let e = claude(turns.clone());
    for i in 0..12 {
        std::fs::write(e.ws.join(format!("file{i:02}.txt")), "x").unwrap();
    }
    let at = format!("{}{GUARD}click-at /agent/view/forge/composer/textRect\ntext @\nsettle\nwait 300\nsettle\n", head);
    ok(&e, &format!("{at}{}", dump(&e, "b.json")));
    let b = state(&e, "b.json");
    let v = &b["agent"]["view"];
    let (rx, ry, rw, rh) = rect4(&row_of(&b, 1)["review"]);
    let hit = |r: (f64, f64, f64, f64)| r.0 < rx + rw && rx < r.0 + r.2 && r.1 < ry + rh && ry < r.1 + r.3;
    let rows_at: Vec<(f64, f64, f64, f64)> = v["at"]["rows"].as_array().cloned().unwrap_or_default().iter().map(|r| rect4(&r["rect"])).collect();
    let k = rows_at.iter().position(|r| hit(*r)).unwrap_or_else(|| panic!("Review {:?} lies under no row of the popup {}", (rx, ry, rw, rh), v["at"]));
    let r = rows_at[k];
    // a point in both the popup's row and the row's Review
    let (x, y) = ((r.0.max(rx) + (r.0 + r.2).min(rx + rw)) / 2.0, (r.1.max(ry) + (r.1 + r.3).min(ry + rh)) / 2.0);
    let e2 = claude(turns);
    for i in 0..12 {
        std::fs::write(e2.ws.join(format!("file{i:02}.txt")), "x").unwrap();
    }
    let at = format!("{}{GUARD}click-at /agent/view/forge/composer/textRect\ntext @\nsettle\nwait 300\nsettle\n", head);
    ok(&e2, &format!("{at}{}click {x} {y}\nsettle\nwait 400\nsettle\n{}", dump(&e2, "b.json"), dump(&e2, "c.json")));
    assert_eq!(state(&e2, "b.json")["agent"]["view"]["at"]["rows"], v["at"]["rows"], "the popup is where it was");
    let c = state(&e2, "c.json");
    assert_eq!(rows(&c)[0]["state"], "waiting", "the row under the popup was not pressed: {:?}", rows(&c));
    assert!(c["vault"]["quick"].is_null(), "Add key opened");
    assert_eq!(c["agent"]["view"]["at"]["open"], false, "the popup took the click: {}", c["agent"]["view"]["at"]);
    assert!(c["agent"]["view"]["attachments"].to_string().contains("file"), "a file was picked: {}", c["agent"]["view"]);
}

// ------------------------------------------------------------------ the whole story

/// The whole story in one run. Claude Code proposes a key; the
/// row; Review opens Add key; the user points the address at the test's own server (a
/// proposal takes only an ordinary https host, and the fake server is `127.0.0.1`), types the
/// key, Save; in the next turn the agent uses the key: the first card warns where the key goes,
/// Allow Once is pressed with the keyboard after the guard, and the key arrives only at the fake
/// server; the next card has the plain fact. The key is nowhere an agent can read.
#[test]
fn the_whole_story_from_the_proposal_to_the_first_sent_request() {
    use ferrum_vault::fake_http::{FakeServer, Script};
    let srv = FakeServer::start(Script::default()).expect("the fake server");
    let origin = srv.origin();
    let host = origin.trim_start_matches("http://").to_string();
    let fetch = |id: u64| json!({"mcp_call": {"name": "fetch", "arguments": {"connection": "stage-test", "method": "GET", "path": "/runs"}}, "id": id});
    let e = claude(json!([[propose(proposal("stage-test"), 41), {"text": "done"}], [fetch(51), fetch(52), {"text": "done"}]]));
    seed_vault(&e.cfg, &[], &[], &[]);
    let save = "scroll-at /vault/quick/name/rect -3000\nsettle\nscroll-at /vault/quick/notes/rect 3000\nsettle\nwait-for 5000 /vault/quick/save/enabled == true\nclick-at /vault/quick/save/rect\n";
    let s = format!(
        "{WIDE}{}{OPEN_CLAUDE}{SUBMIT}{}settle\n{}{}wait-for 5000 /vault/quick/focus == \"address\"\nsettle\nkey ctrl+a\ntext {origin}/public/v1\nsettle\nclick-at /vault/quick/key/rect\nsettle\ntext {KEY}\nsettle\n{save}wait-for 15000 /vault/counts/templates == 1\nsettle\n{}{}wait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\ncmd agent.showPermission {{\"id\": 1}}\nsettle\n{}{}{GUARD}key right\nkey enter\nwait-for 20000 /agent/cards >= 2\ncmd agent.showPermission {{\"id\": 2}}\nsettle\n{}{}cmd agent.denyPermission {{\"id\": 2}}\n{}settle\n{}",
        unlock_lines(),
        turn_done(0),
        dump(&e, "a.json"),
        click(1, "review"),
        dump(&e, "saved.json"),
        submit("use stage-test to list the runs"),
        painted(&e, "p1.json"),
        dump(&e, "c1.json"),
        painted(&e, "p2.json"),
        dump(&e, "c2.json"),
        turn_done(1),
        dump(&e, "end.json")
    );
    let out = ok(&e, &s);
    // the proposal's row, then the form saved with the typed key and the mark
    assert_eq!(rows(&state(&e, "a.json"))[0]["state"], "waiting");
    let saved = state(&e, "saved.json");
    assert_eq!(rows(&saved)[0]["state"], "opened");
    assert!(saved["notifications"].to_string().contains("Saved. Tell the agent: use stage-test."), "{}", saved["notifications"]);
    // the first card: the warning with the server's host, before anything was sent
    let view_card = |a: &Value, id: u64| a["agent"]["view"]["cards"].as_array().into_iter().flatten().find(|c| c["id"] == id).cloned().unwrap_or(Value::Null);
    let c1 = view_card(&state(&e, "c1.json"), 1);
    let facts1 = c1["facts"].to_string();
    assert!(facts1.contains(&format!("Your key goes to {host}. Proposed by Claude Code on ")) && facts1.contains("Ferrum has not recorded a use of this key yet."), "{c1}");
    let p1 = painted_texts(&e, "p1.json");
    assert!(p1.iter().any(|t| t == "Your key goes to") && p1.contains(&host), "the warning painted with the host whole: {p1:?}");
    // Allow Once: the key arrived at the fake server, exactly once, as proposed
    let got = srv.requests();
    assert_eq!(got.len(), 1, "exactly the request allowed once: {got:?}");
    assert_eq!((got[0].method.as_str(), got[0].target.as_str()), ("GET", "/public/v1/runs"));
    assert_eq!(got[0].header("api-key"), Some(KEY), "the key in the proposed header");
    // the address left the proposal's host, so the proposed version header went with it
    // (`quick::PROPOSED_DROPPED`): only what the user's form held is sent
    let names: Vec<&str> = got[0].headers.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(got[0].header("api-version"), None, "{names:?}");
    // the mark: used once the request was sent
    let tpl: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("vault/connections.json")).unwrap_or_default()).unwrap_or(Value::Null);
    assert_eq!((tpl["templates"][0]["proposed"]["agent"].clone(), tpl["templates"][0]["proposed"]["used"].clone()), (json!("claude-code"), json!(true)), "{}", tpl["templates"][0]["proposed"]);
    let (answer, err) = tool_answer(&e, &json!(51)).unwrap_or_else(|| panic!("no answer to 51"));
    assert!(!err && answer["status"] == 200, "{answer}");
    // the next card: the plain fact, no warning; denied, nothing more sent
    let c2 = view_card(&state(&e, "c2.json"), 2);
    let facts2 = c2["facts"].to_string();
    assert!(facts2.contains("Set up from Claude Code's proposal on ") && !facts2.contains("Your key goes to"), "{c2}");
    assert!(!painted_texts(&e, "p2.json").iter().any(|t| t.contains("Your key goes to") || t.contains("not recorded a use")), "no warning painted");
    let (denied, err) = tool_answer(&e, &json!(52)).unwrap_or_else(|| panic!("no answer to 52"));
    assert!(err, "{denied}");
    assert_eq!(srv.requests().len(), 1);
    // the key is nowhere an agent can read: its log (every answer it got), the app's output, the
    // dumps, the painted texts, and every file Ferrum wrote outside the sealed vault
    for (what, text) in [
        ("the agent's log", std::fs::read_to_string(e.root.join("bin/claude.log")).unwrap_or_default()),
        ("the app's output", out),
        ("the dumps", ["a.json", "saved.json", "c1.json", "c2.json", "end.json"].iter().map(|n| std::fs::read_to_string(e.root.join(n)).unwrap_or_default()).collect::<String>()),
        ("the painted texts", ["p1.json", "p2.json"].iter().map(|n| std::fs::read_to_string(e.root.join(n)).unwrap_or_default()).collect::<String>()),
    ] {
        assert!(!text.contains("zq7canary"), "{what} holds the key");
    }
    for dir in [e.cfg.clone(), e.root.join("state"), e.ws.clone()] {
        for f in walk(&dir) {
            let t = std::fs::read(&f).unwrap_or_default();
            assert!(!t.windows(9).any(|w| w == b"zq7canary"), "{} holds the key", f.display());
        }
    }
}
