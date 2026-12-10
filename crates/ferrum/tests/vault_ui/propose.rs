//! Add key opened from an agent's proposal (plan "Vault: a key proposed
//! by the agent"). No key ever reaches an agent. The form is filled
//! from the checked proposal (name, address, how the key is sent), the user types the key, the
//! Key box is never filled or carried over by a proposal, the first request of the key always
//! shows a card (no reads switch), and the host is shown whole. Every form is opened through a
//! proposal's row in the chat: the fake Claude Code (or Codex) proposes, Ferrum checks it as
//! every proposal, and the row's "Review in Add key…" is clicked where the chat painted it
//! Every typed key holds
//! `zq7canary`.

use crate::vault_env::*;
use ferrum_vault::model::{Auth, Template, quick_template};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The leak oracle.
const CANARY: &str = "zq7canary";
/// A key as typed (key-shaped).
const KEY: &str = "sk-zq7canary-Q2xV9pLmN4tR8sWkY1zB6cH3dF7gJ0aE5";
/// The proposal's origin (an ordinary host) and its address.
const ORIGIN: &str = "https://api.example.com";
const ADDRESS: &str = "https://api.example.com/public/v1";
/// A kind of host: under an ending anyone can get a name under.
const AZURE: &str = "https://exampleapp-stage-web-api.central.cloudapp.azure.com";
const AZURE_HOST: &str = "exampleapp-stage-web-api.central.cloudapp.azure.com";
/// A chat title an agent could have influenced: never painted in the form.
const TITLE_NEEDLE: &str = "zq7title-Use-My-Real-Key-Here";
/// The view shown and its first snapshot, in a window tall enough for the whole form.
const START: &str = "resize 1200 1000\ncmd workbench.view.vault\nwait-for 15000 /vault/loaded == true\n";
/// The form after a proposal was opened (the focus in the Address box) and painted.
const OPENED: &str = "wait-for 5000 /vault/quick/focus == \"address\"\nsettle\n";
/// The Key box focused and a key typed in it.
const TYPE_KEY: &str = "click-at /vault/quick/key/rect\nsettle\n";
/// The modal's guard over and its first button (Replace) chosen.
const REPLACE: &str = "wait-for 5000 /modal/guarded == true\nadvance 500\nkey left\nkey enter\nsettle\n";
/// The modal's default (Cancel) chosen.
const CANCEL: &str = "wait-for 5000 /modal/guarded == true\nadvance 500\nkey enter\nsettle\n";
/// The body scrolled to its end (its lower part painted).
const TO_END: &str = "scroll-at /vault/quick/notes/rect 3000\nsettle\n";
/// The body scrolled to its end (what agents can see was in view), then Save.
const SAVE: &str = "scroll-at /vault/quick/name/rect -3000\nsettle\nscroll-at /vault/quick/notes/rect 3000\nsettle\nwait-for 5000 /vault/quick/save/enabled == true\nclick-at /vault/quick/save/rect\n";

const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");
const FAKE_CODEX: &str = env!("CARGO_BIN_EXE_ferrum-fake-codex");

/// The fake agent `exe` as `name` on the runs' PATH, playing `script`. The script is found
/// through `FAKE_CLAUDE_SCRIPT` / `FAKE_CODEX_SCRIPT` ([`run`]), never through the name the agent
/// was started by (`<argv0>.json` is `claude.exe.json` on Windows).
fn agent_on_path(e: &Env, exe: &str, name: &str, script: Value) {
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(exe, bin.join(name)).unwrap();
    #[cfg(not(unix))]
    std::fs::copy(exe, bin.join(format!("{name}.exe"))).unwrap();
    std::fs::write(script_of(e, name), script.to_string()).unwrap();
}

/// Where the script of fake agent `name` is written: a name of its own, so a run that fell back
/// to `<argv0>.json` would find no script and fail.
fn script_of(e: &Env, name: &str) -> PathBuf {
    e.root.join("bin").join(format!("{name}-script.json"))
}

/// The user settings: the default agent and `more`.
fn agent_settings(e: &Env, agent: &str, more: Value) {
    let mut v = json!({"ferrum.agent.defaultAgent": agent});
    for (k, x) in more.as_object().cloned().unwrap_or_default() {
        v[k] = x;
    }
    settings(e, v);
}

/// A vault with `templates`, and the fake Claude Code proposing `proposals[n - 1]` in its n-th
/// turn (each turn's proposal is row `n`).
fn proposing(templates: &[Template], proposals: &[Value]) -> Env {
    let e = vault_with(templates);
    agent_settings(&e, "claude-code", json!({}));
    let turns: Vec<Value> = proposals.iter().enumerate().map(|(i, p)| json!([{"mcp_call": {"name": "propose_connection", "arguments": p}, "id": 41 + i, "quiet": true}, {"text": "done"}])).collect();
    agent_on_path(&e, FAKE_CLAUDE, "claude", json!({"turns": turns, "unique_rids": true}));
    e
}

/// [`proposing`] of `proposal(origin, name)` for each pair.
fn proposing_at(templates: &[Template], at: &[(&str, &str)]) -> Env {
    let ps: Vec<Value> = at.iter().map(|(o, n)| Value::Object(proposal(o, n))).collect();
    proposing(templates, &ps)
}

/// The fake agents found on the PATH only (no real agent is ever detected).
fn agent_path(e: &Env) -> String {
    if let Ok(p) = std::env::var("FERRUM_TEST_PATH") {
        return p;
    }
    let bin = e.root.join("bin");
    #[cfg(unix)]
    return format!("{}:/usr/bin:/bin", bin.display());
    #[cfg(not(unix))]
    return format!("{};{}\\System32", bin.display(), std::env::var("SystemRoot").unwrap_or_default());
}

/// `vault_env::run` with the fake agents on the PATH.
fn run(e: &Env, script: &str) -> (i32, String) {
    let path = agent_path(e);
    let out = e.root.join("vault-url.txt").to_string_lossy().into_owned();
    let claude = script_of(e, "claude").to_string_lossy().into_owned();
    let codex = script_of(e, "codex").to_string_lossy().into_owned();
    run_with_env(e, script, &[("PATH", &path), ("FAKE_CODEX_VAULT_URL_OUT", &out), ("FAKE_CLAUDE_SCRIPT", &claude), ("FAKE_CODEX_SCRIPT", &codex)])
}

/// The chat opened (once, before the first turn) and the agent detected.
const CHAT: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n";

/// The agent's turn `n` (1, 2, ...): a message sent, the turn over, its row painted.
fn turn(n: u64) -> String {
    let open = if n == 1 { CHAT } else { "" };
    format!("{open}cmd workbench.action.chat.submit {{\"text\": \"p{n}\"}}\nwait-for 120000 /agent/conns/0/turns/{}/running == false\nsettle\n", n - 1)
}

/// A click on button `what` of row `n` where the chat painted it, after its input guard.
fn row_click(n: u64, what: &str) -> String {
    format!("settle\nadvance 500\nclick-at /agent/view/forge/proposals/{n}/{what}\nsettle\n")
}

/// Row `n`'s "Review in Add key…".
fn review(n: u64) -> String {
    row_click(n, "review")
}

/// The agent's turn `n` proposes, and its row's Review is clicked (the form opens, or a question
/// is asked).
fn propose_row(n: u64) -> String {
    format!("{}{}", turn(n), review(n))
}

/// Row 1 of [`proposing`]'s first proposal, and the form opened.
fn propose_default() -> String {
    format!("{}{OPENED}", propose_row(1))
}

fn quick(e: &Env, name: &str) -> Value {
    state(e, name)["vault"]["quick"].clone()
}

/// The painted texts of one paint, in order.
fn painted_texts(e: &Env, name: &str) -> Vec<String> {
    let t = std::fs::read_to_string(e.root.join(name)).unwrap_or_default();
    let items: Vec<Value> = serde_json::from_str(&t).unwrap_or_default();
    items.iter().filter_map(|p| p["text"].as_str().map(str::to_string)).collect()
}

/// The painted text items of one paint, in order.
fn painted_items(e: &Env, name: &str) -> Vec<Value> {
    let t = std::fs::read_to_string(e.root.join(name)).unwrap_or_default();
    let items: Vec<Value> = serde_json::from_str(&t).unwrap_or_default();
    items.into_iter().filter(|p| p["text"].is_string()).collect()
}

fn painted_text(e: &Env, name: &str) -> String {
    painted_texts(e, name).join(" ")
}

fn painted(e: &Env, name: &str) -> String {
    format!("dump-painted {}\n", e.root.join(name).display())
}

fn walk(d: &Path) -> Vec<PathBuf> {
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

/// Nothing the run left (dumps, painted dumps, every file, the app's output) holds the canary;
/// the script, which types it, is the one file left out.
fn no_canary(e: &Env, out: &str) {
    assert!(!out.contains(CANARY), "the app's output holds a typed key");
    for p in walk(&e.root) {
        if p == e.root.join("script.txt") || p.extension().is_some_and(|x| x == "png") {
            continue;
        }
        let bytes = std::fs::read(&p).unwrap_or_default();
        assert!(!bytes.windows(CANARY.len()).any(|w| w == CANARY.as_bytes()), "{} holds a typed key", p.display());
    }
}

/// A vault that exists with these templates (no keys).
fn vault_with(templates: &[Template]) -> Env {
    let e = env();
    seed(&e, templates, &[]);
    e
}

fn key_at(name: &str, base: &str) -> Template {
    quick_template(name, base, Auth::Bearer { token: "token".into() }, true).expect("a quick template")
}

/// The facts of the proposal's block in dump `name`.
fn facts(e: &Env, name: &str) -> Vec<(String, bool)> {
    quick(e, name)["proposal"]["facts"].as_array().cloned().unwrap_or_default().iter().map(|f| (f["text"].as_str().unwrap_or("").to_string(), f["warning"] == true)).collect()
}

/// The saved template `name` of `connections.json`.
fn saved_template(e: &Env, name: &str) -> Value {
    connections_json(e)["templates"].as_array().cloned().unwrap_or_default().into_iter().find(|t| t["name"] == name).unwrap_or(Value::Null)
}

#[test]
fn a_proposal_fills_the_plain_boxes_and_the_key_box_is_empty() {
    let e = proposing_at(&[], &[(ORIGIN, "staging-api")]); // (a real row)
    let s = format!("{START}{}{}{}", propose_default(), dump(&e, "a.json"), painted(&e, "p.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!(q["proposed"], true, "{q}");
    assert_eq!(q["name"]["value"], "staging-api");
    assert_eq!(q["address"]["value"], ADDRESS);
    assert_eq!((q["sent"]["value"].as_str(), q["extra"]["value"].as_str()), (Some("header"), Some("api-key")), "{q}");
    assert_eq!(q["key"]["filled"], false, "the Key box is never filled by a proposal");
    assert_eq!(q["focus"], "address", "the first thing to check");
    assert_eq!(q["headers"][0]["name"], "api-version");
    assert_eq!(q["headers"][0]["value"], "2024-02-01");
    assert!(q["notes"]["value"].as_str().is_some_and(|n| n.starts_with("Example: GET /public/v1/runs")), "{}", q["notes"]);
    assert_eq!(q["proposal"]["untouched"], true);
    assert!(painted_text(&e, "p.json").contains("Proposed by Claude Code"));
}

#[test]
fn a_typed_key_is_never_carried_into_a_proposed_form() {
    // (the proposal is row 1 of a real turn; its Review clicked twice)
    let e = proposing_at(&[], &[(ORIGIN, "staging-api")]);
    let open = "cmd vault.addKey\nwait-for 5000 /vault/quick/focus == \"name\"\nsettle\n";
    let typed = format!("text mine\nkey tab\ntext https://mine.example.org\nkey tab\ntext {KEY}\nsettle\n");
    let p = review(1);
    let s = format!(
        "{START}{}{}{open}{typed}{}{p}settle\n{}{}{CANCEL}{}{}{p}{REPLACE}{OPENED}{}{}",
        unlock(),
        turn(1),
        dump(&e, "typed.json"),
        dump(&e, "asked.json"),
        painted(&e, "asked-painted.json"),
        dump(&e, "cancelled.json"),
        painted(&e, "cancelled-painted.json"),
        dump(&e, "replaced.json"),
        painted(&e, "replaced-painted.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let typed_id = quick(&e, "typed.json")["id"].clone();
    assert_eq!(quick(&e, "typed.json")["key"]["filled"], true);
    // the question, and nothing else until its answer
    let a = state(&e, "asked.json");
    assert_eq!(a["modal"]["message"], "Replace what you typed in Add key?", "{}", a["modal"]);
    assert_eq!(a["modal"]["detail"], "The form holds text you typed. Opening the proposal clears it, the key included.");
    assert_eq!(a["modal"]["buttons"], json!(["Replace", "Cancel"]));
    assert_eq!(a["modal"]["default"], "Cancel");
    assert_eq!(a["vault"]["quick"]["id"], typed_id, "the old form stays while the question is open");
    assert_eq!(a["vault"]["quick"]["proposed"], false);
    // Cancel: the old form as it was
    let c = state(&e, "cancelled.json");
    assert_eq!(c["modal"], Value::Null);
    let q = &c["vault"]["quick"];
    assert_eq!((q["id"].clone(), q["name"]["value"].as_str(), q["key"]["filled"].as_bool(), q["proposed"].as_bool()), (typed_id.clone(), Some("mine"), Some(true), Some(false)), "{q}");
    // Replace: a new form, the old one wiped, its key not carried
    let r = quick(&e, "replaced.json");
    assert_ne!(r["id"], typed_id, "a new form");
    assert_eq!((r["proposed"].as_bool(), r["name"]["value"].as_str(), r["key"]["filled"].as_bool()), (Some(true), Some("staging-api"), Some(false)), "{r}");
    no_canary(&e, &out);
}

#[test]
fn opening_the_same_rows_form_again_keeps_the_typed_key_and_asks_nothing() {
    // (the same row's second click is its "Open again")
    let e = proposing_at(&[], &[(ORIGIN, "staging-api")]);
    let p = propose_row(1);
    let again = row_click(1, "openAgain");
    let s = format!("{START}{p}{OPENED}{TYPE_KEY}text {KEY}\nsettle\n{}{again}settle\n{}", dump(&e, "typed.json"), dump(&e, "again.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let (t, a) = (state(&e, "typed.json"), state(&e, "again.json"));
    assert_eq!(t["vault"]["quick"]["key"]["filled"], true);
    assert_eq!(a["modal"], Value::Null, "no question for the row's own form");
    assert_eq!(a["vault"]["quick"]["id"], t["vault"]["quick"]["id"], "the same form, only shown");
    assert_eq!(a["vault"]["quick"]["key"]["filled"], true, "the typed key stays");
    no_canary(&e, &out);
}

#[test]
fn an_untouched_proposed_form_is_replaced_without_the_question() {
    // (the other row is Claude Code's row 2 of a later turn, was Codex's)
    let e = proposing_at(&[], &[(ORIGIN, "staging-api"), ("https://billing.example.org", "billing")]);
    let s = format!(
        "{START}{}{}{}{OPENED}{}",
        propose_default(),
        dump(&e, "first.json"),
        propose_row(2),
        dump(&e, "second.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let (f, s2) = (state(&e, "first.json"), state(&e, "second.json"));
    assert_eq!(s2["modal"], Value::Null, "an untouched proposed form asks nothing");
    let q = &s2["vault"]["quick"];
    assert_ne!(q["id"], f["vault"]["quick"]["id"]);
    assert_eq!((q["name"]["value"].as_str(), q["proposal"]["row"].as_u64()), (Some("billing"), Some(2)), "{q}");
}

#[test]
fn a_touched_proposed_form_of_another_row_asks_before_it_is_replaced() {
    // the key typed
    // (the other row is Claude Code's row 2 of a later turn, was Codex's)
    let two = || proposing_at(&[], &[(ORIGIN, "staging-api"), ("https://billing.example.org", "billing")]);
    let e = two();
    let other = propose_row(2);
    let s = format!("{START}{}{TYPE_KEY}text {KEY}\nsettle\n{other}settle\n{}{CANCEL}{}", propose_default(), dump(&e, "asked.json"), dump(&e, "kept.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "asked.json")["modal"]["message"], "Replace what you typed in Add key?");
    let k = quick(&e, "kept.json");
    assert_eq!((k["proposal"]["row"].as_u64(), k["key"]["filled"].as_bool()), (Some(1), Some(true)), "Cancel keeps the form: {k}");
    no_canary(&e, &out);
    // a plain box edited (no key)
    let e = two();
    let s = format!("{START}{}click-at /vault/quick/name/rect\nkey end\ntext -two\nsettle\n{other}settle\n{}", propose_default(), dump(&e, "asked.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "asked.json")["modal"]["message"], "Replace what you typed in Add key?", "an edited name is typed text");
    // only the notes edited
    let e = two();
    let s = format!("{START}{}click-at /vault/quick/notes/rect\nkey end\ntext more\nsettle\n{other}settle\n{}", propose_default(), dump(&e, "asked.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "asked.json")["modal"]["message"], "Replace what you typed in Add key?", "edited notes are typed text");
}

#[test]
fn the_banner_names_the_agent_and_never_the_chats_title() {
    // (the form opens from a real row, so the agent is the chat's own:
    // Claude Code and Codex each propose in a run of their own, in a chat titled with the needle
    // (the chat's title an agent could have chosen); a kind Ferrum does not know has no row, so
    // its banner is a unit test of `vault::quick`)
    for (i, agent) in ["claude-code", "codex"].iter().enumerate() {
        let e = vault_with(&[]);
        agent_settings(&e, agent, json!({}));
        let name = format!("staging-api-{i}");
        let open = if *agent == "codex" {
            let body = Value::Object(proposal(ORIGIN, &name)).to_string();
            let post = json!({"http": {"method": "POST", "path": "/_propose", "headers": [["Content-Type", "application/json"]], "body": body}, "quiet": true});
            agent_on_path(&e, FAKE_CODEX, "codex", json!({"turns": [[post, {"text": "done"}]], "log": true, "unique_threads": true}));
            "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/codex == \"ready\"\ncmd workbench.action.chat.submit {\"text\": \"p1\"}\nwait-for 120000 /agent/conns/0/turns/0/running == false\nsettle\n".to_string()
        } else {
            let p = Value::Object(proposal(ORIGIN, &name));
            agent_on_path(&e, FAKE_CLAUDE, "claude", json!({"turns": [[{"mcp_call": {"name": "propose_connection", "arguments": p}, "id": 41, "quiet": true}, {"text": "done"}]], "unique_rids": true}));
            turn(1)
        };
        let title = cmd("agent.test.history", json!({"do": "rename", "agent": agent, "of": "current", "title": TITLE_NEEDLE}));
        let s = format!("{START}{open}{title}settle\n{}{OPENED}cmd workbench.action.chat.close\nsettle\n{}{}", review(1), dump(&e, &format!("q{i}.json")), painted(&e, &format!("p{i}.json")));
        let (code, out) = run(&e, &s);
        assert_eq!(code, 0, "{out}");
        // the chat has that title in this window (its history keeps it)
        let titled = walk(&e.root.join("state")).iter().any(|f| std::fs::read_to_string(f).unwrap_or_default().contains(TITLE_NEEDLE));
        assert!(titled, "the chat's title is in the window");
        let want = ["Proposed by Claude Code", "Proposed by Codex"][i];
        let p = painted_text(&e, &format!("p{i}.json"));
        assert!(p.contains(want), "{want}: {p}");
        assert!(p.contains("The agent wrote the name, the address and how the key is sent. Check the address, then type the key yourself. The agent never sees it."), "{p}");
        // (its first bytes too: a painted line may be cut with an ellipsis)
        assert!(!p.contains(&TITLE_NEEDLE[..8]), "the chat's title is painted");
        let q = quick(&e, &format!("q{i}.json"));
        assert_eq!(q["proposal"]["banner"][0], want);
        assert!(!q.to_string().contains(&TITLE_NEEDLE[..8]), "the chat's title is in the form's dump");
    }
}

#[test]
fn the_host_is_on_a_line_of_its_own_whole_at_every_width() {
    // (also a wide host in a proportional editor font, and every
    // row inside its clip)
    const WIDE: &str = "https://wwwmmmwwwmmm-wwwmmmwww.mmwwmm.example.com";
    const WIDE_HOST: &str = "wwwmmmwwwmmm-wwwmmmwww.mmwwmm.example.com";
    let cases = [(AZURE, AZURE_HOST, None), (WIDE, WIDE_HOST, Some("sans-serif"))];
    for (origin, host, font) in cases {
    for (w, h) in [(420, 900), (700, 900), (1400, 900)] {
        // (the row clicked in a window wide enough for the chat, which is
        // then hidden, so the side bar is as wide as before; then the width under test)
        let e = proposing_at(&[], &[(origin, "staging-api")]);
        if let Some(f) = font {
            agent_settings(&e, "claude-code", json!({"editor.fontFamily": f}));
        }
        let s = format!("{START}{}{OPENED}cmd workbench.action.chat.close\nsettle\nresize {w} {h}\nsettle\n{}{}", propose_row(1), dump(&e, "a.json"), painted(&e, "p.json"));
        let (code, out) = run(&e, &s);
        assert_eq!(code, 0, "{out}");
        let texts = painted_texts(&e, "p.json");
        let at = texts.iter().position(|t| t == "Your key will be sent to").unwrap_or_else(|| panic!("{w}: no address block: {texts:?}"));
        let end = texts.iter().skip(at).position(|t| t.starts_with("over https")).map(|i| at + i).unwrap_or_else(|| panic!("{w}: {texts:?}"));
        let rows = &texts[at + 1..end];
        assert!(!rows.is_empty(), "{w}: the host has a line");
        assert_eq!(rows.concat(), host, "{w}: every byte of the host, in order: {rows:?}");
        // each row is painted whole inside its clip (no character hidden by it)
        let items = painted_items(&e, "p.json");
        let first = items.iter().position(|i| i["text"] == "Your key will be sent to").unwrap_or(0);
        for it in items.iter().skip(first + 1).take(rows.len()) {
            let (x, width) = (it["x"].as_f64().unwrap_or(0.0), it["width"].as_f64().unwrap_or(f64::MAX));
            let clip = &it["clip"];
            let right = clip[0].as_f64().unwrap_or(0.0) + clip[2].as_f64().unwrap_or(0.0);
            assert!(x + width <= right + 0.5, "{w} {font:?}: the row {} runs past its clip ({x} + {width} > {right})", it["text"]);
        }
        assert!(rows.iter().all(|r| !r.contains('\u{2026}')), "{w}: no cut mark: {rows:?}");
        if w > 420 {
            assert_eq!(texts[end], "over https, under /public/v1", "{w}");
        }
        if w == 420 && font.is_none() {
            let st = state(&e, "a.json");
            assert!(rows.len() > 1, "the narrowest side bar wraps the host: {rows:?} ({})", st["rects"]);
        }
        assert_eq!(quick(&e, "a.json")["proposal"]["host"], host);
    }
    }
}

#[test]
fn a_proposed_form_has_no_reads_switch() {
    let e = proposing_at(&[], &[(ORIGIN, "staging-api")]); // (a real row)
    let mut s = format!("{START}{}{TO_END}{}{}", propose_default(), dump(&e, "a.json"), painted(&e, "p.json"));
    for i in 0..14 {
        s += &format!("key tab\nsettle\n{}", dump(&e, &format!("t{i}.json")));
    }
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!(q["reads"]["rect"], Value::Null, "no hit for a switch: {}", q["reads"]);
    assert_eq!(q["reads"]["switch"], false);
    assert_eq!(q["reads"]["label"], "Reads ask first");
    assert_eq!(q["reads"]["hint"], "The first request shows you a card with the real address. You can allow reads there.");
    let p = painted_text(&e, "p.json");
    assert!(p.contains("Reads ask first") && p.contains("The first request shows you a card with the real address."), "{p}");
    assert!(!p.contains("Reads without asking"), "{p}");
    let stops: Vec<String> = (0..14).map(|i| quick(&e, &format!("t{i}.json"))["focus"].as_str().unwrap_or("").to_string()).collect();
    assert!(stops.contains(&"save".to_string()) && stops.contains(&"cancel".to_string()), "Tab went round: {stops:?}");
    assert!(!stops.contains(&"reads".to_string()), "a Tab stop for reads: {stops:?}");
}

#[test]
fn the_saved_template_always_asks_before_reads() {
    let e = proposing_at(&[], &[(ORIGIN, "staging-api")]); // (a real row)
    // Add key open first, its reads flag on (the default), untouched: replaced without a question
    let open = "cmd vault.addKey\nwait-for 5000 /vault/quick/focus == \"name\"\nsettle\n";
    let s = format!("{START}{}{open}{}{}{TYPE_KEY}text {KEY}\nsettle\n{SAVE}wait-for 15000 /vault/counts/templates == 1\nsettle\n", unlock(), dump(&e, "plain.json"), propose_default());
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(quick(&e, "plain.json")["reads"]["on"], true, "the form's flag was on");
    let t = saved_template(&e, "staging-api");
    assert_eq!(t["environments"][0]["reads"], "ask", "{t}");
    no_canary(&e, &out);
}

#[test]
fn a_shared_ending_is_said_for_a_provider_host() {
    let e = proposing_at(&[], &[(AZURE, "staging-api")]); // (a real row)
    let s = format!("{START}{}{OPENED}{}{}", propose_row(1), dump(&e, "a.json"), painted(&e, "p.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let f = facts(&e, "a.json");
    assert_eq!(f.first(), Some(&("Anyone can create an address ending in cloudapp.azure.com.".to_string(), true)), "{f:?}");
    assert_eq!(f.get(1), Some(&("None of your keys is sent to this host yet.".to_string(), false)), "{f:?}");
    let p = painted_text(&e, "p.json");
    assert!(p.contains("Anyone can create an address ending in cloudapp.azure.com.") && p.contains("Read the host from its end: the last parts say who owns it."), "{p}");
}

#[test]
fn the_same_host_a_close_host_the_same_ending_and_a_new_host_each_say_so_in_that_order() {
    let same = || [key_at("zeta", "https://api.example.com"), key_at("alpha", "https://api.example.com/v2")];
    let close = key_at("billing", "https://api-example.com");
    let ending = key_at("mail", "https://mail.example.com");
    let cases: Vec<(Vec<Template>, (&str, bool))> = vec![
        ([same().to_vec(), vec![close.clone(), ending.clone()]].concat(), ("Your key alpha is sent to this host too.", false)),
        (vec![close.clone(), ending.clone()], ("This host looks like api-example.com, where your key billing is sent, but it is not the same host.", true)),
        (vec![ending.clone()], ("Your key mail is sent to another host with the same ending: mail.example.com.", false)),
        (vec![], ("None of your keys is sent to this host yet.", false)),
    ];
    for (templates, (want, warn)) in cases {
        let e = proposing_at(&templates, &[(ORIGIN, "staging-api")]); // (a real row)
        let s = format!("{START}{}{}{}", propose_default(), dump(&e, "a.json"), painted(&e, "p.json"));
        let (code, out) = run(&e, &s);
        assert_eq!(code, 0, "{out}");
        let f = facts(&e, "a.json");
        assert_eq!(f, vec![(want.to_string(), warn)], "{want}");
        assert!(painted_text(&e, "p.json").contains(want), "{want}");
    }
}

#[test]
fn a_name_close_to_an_existing_keys_with_another_host_says_so() {
    let e = proposing_at(&[key_at("staging-api", "https://other.example.org")], &[(ORIGIN, "staging-ap")]); // (a real row)
    let s = format!("{START}{}{OPENED}{}{}", propose_row(1), dump(&e, "a.json"), painted(&e, "p.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let f = facts(&e, "a.json");
    let want = "The name looks like your key staging-api, which is sent to other.example.org.";
    assert!(f.contains(&(want.to_string(), false)), "{f:?}");
    assert!(painted_text(&e, "p.json").contains(want));
    // a close name of a key at this very host: that host's fact only
    let e = proposing_at(&[key_at("staging-api", ORIGIN)], &[(ORIGIN, "staging-ap")]); // (a real row)
    let s = format!("{START}{}{OPENED}{}", propose_row(1), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(facts(&e, "a.json"), vec![("Your key staging-api is sent to this host too.".to_string(), false)]);
}

#[test]
fn an_existing_name_is_refused_and_no_stored_key_changes() {
    let e = proposing_at(&[], &[(ORIGIN, "staging-api")]); // (a real row)
    let t = key_at("staging-api", "https://other.example.org");
    seed(&e, &[t], &[("staging-api/default", &[("token", "sk-original-Q2xV9pLmN4tR8sWkY1zB6cH3dF7gJ0aE5")])]);
    let before = std::fs::read(vault_dir(&e).join("connections.json")).unwrap();
    let ids = vault_ids(&e);
    let s = format!(
        "{START}{}{}{TYPE_KEY}text {KEY}\nsettle\nscroll-at /vault/quick/notes/rect 3000\nsettle\nclick-at /vault/quick/save/rect\nwait 300\nsettle\n{}{}",
        unlock(),
        propose_default(),
        dump(&e, "a.json"),
        painted(&e, "p.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!(q["name"]["error"], "A connection named staging-api already exists.", "{q}");
    assert_eq!(q["proposal"]["name_hint"], "Choose another name. A proposal cannot change a key you have.");
    assert_eq!(q["save"]["enabled"], false);
    assert!(painted_text(&e, "p.json").contains("Choose another name. A proposal cannot change a key you have."));
    assert_eq!(std::fs::read(vault_dir(&e).join("connections.json")).unwrap(), before, "connections.json unchanged");
    assert_eq!(vault_ids(&e), ids, "the vault unchanged");
    no_canary(&e, &out);
}

#[test]
fn a_proposed_form_has_no_test_request_and_its_button_says_save() {
    let e = proposing_at(&[], &[(ORIGIN, "staging-api")]); // (a real row)
    let s = format!("{START}{}{}{}{TYPE_KEY}text {KEY}\nsettle\n{SAVE}wait-for 15000 /vault/counts/templates == 1\nsettle\n", unlock(), propose_default(), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!(q["test"], Value::Null, "no test request from the example: {q}");
    assert_eq!(q["save"]["label"], "Save");
    assert!(!q["agents_see"].as_str().unwrap_or("").contains("test request"), "{}", q["agents_see"]);
    let t = saved_template(&e, "staging-api");
    assert!(t["test"].is_null(), "no test request saved: {t}");
    no_canary(&e, &out);
}

#[test]
fn the_saved_template_has_the_mark_unused_and_holds_only_what_was_in_view() {
    let e = proposing_at(&[], &[(ORIGIN, "staging-api")]); // (a real row)
    let before = ferrum_vault::today_utc();
    let s = format!(
        "{START}{}{}{}{TYPE_KEY}text {KEY}\nsettle\n{TO_END}click-at /vault/quick/headers/0/remove\nsettle\n{}{SAVE}wait-for 15000 /vault/counts/templates == 1\nsettle\n",
        unlock(),
        propose_default(),
        dump(&e, "a.json"),
        dump(&e, "removed.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let notes = quick(&e, "a.json")["notes"]["value"].as_str().unwrap_or("").to_string();
    assert_eq!(quick(&e, "removed.json")["headers"], json!([]), "the header was removed");
    let t = saved_template(&e, "staging-api");
    // (the day before or after the run, so midnight UTC cannot flake it)
    let on = t["proposed"]["on"].as_str().unwrap_or("").to_string();
    assert!(on == before || on == ferrum_vault::today_utc(), "{t}");
    assert_eq!(t["proposed"], json!({"agent": "claude-code", "on": on, "used": false}), "{t}");
    assert_eq!(t["base_url"], ADDRESS);
    assert_eq!((t["auth"]["scheme"].as_str(), t["auth"]["header"].as_str()), (Some("header"), Some("api-key")), "{t}");
    assert!(t["fixed_headers"].as_object().is_none_or(|h| h.is_empty()), "a removed header is not saved: {t}");
    assert_eq!(t["notes"], notes.as_str(), "the notes as they were in view");
    assert_eq!(t["description"].as_str().unwrap_or(""), "", "nothing else of the proposal");
    no_canary(&e, &out);
}

#[test]
fn the_block_follows_the_address_box_as_the_user_edits_it() {
    let e = proposing_at(&[], &[(ORIGIN, "staging-api")]); // (a real row)
    let edit = |a: &str| format!("click-at /vault/quick/address/rect\nkey ctrl+a\ntext {a}\nsettle\n");
    let s = format!(
        "{START}{}{}{}{}{}{}{}",
        propose_default(),
        dump(&e, "a.json"),
        edit("https://other.example.org:8443/v2"),
        dump(&e, "b.json"),
        painted(&e, "b-painted.json"),
        edit("http://plain.example.org"),
        dump(&e, "c.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = quick(&e, "a.json");
    assert_eq!(a["proposal"]["host"], "api.example.com");
    assert_eq!(a["proposal"]["lines"][2], "over https, under /public/v1", "{}", a["proposal"]);
    let b = quick(&e, "b.json");
    assert_eq!(b["proposal"]["host"], "other.example.org", "{}", b["proposal"]);
    assert_eq!(b["proposal"]["lines"][2], "over https, port 8443, under /v2");
    let p = painted_texts(&e, "b-painted.json");
    assert!(p.iter().any(|t| t == "other.example.org") && !p.iter().any(|t| t == "api.example.com"), "{p:?}");
    let c = quick(&e, "c.json");
    assert_eq!(c["proposal"]["host"], Value::Null, "a refused address shows no host: {}", c["proposal"]);
    assert_eq!(c["proposal"]["facts"], json!([]));
    let said = c["proposal"]["lines"][1].as_str().unwrap_or("").to_string();
    assert!(!said.is_empty() && said != "Read the host from its end: the last parts say who owns it.", "the rule's sentence: {}", c["proposal"]);
}

#[test]
fn the_fixed_headers_and_the_example_are_listed_under_agents_can_see_these_with_remove() {
    let e = proposing_at(&[], &[(ORIGIN, "staging-api")]); // (a real row)
    let s = format!("{START}{}{TO_END}{}{}", propose_default(), dump(&e, "a.json"), painted(&e, "p.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!(q["headers_hint"], "Sent with every request. Agents can see these.");
    assert!(q["headers"][0]["remove"].is_array(), "Remove for the header: {}", q["headers"]);
    assert!(q["notes"]["value"].as_str().is_some_and(|n| n.starts_with("Example: GET ")), "{}", q["notes"]);
    let seen = q["agents_see"].as_str().unwrap_or("");
    assert!(seen.contains("the notes") && seen.contains("1 header"), "{seen}");
    let p = painted_text(&e, "p.json");
    assert!(p.contains("api-version: 2024-02-01") && p.contains("Remove") && p.contains("Agents can see these."), "{p}");
}

#[test]
fn after_save_the_view_says_to_tell_the_agent() {
    let e = proposing_at(&[], &[(ORIGIN, "staging-api")]); // (a real row)
    let s = format!("{START}{}{}{TYPE_KEY}text {KEY}\nsettle\n{SAVE}wait-for 15000 /vault/counts/templates == 1\nsettle\n{}", unlock(), propose_default(), dump(&e, "saved.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "saved.json");
    assert_eq!(st["vault"]["quick"], Value::Null, "the form closed");
    let n = st["notifications"].to_string();
    assert!(n.contains("Saved. Tell the agent: use staging-api."), "{n}");
    assert!(!n.contains("In a new chat, say"), "{n}");
    no_canary(&e, &out);
}

#[test]
fn the_typed_key_of_a_proposed_form_is_in_no_dump_and_no_painted_frame() {
    let e = proposing_at(&[], &[(ORIGIN, "staging-api")]); // (a real row)
    let mut s = format!("{START}{}{}{}{}", unlock(), propose_default(), dump(&e, "0.json"), painted(&e, "0p.json"));
    s += &format!("{TYPE_KEY}text {KEY}\nsettle\n{}{}", dump(&e, "1.json"), painted(&e, "1p.json"));
    // the Key box left and the form walked: every stop painted
    s += &format!("key tab\nkey tab\nsettle\n{}{}", dump(&e, "2.json"), painted(&e, "2p.json"));
    s += &format!("{SAVE}settle\n{}{}", dump(&e, "3.json"), painted(&e, "3p.json"));
    s += &format!("wait-for 15000 /vault/counts/templates == 1\nsettle\n{}{}", dump(&e, "4.json"), painted(&e, "4p.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(quick(&e, "1.json")["key"]["filled"], true);
    assert_eq!(state(&e, "4.json")["vault"]["quick"], Value::Null, "saved");
    no_canary(&e, &out);
}

/// A proposal with its own members (the fixture's name and address). (the
/// members of a real turn's proposal: was the script line of the test-only command)
fn members(members: Value) -> Value {
    let mut p = json!({"name": "staging-api", "address": ADDRESS});
    for (k, v) in members.as_object().cloned().unwrap_or_default() {
        p[k] = v;
    }
    p
}

#[test]
fn a_header_prefix_word_is_shown_and_saved() {
    let e = proposing(&[], &[members(json!({"sent_as": "header", "header_name": "Authorization", "prefix": "Token"}))]);
    let p = propose_row(1);
    let s = format!("{START}{}{p}{OPENED}{}{}{TYPE_KEY}text {KEY}\nsettle\n{SAVE}wait-for 15000 /vault/counts/templates == 1\nsettle\n", unlock(), dump(&e, "a.json"), painted(&e, "p.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "a.json");
    assert_eq!((q["extra"]["value"].as_str(), q["prefix"].as_str()), (Some("Authorization"), Some("Sent after the word Token")), "{q}");
    assert!(painted_text(&e, "p.json").contains("Sent after the word Token"));
    let t = saved_template(&e, "staging-api");
    assert_eq!((t["auth"]["header"].as_str(), t["auth"]["prefix"].as_str()), (Some("Authorization"), Some("Token ")), "{t}");
    no_canary(&e, &out);
}

#[test]
fn basic_basic_user_and_query_proposals_fill_their_boxes() {
    let e = proposing(&[], &[members(json!({"sent_as": "basic", "user_name": "svc-reader"})), members(json!({"sent_as": "basic_user"})), members(json!({"sent_as": "query", "parameter_name": "api_key"}))]);
    let s = format!(
        "{START}{}{OPENED}{}{}{OPENED}{}{}{OPENED}{}",
        propose_row(1),
        dump(&e, "basic.json"),
        propose_row(2),
        dump(&e, "user.json"),
        propose_row(3),
        dump(&e, "query.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let b = quick(&e, "basic.json");
    assert_eq!((b["sent"]["value"].as_str(), b["extra"]["label"].as_str(), b["extra"]["value"].as_str()), (Some("basic"), Some("User name"), Some("svc-reader")), "{b}");
    let u = quick(&e, "user.json");
    assert_eq!((u["sent"]["value"].as_str(), u["extra"].is_null()), (Some("basic-user"), true), "{u}");
    let q = quick(&e, "query.json");
    assert_eq!((q["sent"]["value"].as_str(), q["extra"]["value"].as_str()), (Some("query"), Some("api_key")), "{q}");
    for d in [&b, &u, &q] {
        assert_eq!(d["key"]["filled"], false);
        assert_eq!(d["prefix"], Value::Null);
    }
}

#[test]
fn advanced_from_a_proposed_form_asks_before_reads_keeps_the_mark_and_has_no_test() {
    let e = proposing_at(&[], &[(ORIGIN, "staging-api")]); // (a real row)
    let s = format!(
        "{START}{}{}{TO_END}click-at /vault/quick/advanced/rect\nwait-for 5000 /vault/form != null\nsettle\n{}cmd vault.form.save\nwait-for 15000 /vault/counts/templates == 1\nsettle\n",
        unlock(),
        propose_default(),
        dump(&e, "advanced.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "advanced.json")["vault"]["quick"], Value::Null, "the template form replaced Add key");
    let t = saved_template(&e, "staging-api");
    assert_eq!(t["environments"][0]["reads"], "ask", "{t}");
    assert_eq!((t["proposed"]["agent"].as_str(), t["proposed"]["used"].as_bool()), (Some("claude-code"), Some(false)), "the mark: {t}");
    assert!(t["test"].is_null(), "no test request: {t}");
    // a pasted GET in the proposed form gave a test request: Advanced... still carries none
    let e = proposing_at(&[], &[(ORIGIN, "staging-api")]); // (a real row)
    let s = format!(
        "{START}{}{}{TO_END}click-at /vault/quick/notes/rect\nkey ctrl+a\ntext curl https://api.example.com/v1/items -H \"Authorization: Bearer {KEY}\"\nsettle\n{}{TO_END}click-at /vault/quick/advanced/rect\nwait-for 5000 /vault/form != null\nsettle\ncmd vault.form.save\nwait-for 15000 /vault/counts/templates == 1\nsettle\n",
        unlock(),
        propose_default(),
        dump(&e, "pasted.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let q = quick(&e, "pasted.json");
    assert!(q["test"].is_object() && q["proposed"] == true, "the paste gave a test request: {q}");
    let t = connections_json(&e)["templates"][0].clone();
    assert!(t["test"].is_null(), "no test request: {t}");
    assert_eq!(t["environments"][0]["reads"], "ask", "{t}");
    no_canary(&e, &out);
}

#[test]
fn a_template_form_with_changes_asks_before_a_proposal_replaces_it() {
    // (the row's turn first, then the template form, then its Review)
    let e = proposing_at(&[], &[(ORIGIN, "staging-api")]);
    let s = format!(
        "{START}{}cmd vault.addTemplate\nwait-for 5000 /vault/form != null\n{}settle\n{}settle\n{}",
        turn(1),
        cmd("vault.form.set", json!({"field": "name", "value": "orders"})),
        review(1),
        dump(&e, "asked.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "asked.json");
    assert_eq!(a["modal"]["message"], "Replace what you typed in Add key?", "{}", a["modal"]);
    assert_eq!(a["vault"]["quick"], Value::Null, "nothing opened before the answer");
}

#[test]
fn a_port_other_than_443_is_said_in_the_warning_colour() {
    // (the painted dump does not carry a text's colour: the form's dump says which lines warn)
    let e = proposing_at(&[], &[("https://api.example.com:8443", "staging-api")]); // (a real row)
    let s = format!("{START}{}{OPENED}{}{}", propose_row(1), dump(&e, "a.json"), painted(&e, "p.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let p = quick(&e, "a.json")["proposal"].clone();
    assert_eq!(p["over"], json!({"text": "over https, port 8443, under /public/v1", "warning": true}), "{p}");
    assert!(painted_text(&e, "p.json").contains("over https, port 8443"));
    let e = proposing_at(&[], &[(ORIGIN, "staging-api")]); // (a real row)
    let s = format!("{START}{}{}", propose_default(), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(quick(&e, "a.json")["proposal"]["over"]["warning"], false, "443: no warning");
}

#[test]
fn moving_the_address_to_another_host_drops_the_proposed_headers() {
    let e = proposing_at(&[], &[(ORIGIN, "staging-api")]); // (a real row)
    let edit = |a: &str| format!("click-at /vault/quick/address/rect\nkey ctrl+a\ntext {a}\nsettle\n");
    let s = format!(
        "{START}{}{}{}{}{}",
        propose_default(),
        edit("https://api.example.com/public/v2"),
        dump(&e, "same.json"),
        edit("https://other.example.org/public/v1"),
        dump(&e, "other.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(quick(&e, "same.json")["headers"][0]["name"], "api-version", "the same host keeps them");
    let o = quick(&e, "other.json");
    assert_eq!(o["headers"], json!([]), "{o}");
    assert_eq!(o["address"]["line"], "The host changed, so the proposed headers were dropped.");
}
