//! The agent mark on every chat row, the chat header and the agent choice
//! the History tab and Agent Mode's nav give each chat
//! its agent's mark, label and tooltip; a stored agent name is revealed, never raw; the marks are
//! painted inside their rows (14 px, scaled with the zoom) and only the two built-in agents paint an
//! image (their logos).
//!
//! The fixture index holds one Claude Code, one Codex, one custom ACP ("Zeta") and two terminal
//! chats (the second of an agent that is no longer in the settings). The terminal agent is the fake
//! (`ferrum-fake-term-agent`) and is never started; nothing here runs a real agent.
#![cfg(unix)]

#[allow(clippy::duplicate_mod)]
#[path = "agent_env/mod.rs"]
mod agent_env;
#[allow(clippy::duplicate_mod)]
mod term_env;

use serde_json::{Value, json};
use term_env::*;

const CLAUDE_CHAT: &str = "c1111111-1111-4111-8111-111111111111";
const CODEX_CHAT: &str = "c2222222-2222-4222-8222-222222222222";
const ZETA_CHAT: &str = "c3333333-3333-4333-8333-333333333333";
const TERM_CHAT: &str = "t-00000000000000a1";
const GONE_CHAT: &str = "t-00000000000000a2";

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64
}

fn entry(folder: &str, agent: &str, name: Option<&str>, id: &str, title: &str, age_s: i64) -> Value {
    let t = now_ms() - age_s * 1000;
    let mut v = json!({"folder": folder, "agent": agent, "id": id, "title": title, "created": t, "updated": t, "messages": 2});
    if let Some(n) = name {
        v["agentName"] = json!(n);
    }
    v
}

/// A world whose one terminal agent is "Gemini CLI" (`gem`), with `icon` when given, and the
/// fixture index (`gone_name`: the stored name of the chat of the removed agent).
fn world(icon: Option<&str>, gone_name: &str, extra: Value) -> Env {
    let e = env_with(Value::Null, extra);
    let mut agent = fake_agent(&e.fake_script);
    agent["id"] = json!("gem");
    agent["name"] = json!("Gemini CLI");
    if let Some(i) = icon {
        agent["icon"] = json!(i);
    }
    let mut settings: Value = serde_json::from_str(&std::fs::read_to_string(&e.user).unwrap()).unwrap();
    settings["ferrum.agent.terminalAgents"] = json!([agent]);
    std::fs::write(&e.user, settings.to_string()).unwrap();
    let ws = e.ws.to_string_lossy().into_owned();
    let entries = json!([
        entry(&ws, "claude-code", None, CLAUDE_CHAT, "Fix the parser", 60),
        entry(&ws, "codex", None, CODEX_CHAT, "Write the docs", 120),
        entry(&ws, "zeta", Some("Zeta"), ZETA_CHAT, "Zeta work", 180),
        entry(&ws, "term:gem", Some("Gemini CLI"), TERM_CHAT, "Gem chat", 240),
        entry(&ws, "term:gone", Some(gone_name), GONE_CHAT, "Old chat", 300),
    ]);
    std::fs::write(e.state.join("chat-history.json"), json!({"version": 1, "entries": entries, "hidden": [], "cleared": {}, "open": {}}).to_string()).unwrap();
    e
}

fn plain() -> Env {
    world(None, "Old Tool", json!({}))
}

/// The History tab, listing the five fixture chats.
const HISTORY: &str = "cmd workbench.action.chat.open\nsettle\nclick-at /chat/header/tabs/2/rect\nwait-for 20000 /chat/historyTab/totalRows == 5\nsettle\n";

/// Agent Mode's nav, listing the five fixture chats.
const NAV: &str = "settle\nwait-for 20000 /agentMode/nav/totalRows == 5\nsettle\n";

fn history_rows(st: &Value) -> Vec<Value> {
    st["chat"]["historyTab"]["rows"].as_array().expect("/chat/historyTab/rows").clone()
}

fn nav_rows(st: &Value) -> Vec<Value> {
    st["agentMode"]["nav"]["sections"].as_array().expect("sections").iter().flat_map(|s| s["rows"].as_array().cloned().unwrap_or_default()).collect()
}

fn of_agent<'a>(rows: &'a [Value], agent: &str) -> &'a Value {
    rows.iter().find(|r| r["agent"] == agent).unwrap_or_else(|| panic!("no row of {agent}: {rows:?}"))
}

/// (kind, shape, fallback, glyph, name) of a dumped mark.
fn parts(mark: &Value) -> (String, String, bool, String, String) {
    let s = |k: &str| mark[k].as_str().unwrap_or_else(|| panic!("mark.{k}: {mark}")).to_string();
    (s("kind"), s("shape"), mark["fallback"].as_bool().expect("mark.fallback"), s("glyph"), s("name"))
}

fn rect(v: &Value) -> [f64; 4] {
    let a = v.as_array().unwrap_or_else(|| panic!("a rect: {v}"));
    [a[0].as_f64().unwrap(), a[1].as_f64().unwrap(), a[2].as_f64().unwrap(), a[3].as_f64().unwrap()]
}

/// Is `inner` inside `outer` (to a hundredth of a pixel)?
fn inside(inner: [f64; 4], outer: [f64; 4]) -> bool {
    let e = 0.01;
    inner[0] >= outer[0] - e && inner[1] >= outer[1] - e && inner[0] + inner[2] <= outer[0] + outer[2] + e && inner[1] + inner[3] <= outer[1] + outer[3] + e
}

/// What every list says of its five rows, by agent.
fn assert_five_marks(rows: &[Value], glyph_of_term: &str) {
    assert_eq!(rows.len(), 5, "{rows:?}");
    let s = |a: &str, b: &str, c: bool, d: &str, f: &str| (a.to_string(), b.to_string(), c, d.to_string(), f.to_string());
    // Claude Code and Codex: their logos (the drawn marks are the fallback, shown with the setting off)
    assert_eq!(parts(&of_agent(rows, "claude-code")["mark"]), s("claudeCode", "logo", false, "C", "Claude Code"));
    assert_eq!(parts(&of_agent(rows, "codex")["mark"]), s("codex", "logo", false, "X", "Codex"));
    // a custom ACP agent: a circle with the first letter of its stored name
    assert_eq!(parts(&of_agent(rows, "zeta")["mark"]), s("acp", "circle", false, "Z", "Zeta"));
    // terminal agents: the window with the chevron, `_` or the icon
    assert_eq!(parts(&of_agent(rows, "term:gem")["mark"]), s("terminal", "terminalWindow", false, glyph_of_term, "Gemini CLI"));
    assert_eq!(parts(&of_agent(rows, "term:gone")["mark"]), s("terminal", "terminalWindow", false, "_", "Old Tool"));
}

#[test]
fn every_history_row_has_its_agents_mark() {
    let e = plain();
    let st = run(&e, HISTORY);
    let rows = history_rows(&st);
    assert_five_marks(&rows, "_");
    // each mark's rect is a 14 px square at the left of its row
    for r in &rows {
        let m = rect(&r["mark"]["rect"]);
        assert_eq!((m[2], m[3]), (14.0, 14.0), "{r}");
        assert!(inside(m, rect(&r["rect"])), "{r}");
    }
    no_canary(&st);
}

#[test]
fn every_nav_row_has_its_agents_mark() {
    let e = plain();
    let st = run_agent_mode(&e, NAV);
    let rows = nav_rows(&st);
    assert_five_marks(&rows, "_");
    for r in &rows {
        let m = rect(&r["mark"]["rect"]);
        assert_eq!((m[2], m[3]), (14.0, 14.0), "{r}");
        assert!(inside(m, rect(&r["rect"])), "{r}");
    }
    no_canary(&st);
}

#[test]
fn a_terminal_agents_icon_letter_is_its_glyph() {
    let e = world(Some("G"), "Old Tool", json!({}));
    let st = run(&e, HISTORY);
    assert_five_marks(&history_rows(&st), "G");
    let st = run_agent_mode(&e, NAV);
    assert_five_marks(&nav_rows(&st), "G");
    // an icon of C or X is never shown (the settings refuse it; the mark would borrow a built-in's letter)
    for bad in ["C", "x"] {
        let e = world(Some(bad), "Old Tool", json!({}));
        let st = run(&e, HISTORY);
        let g = parts(&of_agent(&history_rows(&st), "term:gem")["mark"]).3;
        assert!(g != "C" && g != "X" && g != "c" && g != "x", "{bad}: {g}");
    }
}

#[test]
fn a_removed_agents_chat_keeps_its_name_in_the_mark() {
    let e = plain();
    let st = run(&e, HISTORY);
    let row = of_agent(&history_rows(&st), "term:gone").clone();
    assert_eq!(row["mark"]["name"], "Old Tool");
    assert!(row["label"].as_str().unwrap().contains("Old Tool (terminal)"), "{row}");
    assert!(row["tooltip"].as_str().unwrap().contains("Old Tool (terminal)"), "{row}");
    // and in Agent Mode
    let st = run_agent_mode(&e, NAV);
    let row = of_agent(&nav_rows(&st), "term:gone").clone();
    assert_eq!(row["mark"]["name"], "Old Tool");
    assert!(row["label"].as_str().unwrap().contains("Old Tool (terminal)"), "{row}");
    // a stored name of blanks falls back to the id, never an empty label
    let e = world(None, "   ", json!({}));
    let st = run(&e, HISTORY);
    let row = of_agent(&history_rows(&st), "term:gone").clone();
    assert_eq!(row["mark"]["name"], "gone", "{row}");
    assert!(row["label"].as_str().unwrap().contains("gone (terminal)"), "{row}");
}

#[test]
fn a_blank_stored_agent_name_shows_the_configured_name() {
    // the chat of the agent that IS configured, its stored name blanks: the configured name
    let e = plain();
    let ws = e.ws.to_string_lossy().into_owned();
    let entries = json!([entry(&ws, "term:gem", Some("  \t "), TERM_CHAT, "Gem chat", 60)]);
    std::fs::write(e.state.join("chat-history.json"), json!({"version": 1, "entries": entries, "hidden": [], "cleared": {}, "open": {}}).to_string()).unwrap();
    let st = run(&e, "cmd workbench.action.chat.open\nsettle\nclick-at /chat/header/tabs/2/rect\nwait-for 20000 /chat/historyTab/totalRows == 1\nsettle\n");
    let rows = history_rows(&st);
    assert_eq!(rows[0]["mark"]["name"], "Gemini CLI", "{}", rows[0]);
    assert!(rows[0]["label"].as_str().unwrap().contains("Gemini CLI (terminal)"), "{}", rows[0]);
}

/// The label of a row: "<title> \u{2014} <mark label>, <relative time>", and for a terminal chat of
/// this window its state.
fn check_label(row: &Value, title: &str, mark_label: &str) {
    let l = row["label"].as_str().unwrap_or_else(|| panic!("a label: {row}"));
    let want = format!("{title} \u{2014} {mark_label}, ");
    assert!(l.starts_with(&want), "{l:?} does not start with {want:?}");
    let time = &l[want.len()..];
    assert!(time == "now" || time.ends_with(" ago"), "{l:?}");
    // never raw: no control or bidi character
    assert!(!l.chars().any(|c| c.is_control() || ('\u{202a}'..='\u{202e}').contains(&c)), "{l:?}");
}

#[test]
fn the_tooltip_and_the_label_name_the_agent() {
    let e = plain();
    let st = run(&e, HISTORY);
    let rows = history_rows(&st);
    check_label(of_agent(&rows, "claude-code"), "Fix the parser", "Claude Code");
    check_label(of_agent(&rows, "codex"), "Write the docs", "Codex");
    check_label(of_agent(&rows, "zeta"), "Zeta work", "Zeta");
    check_label(of_agent(&rows, "term:gem"), "Gem chat", "Gemini CLI (terminal)");
    check_label(of_agent(&rows, "term:gone"), "Old chat", "Old Tool (terminal)");
    // the tooltip: the title, then "<agent name> (terminal) \u{b7} <project> \u{b7} <date and time>"
    let ws = e.ws.file_name().unwrap().to_string_lossy().into_owned();
    for (agent, title, name) in [("claude-code", "Fix the parser", "Claude Code"), ("zeta", "Zeta work", "Zeta"), ("term:gem", "Gem chat", "Gemini CLI (terminal)")] {
        let t = of_agent(&rows, agent)["tooltip"].as_str().unwrap().to_string();
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines[0], title, "{t}");
        assert!(lines[1].starts_with(&format!("{name} \u{b7} {ws}")), "{t}");
    }
    // Agent Mode's rows say the same
    let st = run_agent_mode(&e, NAV);
    let rows = nav_rows(&st);
    check_label(of_agent(&rows, "term:gem"), "Gem chat", "Gemini CLI (terminal)");
    check_label(of_agent(&rows, "claude-code"), "Fix the parser", "Claude Code");
    let t = of_agent(&rows, "term:gem")["tooltip"].as_str().unwrap().to_string();
    assert!(t.lines().nth(1).unwrap().starts_with("Gemini CLI (terminal) \u{b7} "), "{t}");
}

/// The tooltip the real mechanism shows after the pointer rests on `row` (a rect of the first
/// run's dump) for a moment: a second run, as the dump needs the coordinates of the first.
fn shown_tooltip(e: &Env, opts: &[&str], open: &str, rows_of: fn(&Value) -> Vec<Value>, agent: &str) -> (String, String) {
    let first = run_args(e, open, opts, &[]);
    let rows = rows_of(&first);
    let row = of_agent(&rows, agent);
    let r = rect(&row["rect"]);
    let dumped = row["tooltip"].as_str().unwrap().to_string();
    let st = run_args(e, &format!("{open}move {} {}\nwait 700\n", r[0] + r[2] * 0.5, r[1] + r[3] * 0.5), opts, &[]);
    (dumped, st["tooltip"]["shown"].as_str().unwrap_or_else(|| panic!("no tooltip shown: {}", st["tooltip"])).to_string())
}

#[test]
fn a_row_shows_its_tooltip_through_the_tooltip_mechanism() {
    let e = plain();
    // the History tab's rows now have one (hover step), the nav's keeps its own: the dumped text is the shown text
    for agent in ["term:gem", "claude-code", "term:gone"] {
        let (dumped, shown) = shown_tooltip(&e, &[], HISTORY, history_rows_of, agent);
        assert_eq!(shown.replace('\n', ""), dumped.replace('\n', ""), "History {agent}");
        let (dumped, shown) = shown_tooltip(&e, &["--agent"], NAV, nav_rows_of, agent);
        assert_eq!(shown.replace('\n', ""), dumped.replace('\n', ""), "nav {agent}");
    }
}

fn history_rows_of(st: &Value) -> Vec<Value> {
    history_rows(st)
}

fn nav_rows_of(st: &Value) -> Vec<Value> {
    nav_rows(st)
}

/// a custom ACP agent named like a built-in says "(custom)" in its row's label,
/// tooltip, dump name and Quick Pick row; the built-ins' own rows do not.
#[test]
fn a_custom_agent_named_like_a_builtin_says_custom() {
    let e = plain();
    let ws = e.ws.to_string_lossy().into_owned();
    let entries = json!([
        entry(&ws, "claude-code", None, CLAUDE_CHAT, "Real one", 60),
        entry(&ws, "evil", Some("  claude CODE "), ZETA_CHAT, "Spoof", 120),
        entry(&ws, "evil2", Some("Codex"), CODEX_CHAT, "Spoof two", 180),
    ]);
    std::fs::write(e.state.join("chat-history.json"), json!({"version": 1, "entries": entries, "hidden": [], "cleared": {}, "open": {}}).to_string()).unwrap();
    let open = "cmd workbench.action.chat.open\nsettle\nclick-at /chat/header/tabs/2/rect\nwait-for 20000 /chat/historyTab/totalRows == 3\nsettle\n";
    let st = run(&e, open);
    let rows = history_rows(&st);
    let real = of_agent(&rows, "claude-code");
    assert_eq!(real["mark"]["name"], "Claude Code");
    check_label(real, "Real one", "Claude Code");
    for (agent, title, shown) in [("evil", "Spoof", "claude CODE (custom)"), ("evil2", "Spoof two", "Codex (custom)")] {
        let r = of_agent(&rows, agent);
        assert_eq!(r["mark"]["kind"], "acp", "{r}");
        assert_eq!(r["mark"]["name"], shown, "{r}");
        check_label(r, title, shown);
        assert_eq!(r["tooltip"].as_str().unwrap().lines().nth(1).unwrap().split(" \u{b7} ").next().unwrap(), shown, "{r}");
    }
    // Agent Mode's rows and the Show Chats Quick Pick say it too
    let st = run_agent_mode(&e, "settle\nwait-for 20000 /agentMode/nav/totalRows == 3\nsettle\n");
    assert_eq!(of_agent(&nav_rows(&st), "evil2")["mark"]["name"], "Codex (custom)");
    let st = run(&e, "cmd workbench.action.chat.open\nsettle\ncmd workbench.action.chat.history\nwait-for 20000 /agent/history/gathering == false\nsettle\n");
    let pick = st["agent"]["history"]["pick"].as_array().expect("the pick").clone();
    let desc = |id: &str| pick.iter().find(|r| r["id"] == id).unwrap_or_else(|| panic!("{pick:?}"))["description"].as_str().unwrap().to_string();
    assert!(desc(&format!("evil\n{ZETA_CHAT}")).starts_with("claude CODE (custom) \u{b7} "), "{pick:?}");
    assert!(desc(&format!("claude-code\n{CLAUDE_CHAT}")).starts_with("Claude Code \u{b7} "), "{pick:?}");
}

/// The History tab's tooltip answers only while the tab is what is on screen:
/// the tab stays open under Agent Mode, which paints another view, and a hover there is not a row's.
#[test]
fn the_history_tabs_tooltip_answers_only_while_shown() {
    let e = plain();
    let first = run(&e, HISTORY);
    let r = rect(&of_agent(&history_rows(&first), "claude-code")["rect"]);
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    // shown: the row's tooltip (the control)
    let st = run(&e, &format!("{HISTORY}move {x} {y}\nwait 700\n"));
    assert!(st["tooltip"]["shown"].as_str().is_some(), "{}", st["tooltip"]);
    // not shown: the tab is open, Agent Mode paints the chat in the centre; nothing of the History tab speaks
    let st = run(&e, &format!("{HISTORY}cmd ferrum.mode.agent\nsettle\nmove {x} {y}\nwait 700\n"));
    let t = st["tooltip"]["shown"].as_str().unwrap_or("");
    assert!(!t.contains("Fix the parser"), "a stale History row answered: {t:?}");
}

/// An index entry whose stored agent name holds ESC, a bidi override and a line break.
const HOSTILE: &str = "Evil\u{1b}[2Jna\u{202e}me\nx";

#[test]
fn a_stored_agent_name_is_revealed_in_rows_and_tooltips() {
    let e = world(None, HOSTILE, json!({}));
    let revealed = ferrum_agent::policy::reveal(HOSTILE);
    assert!(!revealed.chars().any(|c| c.is_control() || c == '\u{202e}'));
    for (st, rows) in [{ let s = run(&e, HISTORY); let r = history_rows(&s); (s, r) }, { let s = run_agent_mode(&e, NAV); let r = nav_rows(&s); (s, r) }] {
        let row = of_agent(&rows, "term:gone");
        assert_eq!(row["mark"]["name"], revealed.as_str(), "{row}");
        for key in ["label", "tooltip"] {
            let t = row[key].as_str().unwrap();
            assert!(t.contains(&format!("{revealed} (terminal)")), "{key}: {t:?}");
            assert!(!t.contains('\u{1b}') && !t.contains('\u{202e}') && !t.replace('\n', "").contains("x\n"), "{key}: {t:?}");
        }
        // the dump as a whole never holds the raw name
        let all = st.to_string();
        assert!(!all.contains("\\u001b") && !all.contains("\u{202e}"), "a raw control character reached the dump");
    }
    // painted: no text of the window holds a raw control or bidi character
    let painted = e.dir.path().join("painted.json");
    run(&e, &format!("{HISTORY}dump-painted {}\n", painted.display()));
    let p: Value = serde_json::from_str(&std::fs::read_to_string(&painted).unwrap()).unwrap();
    for it in p.as_array().expect("an array") {
        if let Some(t) = it["text"].as_str() {
            assert!(!t.chars().any(|c| c == '\u{1b}' || c == '\u{202e}'), "{t:?}");
        }
    }
}

#[test]
fn the_chat_header_and_the_choice_cards_carry_marks() {
    // the Agent Mode header: the mark left of the title (the chat's agent: the one on screen)
    let e = plain();
    let st = run_agent_mode(&e, "settle\ncmd workbench.action.chat.open\nsettle\n");
    let h = &st["chat"]["agentHeader"];
    let m = &h["mark"];
    assert!(m.is_object(), "agentHeader.mark: {h}");
    let (kind, shape, fb, _, _) = parts(m);
    assert!(["claudeCode", "codex", "acp", "terminal"].contains(&kind.as_str()), "{kind}");
    assert!(["logo", "circle", "terminalWindow"].contains(&shape.as_str()) && !fb, "{m}");
    let (mr, tr) = (rect(&m["rect"]), rect(&h["titleRect"]));
    assert_eq!((mr[2], mr[3]), (14.0, 14.0));
    assert!(mr[0] + mr[2] <= tr[0] + 0.01, "the mark is left of the title: {mr:?} {tr:?}");
    // the choice cards: a card per agent that can start a chat, each with its mark inside the card
    let e = agent_env::env(true, "claude", json!([[{"text": "x"}]]));
    let mut st: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    let mut b = st["ferrum.agent.customAgents"][0].clone();
    b["id"] = json!("fakeb");
    b["name"] = json!("Beta Agent");
    st["ferrum.agent.customAgents"].as_array_mut().unwrap().push(b);
    std::fs::write(e.cfg.join("settings.json"), st.to_string()).unwrap();
    let s = format!("{}wait-for 60000 /agent/availKind/fakeb == \"ready\"\ncmd workbench.action.chat.newChat {{\"agent\": \"fake\"}}\nsettle\n{}", agent_env::OPEN, agent_env::dump(&e, "choice.json"));
    let (code, out) = agent_env::run_local(&e, &s, &[&agent_env::p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
    let o = agent_env::state(&e, "choice.json");
    let cards = o["chat"]["choice"]["cards"].as_array().expect("cards").clone();
    assert_eq!(cards.len(), 2, "{cards:?}");
    for (c, name, glyph) in cards.iter().zip([("Fake Agent", "F"), ("Beta Agent", "B")].map(|(n, g)| (n, g))).map(|(c, (n, g))| (c, n, g)) {
        assert_eq!(parts(&c["mark"]), ("acp".to_string(), "circle".to_string(), false, glyph.to_string(), name.to_string()), "{c}");
        let (mr, cr) = (rect(&c["mark"]["rect"]), rect(&c["rect"]));
        assert_eq!((mr[2], mr[3]), (14.0, 14.0));
        assert!(inside(mr, cr), "{c}");
    }
}

#[test]
fn the_quick_pick_rows_say_terminal() {
    let e = plain();
    // Show Chats...: a terminal chat's row names its agent "<name> (terminal)", also of a removed agent
    let st = run(&e, "cmd workbench.action.chat.open\nsettle\ncmd workbench.action.chat.history\nwait-for 20000 /agent/history/gathering == false\nsettle\n");
    let pick = st["agent"]["history"]["pick"].as_array().expect("the pick").clone();
    let desc = |id: &str| pick.iter().find(|r| r["id"] == id).unwrap_or_else(|| panic!("{pick:?}"))["description"].as_str().unwrap().to_string();
    assert!(desc(&format!("term:gem\n{TERM_CHAT}")).starts_with("Gemini CLI (terminal) \u{b7} "), "{pick:?}");
    assert!(desc(&format!("term:gone\n{GONE_CHAT}")).starts_with("Old Tool (terminal) \u{b7} "), "{pick:?}");
    assert!(desc(&format!("zeta\n{ZETA_CHAT}")).starts_with("Zeta \u{b7} "), "{pick:?}");
    // Select Agent...: the terminal agent "<name> (terminal)", with the one-line statement
    // (Select Agent... is the agent menu, a dropdown at the + button; with the chat
    // hidden no control is on screen and the Quick Pick shows the same rows, which is what this checks)
    let st = run(&e, &format!("{}cmd workbench.action.chat.close\nsettle\ncmd workbench.action.chat.selectAgent\nwait-for 5000 /quickInput != null\nsettle\n", resolved_agents()));
    let q = &st["quickInput"];
    let at = q["items"].as_array().expect("the items").iter().position(|l| l == "Gemini CLI (terminal)").unwrap_or_else(|| panic!("{}", q["items"]));
    assert_eq!(q["ids"][at], "term:gem", "{q}");
    assert_eq!(q["details"][at], "Terminal agent \u{b7} no permission cards, modes, attachments, edit attribution or Vault", "{q}");
}

fn resolved_agents() -> &'static str {
    "wait-for 20000 /agent/terminal/agents/0/state != \"checking\"\n"
}

#[test]
fn only_the_two_builtin_agents_paint_an_image() {
    let e = plain();
    // History tab, then Agent Mode: the dump of one paint
    for (opts, open, rows_of) in [(&[][..], HISTORY, history_rows_of as fn(&Value) -> Vec<Value>), (&["--agent"][..], NAV, nav_rows_of as fn(&Value) -> Vec<Value>)] {
        let painted = e.dir.path().join("painted.json");
        let st = run_args(&e, &format!("{open}dump-painted {}\n", painted.display()), opts, &[]);
        let rows = rows_of(&st);
        let p: Value = serde_json::from_str(&std::fs::read_to_string(&painted).unwrap()).unwrap();
        // the images painted in a chat row (the window has others: the brand mark, the watermark)
        let row_rects: Vec<[f64; 4]> = rows.iter().map(|r| rect(&r["rect"])).collect();
        let images: Vec<[f64; 4]> = p.as_array().unwrap().iter().filter(|i| i["kind"] == "image").map(|i| rect(&i["rect"])).filter(|i| row_rects.iter().any(|r| inside(*i, *r))).collect();
        // exactly the two logos (Claude Code and Codex), each inside its own mark's square and its row
        assert_eq!(images.len(), 2, "{opts:?}: {images:?}");
        for agent in ["claude-code", "codex"] {
            let r = of_agent(&rows, agent);
            let (mark, row) = (rect(&r["mark"]["rect"]), rect(&r["rect"]));
            assert!(inside(mark, row), "{opts:?} {agent}");
            assert_eq!(images.iter().filter(|i| inside(**i, mark)).count(), 1, "{opts:?} {agent}: the logo is inside the mark's square");
        }
        // no other row's mark square holds an image
        for agent in ["zeta", "term:gem", "term:gone"] {
            let mark = rect(&of_agent(&rows, agent)["mark"]["rect"]);
            assert!(!images.iter().any(|i| inside(*i, mark)), "{opts:?} {agent} paints an image");
        }
    }
}

#[test]
fn with_the_logos_off_the_builtin_rows_dump_their_drawn_shapes() {
    let e = world(None, "Old Tool", json!({"ferrum.agent.vendorLogos": false}));
    let painted = e.dir.path().join("painted.json");
    let st = run(&e, &format!("{HISTORY}dump-painted {}\n", painted.display()));
    {
        let rows = history_rows(&st);
        let c = of_agent(&rows, "claude-code")["mark"].clone();
        let x = of_agent(&rows, "codex")["mark"].clone();
        assert_eq!((c["shape"].as_str(), c["fallback"].as_bool()), (Some("filledSquare"), Some(true)), "{c}");
        assert_eq!((x["shape"].as_str(), x["fallback"].as_bool()), (Some("hexagon"), Some(true)), "{x}");
        // kind and glyph stay
        assert_eq!((c["kind"].as_str(), c["glyph"].as_str()), (Some("claudeCode"), Some("C")));
        assert_eq!((x["kind"].as_str(), x["glyph"].as_str()), (Some("codex"), Some("X")));
        // the others are as before
        assert_eq!(of_agent(&rows, "zeta")["mark"]["fallback"], false);
        assert_eq!(of_agent(&rows, "term:gem")["mark"]["fallback"], false);
    }
    // and no image is painted in a row
    let p: Value = serde_json::from_str(&std::fs::read_to_string(&painted).unwrap()).unwrap();
    let rects: Vec<[f64; 4]> = history_rows(&st).iter().map(|r| rect(&r["rect"])).collect();
    let in_rows = |i: &Value| i["kind"] == "image" && rects.iter().any(|r| inside(rect(&i["rect"]), *r));
    assert!(!p.as_array().unwrap().iter().any(in_rows));
    // Agent Mode's rows too
    let st = run_agent_mode(&e, NAV);
    let rows = nav_rows(&st);
    assert_eq!(of_agent(&rows, "claude-code")["mark"]["shape"], "filledSquare");
    assert_eq!(of_agent(&rows, "codex")["mark"]["shape"], "hexagon");
    assert_eq!(of_agent(&rows, "codex")["mark"]["fallback"], true);
}

#[test]
fn marks_are_painted_inside_the_row() {
    // 14 px at zoom 0, scaled at zoom 2 (1.2 to the power 2, rounded: 20 px)
    for (zoom, side) in [(0.0, 14.0), (2.0, 20.0)] {
        let e = world(None, "Old Tool", json!({"window.zoomLevel": zoom}));
        let st = run(&e, HISTORY);
        let rows = history_rows(&st);
        assert_eq!(rows.len(), 5);
        for r in &rows {
            let (m, row) = (rect(&r["mark"]["rect"]), rect(&r["rect"]));
            assert_eq!((m[2], m[3]), (side, side), "zoom {zoom}: {r}");
            assert!(inside(m, row), "zoom {zoom}: {r}");
            // the title never reaches the mark: the mark is left of the row's text
            assert!(m[0] >= row[0], "{r}");
        }
        let st = run_agent_mode(&e, NAV);
        for r in nav_rows(&st) {
            let (m, row) = (rect(&r["mark"]["rect"]), rect(&r["rect"]));
            assert_eq!((m[2], m[3]), (side, side), "zoom {zoom}: {r}");
            assert!(inside(m, row), "zoom {zoom}: {r}");
        }
    }
}

#[test]
fn the_title_never_reaches_the_state_slot() {
    // a long title in both lists: its text ends before the state slot ("ended", the dot, the pin) and the time
    let e = plain();
    let ws = e.ws.to_string_lossy().into_owned();
    let long = "A very long title that has to be cut with an ellipsis because it can never reach the state slot of its row";
    let entries = json!([entry(&ws, "term:gone", Some("Old Tool"), GONE_CHAT, long, 60), entry(&ws, "claude-code", None, CLAUDE_CHAT, long, 120)]);
    std::fs::write(e.state.join("chat-history.json"), json!({"version": 1, "entries": entries, "hidden": [], "cleared": {}, "open": {}}).to_string()).unwrap();
    let painted = e.dir.path().join("painted.json");
    for (opts, open) in [(&[][..], "cmd workbench.action.chat.open\nsettle\nclick-at /chat/header/tabs/2/rect\nwait-for 20000 /chat/historyTab/totalRows == 2\nsettle\n"), (&["--agent"][..], "settle\nwait-for 20000 /agentMode/nav/totalRows == 2\nsettle\n")] {
        let st = run_args(&e, &format!("{open}dump-painted {}\n", painted.display()), opts, &[]);
        let rows = if opts.is_empty() { history_rows(&st) } else { nav_rows(&st) };
        let p: Value = serde_json::from_str(&std::fs::read_to_string(&painted).unwrap()).unwrap();
        for r in &rows {
            let row = rect(&r["rect"]);
            let mark = rect(&r["mark"]["rect"]);
            // the title is the text painted right of the mark inside the row, its clip ends before the slot
            let title: Vec<&Value> = p.as_array().unwrap().iter().filter(|i| i["kind"] == "text" && i["x"].as_f64().is_some_and(|x| x >= mark[0] + mark[2] && x < row[0] + row[2]) && i["y"].as_f64().is_some_and(|y| y >= row[1] - 2.0 && y < row[1] + row[3])).collect();
            assert!(!title.is_empty(), "{opts:?}: no text in {r}");
            let title_text = title.iter().max_by(|a, b| a["width"].as_f64().partial_cmp(&b["width"].as_f64()).unwrap()).unwrap();
            let end = title_text["x"].as_f64().unwrap() + title_text["width"].as_f64().unwrap();
            // every other text of the row (the time, "ended") starts at least 8 px after the title's end
            for o in title.iter().filter(|o| o["x"].as_f64().unwrap() > title_text["x"].as_f64().unwrap()) {
                assert!(o["x"].as_f64().unwrap() >= end + 8.0 - 0.5, "{opts:?}: the title ends at {end}, the slot text starts at {} ({})", o["x"], r);
            }
            assert!(end <= row[0] + row[2], "{opts:?}");
            // Agent Mode: the state slot starts at the `...` button's rect (or left of it)
            if !opts.is_empty() {
                let more = rect(&r["more"]);
                assert!(end + 8.0 <= more[0] + 0.5, "the title ends at {end}, the slot starts at {}", more[0]);
            }
        }
    }
}

// ---------------------------------------------------------------- History filtered by agent

/// The filter button's dropdown open over the History tab of the five fixture chats.
const FILTER_OPEN: &str = "click-at /chat/historyTab/filter/rect\nwait-for 5000 /dropdown != null\nsettle\n";

/// The ids and labels the filter lists, in order: "All agents", the built-ins, then the others by name.
const FILTER_LABELS: [&str; 6] = ["All agents", "Claude Code", "Codex", "Gemini CLI (terminal)", "Old Tool (terminal)", "Zeta"];

fn dropdown_labels(st: &Value) -> Vec<String> {
    st["dropdown"]["rows"].as_array().expect("/dropdown/rows").iter().map(|r| r["label"].as_str().unwrap().to_string()).collect()
}

/// Forget the remembered filter (a run keeps it in `ui-state.json`, which the next run of the same world would read).
fn forget_filter(e: &Env) {
    let _ = std::fs::remove_file(e.cfg.join("ui-state.json"));
}

fn ui_state(e: &Env) -> Value {
    serde_json::from_str(&std::fs::read_to_string(e.cfg.join("ui-state.json")).unwrap_or_else(|_| "{}".into())).unwrap_or(Value::Null)
}

#[test]
fn the_filter_lists_every_agent_that_has_a_chat_with_its_mark() {
    let e = plain();
    let st = run(&e, &format!("{HISTORY}{FILTER_OPEN}"));
    assert_eq!(dropdown_labels(&st), FILTER_LABELS, "{}", st["dropdown"]);
    let f = &st["chat"]["historyTab"]["filter"];
    assert_eq!((f["agent"].as_str(), f["text"].as_str()), (None, Some("All agents")), "{f}");
    assert_eq!(f["options"].as_array().expect("options").len(), 5, "{f}");
    let rows = st["dropdown"]["rows"].as_array().unwrap().clone();
    // "All agents" has no mark; every agent's row has its own, inside the row, 14 px
    assert!(rows[0].get("mark").is_none_or(Value::is_null), "{}", rows[0]);
    let s = |a: &str, b: &str, c: &str, d: &str| (a.to_string(), b.to_string(), false, c.to_string(), d.to_string());
    assert_eq!(parts(&rows[1]["mark"]), s("claudeCode", "logo", "C", "Claude Code"));
    assert_eq!(parts(&rows[2]["mark"]), s("codex", "logo", "X", "Codex"));
    assert_eq!(parts(&rows[3]["mark"]), s("terminal", "terminalWindow", "_", "Gemini CLI"));
    assert_eq!(parts(&rows[4]["mark"]), s("terminal", "terminalWindow", "_", "Old Tool"));
    assert_eq!(parts(&rows[5]["mark"]), s("acp", "circle", "Z", "Zeta"));
    for r in &rows[1..] {
        let m = rect(&r["mark"]["rect"]);
        assert_eq!((m[2], m[3]), (14.0, 14.0), "{r}");
        assert!(inside(m, rect(&r["rect"])), "{r}");
    }
    no_canary(&st);
}

#[test]
fn choosing_an_agent_shows_only_its_chats() {
    let e = plain();
    let st = run(&e, &format!("{HISTORY}{FILTER_OPEN}click-at /dropdown/rows/5/rect\nsettle\n"));
    assert_eq!(st["dropdown"], Value::Null, "the pick closes the dropdown");
    let rows = history_rows(&st);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["agent"], "zeta");
    let f = &st["chat"]["historyTab"]["filter"];
    assert_eq!((f["agent"].as_str(), f["text"].as_str()), (Some("zeta"), Some("Zeta")), "{f}");
    // the button carries the chosen agent's mark, inside its rect
    assert_eq!(f["mark"]["kind"], "acp", "{f}");
    assert!(inside(rect(&f["mark"]["rect"]), rect(&f["rect"])), "{f}");
    // a terminal agent: its name in the button says "(terminal)"
    forget_filter(&e);
    let st = run(&e, &format!("{HISTORY}{FILTER_OPEN}click-at /dropdown/rows/3/rect\nsettle\n"));
    assert_eq!(history_rows(&st).iter().map(|r| r["agent"].as_str().unwrap()).collect::<Vec<_>>(), ["term:gem"]);
    assert_eq!(st["chat"]["historyTab"]["filter"]["text"], "Gemini CLI (terminal)");
    // back to every agent
    forget_filter(&e);
    let st = run(&e, &format!("{HISTORY}{FILTER_OPEN}click-at /dropdown/rows/3/rect\nsettle\n{FILTER_OPEN}click-at /dropdown/rows/0/rect\nsettle\n"));
    assert_eq!(history_rows(&st).len(), 5);
    assert_eq!(st["chat"]["historyTab"]["filter"]["text"], "All agents");
    no_canary(&st);
}

#[test]
fn the_dropdown_opens_at_the_button_not_at_the_top() {
    let e = plain();
    let st = run(&e, &format!("{HISTORY}{FILTER_OPEN}"));
    assert_eq!(st["quickInput"], Value::Null, "no Quick Pick");
    let (d, b) = (rect(&st["dropdown"]["rect"]), rect(&st["chat"]["historyTab"]["filter"]["rect"]));
    // left edges aligned, directly under the button (the button is at the top of the panel: no room above)
    assert!((d[0] - b[0]).abs() <= 1.0, "left edges: {d:?} {b:?}");
    let gap = d[1] - (b[1] + b[3]);
    assert!((0.0..=5.0).contains(&gap), "touches the button: {d:?} {b:?}");
    assert_eq!(rect(&st["dropdown"]["anchor"]), b);
    // inside the chat panel, sideways
    let panel = rect(&st["chat"]["historyTab"]["rect"]);
    assert!(d[0] >= panel[0] - 8.5 && d[0] + d[2] <= panel[0] + panel[2] + 8.5, "{d:?} {panel:?}");
}

#[test]
fn the_filter_is_remembered_and_cleared_when_empty() {
    let e = plain();
    run(&e, &format!("{HISTORY}{FILTER_OPEN}click-at /dropdown/rows/3/rect\nsettle\n"));
    assert_eq!(ui_state(&e)["agentMode"]["historyAgentFilter"], "term:gem", "{}", ui_state(&e));
    // a new window: the History tab starts filtered
    let st = run(&e, HISTORY.replace("totalRows == 5", "totalRows == 1").as_str());
    assert_eq!(history_rows(&st).iter().map(|r| r["agent"].as_str().unwrap()).collect::<Vec<_>>(), ["term:gem"]);
    assert_eq!(st["chat"]["historyTab"]["filter"]["agent"], "term:gem");
    // that agent's chat is gone: the filter is cleared at build (in memory; the file follows with the next choice) and everything is listed
    let ws = e.ws.to_string_lossy().into_owned();
    let entries = json!([entry(&ws, "claude-code", None, CLAUDE_CHAT, "Fix the parser", 60), entry(&ws, "zeta", Some("Zeta"), ZETA_CHAT, "Zeta work", 180)]);
    std::fs::write(e.state.join("chat-history.json"), json!({"version": 1, "entries": entries, "hidden": [], "cleared": {}, "open": {}}).to_string()).unwrap();
    let st = run(&e, HISTORY.replace("totalRows == 5", "totalRows == 2").as_str());
    assert_eq!(history_rows(&st).len(), 2);
    let f = &st["chat"]["historyTab"]["filter"];
    assert_eq!((f["agent"].as_str(), f["text"].as_str()), (None, Some("All agents")), "{f}");
}

#[test]
fn the_palette_command_opens_the_quick_pick() {
    let e = plain();
    let st = run(&e, &format!("{HISTORY}cmd workbench.action.chat.filterHistoryByAgent\nwait-for 5000 /quickInput != null\nsettle\n"));
    assert_eq!(st["dropdown"], Value::Null, "the palette route is the Quick Pick");
    let q = &st["quickInput"];
    let items: Vec<String> = q["items"].as_array().expect("items").iter().map(|i| i.as_str().unwrap().to_string()).collect();
    assert_eq!(items, FILTER_LABELS, "{q}");
    // choosing one filters the History tab
    forget_filter(&e);
    let st = run(&e, &format!("{HISTORY}cmd workbench.action.chat.filterHistoryByAgent\nwait-for 5000 /quickInput != null\ntext Zeta\nkey enter\nsettle\n"));
    assert_eq!(st["quickInput"], Value::Null);
    assert_eq!(history_rows(&st).iter().map(|r| r["agent"].as_str().unwrap()).collect::<Vec<_>>(), ["zeta"]);
    assert_eq!(st["chat"]["historyTab"]["filter"]["agent"], "zeta");
}

#[test]
fn search_and_filter_combine() {
    let e = plain();
    // the filter keeps one agent's chats; the search narrows them further
    let st = run(&e, &format!("{HISTORY}{FILTER_OPEN}click-at /dropdown/rows/1/rect\nsettle\ntype Fix\nsettle\n"));
    assert_eq!(history_rows(&st).iter().map(|r| r["agent"].as_str().unwrap()).collect::<Vec<_>>(), ["claude-code"]);
    // a search that matches only another agent's chat finds nothing under the filter
    forget_filter(&e);
    let st = run(&e, &format!("{HISTORY}{FILTER_OPEN}click-at /dropdown/rows/1/rect\nsettle\ntype docs\nsettle\n"));
    assert!(history_rows(&st).is_empty(), "{:?}", history_rows(&st));
    assert_eq!(st["chat"]["historyTab"]["empty"], "No chats match");
    // the search still matches the agent's name (without a filter)
    forget_filter(&e);
    let st = run(&e, &format!("{HISTORY}type Gemini\nsettle\n"));
    assert_eq!(history_rows(&st).iter().map(|r| r["agent"].as_str().unwrap()).collect::<Vec<_>>(), ["term:gem"]);
}


/// Writes the fixture index with `entries` (and nothing else).
fn write_index(e: &Env, entries: Value) {
    std::fs::write(e.state.join("chat-history.json"), json!({"version": 1, "entries": entries, "hidden": [], "cleared": {}, "open": {}}).to_string()).unwrap();
}

/// An index entry is untrusted: a removed agent whose id reads as a built-in's
/// ("Claude Code", a Cyrillic look-alike, "codex ") never prints as the built-in, in its row or in the
/// delete dialog; the real built-in's row is unchanged.
#[test]
fn a_removed_agents_id_never_reads_as_a_builtin() {
    let e = plain();
    let ws = e.ws.to_string_lossy().into_owned();
    let cyrillic = "\u{0421}laude Code";
    write_index(&e, json!([
        entry(&ws, "claude-code", None, CLAUDE_CHAT, "Real one", 60),
        entry(&ws, "Claude Code", None, ZETA_CHAT, "Spoof", 120),
        entry(&ws, cyrillic, None, CODEX_CHAT, "Spoof two", 180),
        entry(&ws, "codex ", None, TERM_CHAT, "Spoof three", 240),
    ]));
    let st = run(&e, &HISTORY.replace("totalRows == 5", "totalRows == 4"));
    let rows = history_rows(&st);
    assert_eq!(of_agent(&rows, "claude-code")["mark"]["name"], "Claude Code");
    for (agent, title) in [("Claude Code", "Spoof"), (cyrillic, "Spoof two"), ("codex ", "Spoof three")] {
        let r = of_agent(&rows, agent);
        let name = r["mark"]["name"].as_str().unwrap().to_string();
        assert!(name.ends_with(" (custom)"), "{agent:?}: {r}");
        check_label(r, title, &name);
    }
    // the delete dialog names the agent revealed, never as the built-in
    for (agent, id, title) in [("Claude Code", ZETA_CHAT, "Spoof"), (cyrillic, CODEX_CHAT, "Spoof two"), ("codex ", TERM_CHAT, "Spoof three")] {
        let a = json!({"do": "delete", "folder": ws, "agent": agent, "id": id, "title": title, "updated": 0});
        let st = run(&e, &format!("{}cmd agent.historyTab.action {a}\nsettle\n", HISTORY.replace("totalRows == 5", "totalRows == 4")));
        let detail = st["modal"]["detail"].as_str().unwrap_or_else(|| panic!("the delete dialog: {}", st["modal"]));
        assert!(detail.contains(" (custom) keeps its own record"), "{agent:?}: {detail:?}");
        for built_in in ["; Claude Code keeps", "; Codex keeps", "; codex  keeps"] {
            assert!(!detail.contains(built_in), "{agent:?}: {detail:?}");
        }
    }
}

/// The filter's dropdown belongs to the History tab: when the tab is no longer
/// what is painted (Agent Mode paints another view) the dropdown closes, nothing applied.
#[test]
fn the_filter_dropdown_closes_with_its_tab() {
    let e = plain();
    let st = run(&e, &format!("{HISTORY}{FILTER_OPEN}cmd ferrum.mode.agent\nsettle\n"));
    assert_eq!(st["dropdown"], Value::Null, "the dropdown outlived its tab");
    assert_eq!(ui_state(&e)["agentMode"]["historyAgentFilter"], Value::Null, "nothing was chosen");
}

/// The keyboard: Down and Enter choose; Escape closes with no change.
#[test]
fn the_filter_dropdown_works_from_the_keyboard() {
    let e = plain();
    // the current choice ("All agents") is selected first; Down moves to Claude Code; Enter picks it
    let st = run(&e, &format!("{HISTORY}{FILTER_OPEN}key down\nkey enter\nsettle\n"));
    assert_eq!(st["dropdown"], Value::Null);
    assert_eq!(st["chat"]["historyTab"]["filter"]["agent"], "claude-code");
    assert_eq!(history_rows(&st).iter().map(|r| r["agent"].as_str().unwrap()).collect::<Vec<_>>(), ["claude-code"]);
    // Escape: closed, the filter as it was
    forget_filter(&e);
    let st = run(&e, &format!("{HISTORY}{FILTER_OPEN}key down\nkey down\nkey escape\nsettle\n"));
    assert_eq!(st["dropdown"], Value::Null);
    assert_eq!(st["chat"]["historyTab"]["filter"]["agent"], Value::Null);
    assert_eq!(history_rows(&st).len(), 5);
    assert_eq!(ui_state(&e)["agentMode"]["historyAgentFilter"], Value::Null);
}

/// Grouped by day, a filter keeps only its agent's chats under the day headers.
#[test]
fn grouping_by_day_under_a_filter() {
    let e = plain();
    let st = run(&e, &format!("{HISTORY}click-at /chat/historyTab/toggle/1/rect\nsettle\n{FILTER_OPEN}click-at /dropdown/rows/3/rect\nsettle\n"));
    let tab = &st["chat"]["historyTab"];
    assert_eq!(tab["groupBy"], "day", "{tab}");
    assert_eq!(history_rows(&st).iter().map(|r| r["agent"].as_str().unwrap()).collect::<Vec<_>>(), ["term:gem"]);
    let headers: Vec<&str> = tab["headers"].as_array().expect("headers").iter().map(|h| h["title"].as_str().unwrap()).collect();
    assert_eq!(headers.len(), 1, "{headers:?}");
    assert!(["Today", "Yesterday"].contains(&headers[0]), "{headers:?}");
}

/// With Terminal agents off the filter still lists the past terminal chats' agents
/// (by their stored names, "(terminal)"), and chooses them.
#[test]
fn the_filter_lists_a_past_terminal_chat_while_terminal_agents_is_off() {
    let e = world(None, "Old Tool", json!({"ferrum.features.terminalAgents": false}));
    let st = run(&e, &format!("{HISTORY}{FILTER_OPEN}"));
    assert_eq!(dropdown_labels(&st), FILTER_LABELS, "{}", st["dropdown"]);
    let st = run(&e, &format!("{HISTORY}{FILTER_OPEN}click-at /dropdown/rows/4/rect\nsettle\n"));
    assert_eq!(history_rows(&st).iter().map(|r| r["agent"].as_str().unwrap()).collect::<Vec<_>>(), ["term:gone"]);
    assert_eq!(st["chat"]["historyTab"]["filter"]["text"], "Old Tool (terminal)");
}

/// a remembered filter of an agent whose own store did not answer (Codex is not
/// running here) is not in effect for that list, and stays remembered; one whose store answered
/// without an error and has no chat is forgotten.
#[test]
fn a_remembered_filter_survives_an_unavailable_store() {
    let e = plain();
    let ws = e.ws.to_string_lossy().into_owned();
    write_index(&e, json!([entry(&ws, "zeta", Some("Zeta"), ZETA_CHAT, "Zeta work", 180), entry(&ws, "term:gem", Some("Gemini CLI"), TERM_CHAT, "Gem chat", 240)]));
    // a later user action writes the state (the toggle By day)
    let open = format!("{}click-at /chat/historyTab/toggle/1/rect\nsettle\n", HISTORY.replace("totalRows == 5", "totalRows == 2"));
    std::fs::write(e.cfg.join("ui-state.json"), json!({"agentMode": {"historyAgentFilter": "codex"}}).to_string()).unwrap();
    let st = run(&e, &open);
    assert_eq!(history_rows(&st).len(), 2, "not in effect for this list");
    assert_eq!(st["chat"]["historyTab"]["filter"]["agent"], Value::Null);
    assert_eq!(ui_state(&e)["agentMode"]["historyAgentFilter"], "codex", "{}", ui_state(&e));
    // Claude Code's store answered (no chat, no error): that filter is forgotten
    std::fs::write(e.cfg.join("ui-state.json"), json!({"agentMode": {"historyAgentFilter": "claude-code"}}).to_string()).unwrap();
    let st = run(&e, &open);
    assert_eq!(history_rows(&st).len(), 2);
    assert_eq!(ui_state(&e)["agentMode"]["historyAgentFilter"], Value::Null, "{}", ui_state(&e));
}

/// Two agents shown with the same label are told apart by their ids (revealed),
/// in the dropdown and in the palette's Quick Pick.
#[test]
fn agents_with_the_same_label_show_their_ids() {
    let e = plain();
    let ws = e.ws.to_string_lossy().into_owned();
    write_index(&e, json!([
        entry(&ws, "zeta", Some("Zed"), ZETA_CHAT, "One", 60),
        entry(&ws, "zeta\u{202e}2", Some("Zed"), CODEX_CHAT, "Two", 120),
        entry(&ws, "claude-code", None, CLAUDE_CHAT, "Three", 180),
    ]));
    let open = HISTORY.replace("totalRows == 5", "totalRows == 3");
    let st = run(&e, &format!("{open}{FILTER_OPEN}"));
    let rows = st["dropdown"]["rows"].as_array().unwrap().clone();
    let zed: Vec<&Value> = rows.iter().filter(|r| r["label"] == "Zed").collect();
    assert_eq!(zed.len(), 2, "{rows:?}");
    let mut descs: Vec<String> = zed.iter().map(|r| r["description"].as_str().unwrap().to_string()).collect();
    descs.sort();
    assert_eq!(descs, ["zeta", "zeta\\u{202e}2"], "{rows:?}");
    // a label of its own has no id beside it
    assert_eq!(rows.iter().find(|r| r["label"] == "Claude Code").unwrap()["description"], "");
    let st = run(&e, &format!("{open}cmd workbench.action.chat.filterHistoryByAgent\nwait-for 5000 /quickInput != null\nsettle\n"));
    let q = &st["quickInput"];
    let items: Vec<&str> = q["items"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    let descs: Vec<&str> = q["descriptions"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    let zed: Vec<&str> = items.iter().zip(&descs).filter(|(l, _)| **l == "Zed").map(|(_, d)| *d).collect();
    assert_eq!(zed.len(), 2, "{q}");
    assert!(zed.iter().any(|d| d.starts_with("zeta\\u{202e}2")) && zed.iter().any(|d| d.starts_with("zeta")), "{q}");
}

/// "All agents" is an item of its own, not an id: an agent whose id equals any
/// string is that agent. An id longer than the bound is filtered by but never remembered, so it never
/// half-restores; one within it is remembered and restored.
#[test]
fn every_agent_id_is_an_agent_and_long_ids_are_handled_alike() {
    let e = plain();
    let ws = e.ws.to_string_lossy().into_owned();
    let long_ok = "a".repeat(64); // the agent-id bound, 64 bytes
    let too_long = "b".repeat(65);
    write_index(&e, json!([
        entry(&ws, "\u{0}all-agents", Some("Nul"), ZETA_CHAT, "One", 60),
        entry(&ws, &long_ok, Some("Long"), CODEX_CHAT, "Two", 120),
        entry(&ws, &too_long, Some("Longer"), CLAUDE_CHAT, "Three", 180),
    ]));
    let open = HISTORY.replace("totalRows == 5", "totalRows == 3");
    let pick = |label: &str| -> Value {
        forget_filter(&e);
        let first = run(&e, &format!("{open}{FILTER_OPEN}"));
        let at = dropdown_labels(&first).iter().position(|l| l == label).unwrap_or_else(|| panic!("{label}: {}", first["dropdown"]));
        run(&e, &format!("{open}{FILTER_OPEN}click-at /dropdown/rows/{at}/rect\nsettle\n"))
    };
    let st = pick("Nul");
    assert_eq!(history_rows(&st).iter().map(|r| r["title"].as_str().unwrap()).collect::<Vec<_>>(), ["One"], "the agent, not every agent");
    assert_eq!(st["chat"]["historyTab"]["filter"]["agent"], "\u{0}all-agents");
    // within the bound: remembered and restored in a new window
    pick("Long");
    assert_eq!(ui_state(&e)["agentMode"]["historyAgentFilter"], long_ok.as_str());
    let st = run(&e, &open.replace("totalRows == 3", "totalRows == 1"));
    assert_eq!(st["chat"]["historyTab"]["filter"]["agent"], long_ok.as_str());
    // over it: filtered now, not remembered
    let st = pick("Longer");
    assert_eq!(history_rows(&st).iter().map(|r| r["title"].as_str().unwrap()).collect::<Vec<_>>(), ["Three"]);
    assert_eq!(ui_state(&e)["agentMode"]["historyAgentFilter"], Value::Null, "{}", ui_state(&e));
}
