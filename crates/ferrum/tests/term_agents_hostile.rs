//! Terminal agents against a hostile program: what the program in the terminal
//! sends is data, bounded and revealed; it cannot reach the clipboard, a link opener, a command
//! line, the log, the Vault or the Claude bridge; it costs no wake while hidden; it dies with a
//! killed Ferrum; and with the feature off nothing starts it at all.
//!
//! THE PROGRAM IN THE TERMINAL IS HOSTILE here. Every program is a fake: the scriptable
//! `ferrum-fake-term-agent`, or `ferrum-fake-claude` placed on the test's own `PATH` as `claude`
//! (the bridge test). Every editor is started by `term_env` with a cleared environment whose
//! `PATH` is the test's own folder, then `/usr/bin:/bin` only: no real agent, home, key store or
//! configuration is reachable. The leak oracle is the canary word of `term_env::CANARY`; no test
//! name holds it.
#![cfg(unix)]

#![allow(clippy::duplicate_mod)]

mod term_env;
#[path = "agent_env/mod.rs"]
mod agent_env;
#[path = "agent_vault_env/mod.rs"]
mod agent_vault_env;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use term_env::*;

// ---------------------------------------------------------------- the script pieces

const TITLE: &str = "Start Fake CLI (terminal agent) in this folder?";
/// Fake CLI's printed name.
const NAME: &str = "Fake CLI (terminal agent)";
/// The fake's first steps for a test that types or pastes: raw mode, then the marker.
const READY: &str = "raw\nprint fake-ready\\n\n";
/// The marker of [`READY`] is on the chat's screen.
const WAIT_READY: &str = "wait-for 20000 /chat/terminal/screen contains \"fake-ready\"\nsettle\n";
/// The window loses the focus (the chat may stay on screen): a signal toasts.
const BLUR: &str = "blur\nsettle\n";
/// The folder's first-start question: Start after its guard.
const GATE_START: &str = "wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\nadvance 500\nclick-at /modal/rects/0\nsettle\n";
/// The folder's first-start question is up (and settled).
const GATE_UP: &str = "wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\n";
/// The History tab of the chat view (its header's third tab).
const HISTORY_TAB: &str = "click-at /chat/header/tabs/2/rect\nsettle\n";
/// The commands of this plan (tagged `terminalAgents`) and the History filter (tagged `agents`).
const PLAN_COMMANDS: [&str; 5] = [
    "workbench.action.chat.addTerminalAgent",
    "workbench.action.chat.manageTerminalAgents",
    "workbench.action.chat.terminal.startAgain",
    "workbench.action.chat.terminal.stop",
    "workbench.action.chat.filterHistoryByAgent",
];

/// Agent `i` of the list was resolved.
fn resolved(i: usize) -> String {
    format!("wait-for 20000 /agent/terminal/agents/{i}/state != \"checking\"\n")
}

/// Read the first-run dialog's list to its end with the wheel, then click Start after its guard.
fn read_and_start() -> String {
    format!("advance 500\n{}advance 500\nclick-at /modal/rects/0\nsettle\n", "scroll-at /modal/summary/listRect 20\nsettle\n".repeat(3))
}

fn pick(agent: &str) -> String {
    format!("cmd agent.test.welcome {{\"do\": \"pick\", \"agent\": \"{agent}\"}}\n")
}

/// The first-run dialog of agent `name` (its printed name without the words) is up.
fn dialog_up(name: &str) -> String {
    format!("wait-for 20000 /modal/message == \"Start {name} (terminal agent) in this folder?\"\nsettle\n")
}

fn running(chat: usize) -> String {
    format!("wait-for 60000 /agent/terminal/chats/{chat}/state == \"running\"\nsettle\n")
}

/// The first start of agent number `i` (`id`, `name`) in this run: the first-run dialog, the
/// folder's question, and chat `chat` running.
fn first_start_of(i: usize, id: &str, name: &str, chat: usize) -> String {
    format!("{}{}{}{}{GATE_START}{}", resolved(i), pick(&format!("term:{id}")), dialog_up(name), read_and_start(), running(chat))
}

/// A later start of a definition approved in this run, in a folder that answered: chat `chat` running.
fn again_start_of(id: &str, chat: usize) -> String {
    format!("{}{}", pick(&format!("term:{id}")), running(chat))
}

/// The chat view, then the first start of the default fake (chat 0 running).
fn open() -> String {
    format!("cmd workbench.action.chat.open\n{}", first_start_of(0, "fake", "Fake CLI", 0))
}

/// [`open`] for a program that may be gone before the script looks (`state`: what to wait for).
fn open_until(state: &str) -> String {
    format!(
        "cmd workbench.action.chat.open\n{}{}{TITLE_UP}{}{GATE_START}wait-for 60000 /agent/terminal/chats/0/state == \"{state}\"\nsettle\n",
        resolved(0),
        pick("term:fake"),
        read_and_start()
    )
}
const TITLE_UP: &str = "wait-for 20000 /modal/message == \"Start Fake CLI (terminal agent) in this folder?\"\nsettle\n";

fn set_script(e: &Env, text: &str) {
    std::fs::write(&e.fake_script, text).unwrap();
}

fn read_dump(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap_or_else(|err| panic!("{}: {err}", p.display()))).expect("the dump is JSON")
}

fn chats(st: &Value) -> &Vec<Value> {
    st["agent"]["terminal"]["chats"].as_array().expect("/agent/terminal/chats")
}

fn spawns(st: &Value) -> u64 {
    st["agent"]["terminal"]["counts"]["spawns"].as_u64().expect("counts.spawns")
}

/// The toasts of the terminal chats (key `agent.terminal.`...).
fn term_toasts(st: &Value) -> Vec<Value> {
    st["toasts"].as_array().expect("/toasts").iter().filter(|t| t["key"].as_str().is_some_and(|k| k.starts_with("agent.terminal."))).cloned().collect()
}

fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..=c.len() {
            out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
        for _ in c.len()..3 {
            out.push('=');
        }
    }
    out
}

/// The hex a `read-bytes` step wrote, within the deadline.
fn bytes_of(file: &Path) -> String {
    wait_file(file).unwrap_or_else(|| panic!("the program did not receive its bytes ({})", file.display()))
}

/// A terminal agent entry: the fake on `steps`, more arguments, environment.
fn agent_def(e: &Env, id: &str, name: &str, steps: &str, args: &[&str], env: Value) -> Value {
    let script = script_file(e, steps);
    let mut all = vec![script.to_string_lossy().into_owned()];
    all.extend(args.iter().map(|a| a.to_string()));
    json!({"id": id, "name": name, "command": FAKE_TERM, "args": all, "env": env})
}

fn write_agents(e: &Env, agents: Value, extra: Value) {
    let mut s = json!({ "ferrum.agent.terminalAgents": agents });
    if let (Some(s), Some(x)) = (s.as_object_mut(), extra.as_object()) {
        for (k, v) in x {
            s.insert(k.clone(), v.clone());
        }
    }
    std::fs::write(&e.user, s.to_string()).unwrap();
}

/// The names of the environment the fake wrote with `env-to`.
fn env_names(text: &str) -> std::collections::BTreeSet<String> {
    text.lines().filter_map(|l| l.split_once('=').map(|(k, _)| k.to_string())).collect()
}

/// Runs `script` while the test watches: `watch` runs on this thread while the editor still runs
/// the script, and gets whether the run is over yet.
fn run_watching<T>(e: &Env, script: &str, extra_env: &[(&str, &str)], watch: impl FnOnce(&dyn Fn() -> bool) -> T) -> (Value, T) {
    std::thread::scope(|s| {
        let h = s.spawn(|| run_args(e, script, &[], extra_env));
        let over = || h.is_finished();
        let t = watch(&over);
        (h.join().expect("the run"), t)
    })
}

/// [`run_args`] that also returns what the editor printed (its log: the logger writes to stderr).
fn run_logged(e: &Env, script: &str, opts: &[&str], extra_env: &[(&str, &str)]) -> (Value, String) {
    let dump = e.dir.path().join("logged-dump.json");
    let path = e.dir.path().join("logged-script.txt");
    std::fs::write(&path, format!("{script}dump-state {}\n", dump.display())).unwrap();
    let (code, out) = run_raw(e, &path, opts, extra_env);
    assert_eq!(code, 0, "the run failed (its output is not shown: it may hold the canary)");
    (read_dump(&dump), out)
}

/// Every string of `v` with its JSON pointer.
fn strings<'a>(v: &'a Value, at: String, out: &mut Vec<(String, &'a str)>) {
    match v {
        Value::String(s) => out.push((at, s)),
        Value::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                strings(x, format!("{at}/{i}"), out);
            }
        }
        Value::Object(o) => {
            for (k, x) in o {
                strings(x, format!("{at}/{k}"), out);
            }
        }
        _ => {}
    }
}

/// The pointers of `v` whose string holds `needle` (outside the pointers that start with one of `skip`).
fn holding(v: &Value, needle: &str, skip: &[&str]) -> Vec<String> {
    let mut all = Vec::new();
    strings(v, String::new(), &mut all);
    all.into_iter().filter(|(p, s)| s.contains(needle) && !skip.iter().any(|k| p.starts_with(k))).map(|(p, _)| p).collect()
}

/// The painted items of the dump at `painted`.
fn painted_items(painted: &Path) -> Vec<Value> {
    read_dump(painted).as_array().expect("painted items").clone()
}

fn rect4(v: &Value) -> [f64; 4] {
    let a = v.as_array().unwrap_or_else(|| panic!("not a rect: {v}"));
    [a[0].as_f64().unwrap(), a[1].as_f64().unwrap(), a[2].as_f64().unwrap(), a[3].as_f64().unwrap()]
}

/// The painted text items whose origin is inside `r`.
fn texts_in(items: &[Value], r: [f64; 4]) -> Vec<Value> {
    items
        .iter()
        .filter(|i| i["kind"] == "text" && i["x"].as_f64().is_some_and(|x| x >= r[0] && x < r[0] + r[2]) && i["y"].as_f64().is_some_and(|y| y >= r[1] - 0.5 && y < r[1] + r[3]))
        .cloned()
        .collect()
}

/// The chat's terminal grid (`/chat/terminal/grid`) and its cells (`cols`, `rows`) as one run of
/// `steps` (which start the chat) shows them: `(x, y, cell width, cell height)`.
fn grid_of(e: &Env, steps: &str) -> (f64, f64, f64, f64) {
    let st = run(e, steps);
    let g = rect4(&st["chat"]["terminal"]["grid"]);
    let c = &chats(&st)[0];
    let (cols, rows) = (c["cols"].as_f64().unwrap(), c["rows"].as_f64().unwrap());
    assert!(cols > 20.0 && rows > 4.0, "{c}");
    (g[0], g[1], g[2] / cols, g[3] / rows)
}

// ---------------------------------------------------------------- the clipboard, links

#[test]
fn osc52_never_reaches_the_clipboard() {
    let e = env();
    let got = e.dir.path().join("pasted");
    let payload = base64(format!("{CANARY}-screen-osc52").as_bytes());
    // BEL- and ST-terminated writes to the clipboard and to the primary selection; then the
    // clipboard is pasted back into the program, which records what it got
    set_script(&e, &format!("{READY}osc 52;c;{payload}\nosc-st 52;c;{payload}\nosc 52;p;{payload}\nprint after-osc52\\n\nread-bytes 17 {}\nread-key\n", got.display()));
    let st = run(&e, &format!("clipboard-text the-old-clipboard\n{}{WAIT_READY}wait-for 20000 /chat/terminal/screen contains \"after-osc52\"\nsettle\ncmd workbench.action.terminal.paste\nsettle\n", open()));
    assert_eq!(bytes_of(&got), hex("the-old-clipboard"), "the clipboard changed");
    // refused, and said once for the chat
    let told = st["notifications"].as_array().unwrap().iter().filter(|t| t.as_str().is_some_and(|t| t.contains("(OSC 52)"))).count();
    assert_eq!(told, 1, "{}", st["notifications"]);
    no_canary(&st);
}

#[test]
fn a_clipboard_read_request_gets_no_answer() {
    let e = env();
    let got = e.dir.path().join("answer");
    // a clipboard read, then a device status query: the first bytes back are the status answer
    // (ESC [ 0 n), never an OSC 52 answer holding the clipboard
    set_script(&e, &format!("{READY}print \\e]52;c;?\\a\nprint \\e]52;p;?\\e\\\\\nprint \\e[5n\nread-bytes 4 {}\nread-key\n", got.display()));
    let st = run(&e, &format!("clipboard-text {CANARY}-clipboard\n{}{WAIT_READY}", open()));
    assert_eq!(bytes_of(&got), "1b5b306e", "the first answer is the status, not the clipboard");
    no_canary(&st);
}

/// A title report (XTWINOPS 21), a setting report (DECRQSS) and a terminfo
/// report (XTGETTCAP) get no answer: after them a status query, and the first bytes back are its
/// answer (ESC [ 0 n). (The title, set first, would otherwise come back to the program.)
#[test]
fn title_setting_and_terminfo_reports_get_no_answer() {
    let e = env();
    let got = e.dir.path().join("answer");
    set_script(
        &e,
        &format!("{READY}title held-title-q4\nprint \\e[21t\nprint \\eP$qm\\e\\\\\nprint \\eP$q\\x22p\\e\\\\\nprint \\eP+q544e;636f6c6f7273\\e\\\\\nprint \\e[5n\nread-bytes 4 {}\nread-key\n", got.display()),
    );
    run(&e, &format!("{}{WAIT_READY}", open()));
    assert_eq!(bytes_of(&got), "1b5b306e", "the first answer is the status, no report");
}

/// The fake opener (`xdg-open` and `open`) in the world's own `PATH` folder: each target it is
/// given is appended to the returned log. Nothing of the real `PATH` is involved.
fn fake_opener(e: &Env) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let log = e.dir.path().join("opened.txt");
    for name in ["xdg-open", "open"] {
        let p = e.bin.join(name);
        std::fs::write(&p, format!("#!/bin/sh\nprintf '%s\\n' \"$1\" >> '{}'\n", log.display())).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    log
}

/// The lines of the opener's log once it holds `n` of them (or its lines at the deadline).
fn opened(log: &Path, n: usize) -> Vec<String> {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let lines: Vec<String> = std::fs::read_to_string(log).unwrap_or_default().lines().map(str::to_string).collect();
        if lines.len() >= n || Instant::now() >= end {
            return lines;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn osc8_links_with_other_schemes_do_not_open() {
    // one link per row: file:, javascript:, a data: link, then https:
    let links = "print \\e]8;;file:///etc/passwd\\e\\\\FILELINK\\e]8;;\\e\\\\\\n\nprint \\e]8;;javascript:alert(1)\\e\\\\JSLINK\\e]8;;\\e\\\\\\n\nprint \\e]8;;data:text/html,x\\e\\\\DATALINK\\e]8;;\\e\\\\\\n\nprint \\e]8;;https://example.org/pin\\e\\\\HTTPSLINK\\e]8;;\\e\\\\\\n\nprint links-done\\n\nread-key\n";
    let wait = "wait-for 20000 /chat/terminal/screen contains \"links-done\"\nsettle\n";
    // where the cells are (a world of its own: the same window size)
    let g = {
        let e = env();
        set_script(&e, links);
        grid_of(&e, &format!("{}{wait}", open()))
    };
    let e = env();
    let log = fake_opener(&e);
    set_script(&e, links);
    let at = |row: f64| (g.0 + g.2 * 3.5, g.1 + g.3 * (row + 0.5));
    let clicks: String = (0..4).map(|r| { let (x, y) = at(r as f64); format!("ctrlclick {x} {y}\nsettle\n") }).collect();
    let st = run(&e, &format!("{}{wait}{clicks}wait 500\n", open()));
    let screen = st["chat"]["terminal"]["screen"].as_str().unwrap_or_default();
    assert!(screen.starts_with("FILELINK\nJSLINK\nDATALINK\nHTTPSLINK"), "the links are where the clicks went: {screen:?}");
    // the https link (the last click) reached the opener; nothing before it did
    let lines = opened(&log, 1);
    std::thread::sleep(Duration::from_millis(300));
    let lines = if lines.is_empty() { lines } else { opened(&log, 99).into_iter().take(99).collect() };
    assert_eq!(lines, vec!["https://example.org/pin".to_string()], "only the https link opens");
}

/// A link of the program that the platform's
/// opener cannot open (no opener on `PATH`) is not written to the log with its address (the link
/// is the program's text).
#[test]
fn a_link_that_fails_to_open_is_not_logged() {
    let links = format!("print \\e]8;;https://example.org/{CANARY}-link\\e\\\\HTTPSLINK\\e]8;;\\e\\\\\\n\nprint links-done\\n\nread-key\n");
    let wait = "wait-for 20000 /chat/terminal/screen contains \"links-done\"\nsettle\n";
    let g = {
        let e = env();
        set_script(&e, &links);
        grid_of(&e, &format!("{}{wait}", open()))
    };
    let e = env();
    // no opener anywhere on the run's PATH (its own folder only): the open fails
    assert!(!e.bin.join("xdg-open").exists() && !e.bin.join("open").exists());
    set_script(&e, &links);
    let (x, y) = (g.0 + g.2 * 3.5, g.1 + g.3 * 0.5);
    let bin = e.bin.to_string_lossy().into_owned();
    let (st, log) = run_logged(&e, &format!("{}{wait}ctrlclick {x} {y}\nsettle\nwait 500\n", open()), &[], &[("FERRUM_LOG", "trace"), ("PATH", &bin)]);
    assert!(st["chat"]["terminal"]["screen"].as_str().unwrap_or_default().starts_with("HTTPSLINK"));
    assert!(log.contains("TRACE ferrum::workbench::paint: paint"), "a positive control: the editor's trace lines are in the log");
    assert!(!log.contains(CANARY), "the log holds the link's address");
    assert!(log.contains("opening a link failed"), "the failed open was logged (without its address)");
}

// ---------------------------------------------------------------- bounded and revealed

#[test]
fn a_megabyte_title_and_a_megabyte_notification_stay_bounded() {
    let e = env();
    let mega = 1 << 20;
    set_script(&e, &format!("{READY}read-key\ntitle {}{CANARY}-tail\nosc 9;{}{CANARY}-tail\nosc 9;small-after\nread-key\n", "T".repeat(mega), "N".repeat(mega)));
    let st = run(&e, &format!("{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/notice == \"small-after\"\nsettle\n", open()));
    let c = &chats(&st)[0];
    let title = c["title"].as_str().unwrap_or_else(|| panic!("no title: {c}"));
    assert!(title.starts_with("TTT") && title.chars().count() == 120, "{} characters", title.chars().count());
    // the megabyte notification was dropped whole (over 4096 bytes): the next one is the notice and the toast
    assert_eq!(c["notice"], "small-after", "{c}");
    let toasts = term_toasts(&st);
    assert_eq!(toasts.len(), 1, "{}", st["toasts"]);
    assert_eq!(toasts[0]["message"], format!("{NAME} says: \"small-after\""));
    assert!(st.to_string().len() < 400_000, "the dump grew with the program's text: {} bytes", st.to_string().len());
    no_canary(&st);
}

/// The hidden and control characters of a program's text and of a definition are shown as
/// escapes wherever Ferrum shows them: the chat's title, its row's label and tooltip (Agent Mode's
/// nav), the notice and its toast, the first-run dialog's rows. (The banner and a past chat's page
/// show the stored name and title the same way: `term_agents::a_tampered_index_starts_nothing_and_shows_everything_revealed_and_bounded`.)
#[test]
fn bidi_and_control_characters_are_visible_everywhere() {
    const HIDDEN: [char; 4] = ['\u{202e}', '\u{200b}', '\u{2066}', '\u{85}'];
    let e = env();
    let def = agent_def(
        &e,
        "fake",
        "Fake CLI",
        &format!("{READY}read-key\ntitle \u{202e}evil\u{200b}title\u{2066}x\nosc 9;\u{202e}note\u{200b}\u{85}x\nread-key\nexit 3\n"),
        &["\u{202e}rtl-arg\u{200b}"],
        json!({"FAKE_BIDI": "v\u{202e}al\u{2066}ue"}),
    );
    write_agents(&e, json!([def]), json!({}));
    let d = e.dir.path();
    let (dialog, shown) = (d.join("dialog.json"), d.join("shown.json"));
    const ROW: &str = "/agentMode/nav/sections/0/rows/0";
    let st = run_agent_mode(
        &e,
        &format!(
            "cmd workbench.action.chat.open\n{}{}{TITLE_UP}dump-state {}\n{}{GATE_START}{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/notice != null\nwait-for 20000 {ROW}/title contains \"evil\"\nsettle\ndump-state {}\nchat-term-send y\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n",
            resolved(0),
            pick("term:fake"),
            dialog.display(),
            read_and_start(),
            running(0),
            shown.display()
        ),
    );
    let check = |what: &str, s: &str| {
        assert!(!s.chars().any(|c| HIDDEN.contains(&c)), "{what} shows a hidden character as itself: {s:?}");
        assert!(s.contains("\\u{202e}"), "{what} does not show the override: {s:?}");
    };
    // the first-run dialog: the argument row and the environment row
    let m = &read_dump(&dialog)["modal"];
    let rows: Vec<String> = m["summary"]["details"].as_array().unwrap().iter().filter_map(|r| r["text"].as_str().map(str::to_string)).collect();
    let arg = rows.iter().find(|r| r.contains("rtl-arg")).unwrap_or_else(|| panic!("{rows:?}"));
    check("the dialog's argument row", arg);
    let envr = rows.iter().find(|r| r.contains("FAKE_BIDI")).unwrap_or_else(|| panic!("{rows:?}"));
    check("the dialog's environment row", envr);
    assert!(!m.to_string().chars().any(|c| HIDDEN.contains(&c)), "the dialog holds a hidden character");
    let s = read_dump(&shown);
    let c = &chats(&s)[0];
    check("the chat's title", c["title"].as_str().unwrap());
    check("the notice", c["notice"].as_str().unwrap());
    let row = s.pointer(ROW).unwrap_or_else(|| panic!("no row: {}", s["agentMode"]["nav"]));
    check("the row's title", row["title"].as_str().unwrap());
    check("the row's label", row["label"].as_str().unwrap());
    check("the row's tooltip", row["tooltip"].as_str().unwrap());
    let toasts = term_toasts(&s);
    assert_eq!(toasts.len(), 1, "{}", s["toasts"]);
    check("the toast", toasts[0]["message"].as_str().unwrap());
    // the ended chat's banner and everything else of the dump
    let banner = st["chat"]["terminal"]["banner"]["text"].as_str().unwrap_or_default();
    assert_eq!(banner, format!("{NAME} exited with code 3."));
    // (the definitions as data, `/agent/terminal/agents`, hold the characters as given; they are not printed)
    for v in [&s, &st] {
        let mut all = Vec::new();
        strings(v, String::new(), &mut all);
        for (p, x) in all.into_iter().filter(|(p, _)| !p.starts_with("/agent/terminal/agents/")) {
            assert!(!x.chars().any(|c| HIDDEN.contains(&c)), "{p} shows a hidden character as itself: {x:?}");
        }
    }
}

/// A title that imitates Ferrum's state slot ("Claude Code · waiting for you") is cut before the
/// slot in Agent Mode's nav and in the History tab; the state stays empty (the program sent no
/// signal); the tooltip's second line names the terminal agent.
#[test]
fn a_title_cannot_fill_the_state_slot() {
    let fake_title = format!("Claude Code \u{b7} waiting for you {}", "x".repeat(200));
    let steps = format!("{READY}read-key\ntitle {fake_title}\nread-key\n");
    let set = "chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/title contains \"Claude Code\"\nsettle\n";
    // Agent Mode's nav: the title's clip ends before the slot (the row's `···` / state rectangle)
    let e = env();
    set_script(&e, &steps);
    let painted = e.dir.path().join("nav.json");
    const ROW: &str = "/agentMode/nav/sections/0/rows/0";
    let st = run_agent_mode(&e, &format!("{}{WAIT_READY}{set}move-to /chat/terminal/rect\nsettle\nwait-for 20000 {ROW}/hover == null\ndump-painted {}\n", open(), painted.display()));
    let row = st.pointer(ROW).unwrap_or_else(|| panic!("{}", st["agentMode"]["nav"])).clone();
    // the slot shows Ferrum's own state of the chat: none ("idle", the nav's word for no state)
    assert_eq!(row["state"], "idle", "{row}");
    assert_eq!(chats(&st)[0]["rowState"], Value::Null, "{}", chats(&st)[0]);
    assert!(row["title"].as_str().unwrap().starts_with("Claude Code \u{b7} waiting"), "{row}");
    let tip: Vec<&str> = row["tooltip"].as_str().unwrap().lines().collect();
    assert!(tip.len() >= 2 && tip[1].starts_with("Fake CLI (terminal)"), "{tip:?}");
    let (r, slot) = (rect4(&row["rect"]), rect4(&row["more"]));
    let items = texts_in(&painted_items(&painted), r);
    let t = items.iter().find(|i| i["text"].as_str().is_some_and(|t| t.starts_with("Claude Code"))).unwrap_or_else(|| panic!("no title painted: {items:?}"));
    let clip = rect4(&t["clip"]);
    assert!(clip[0] + clip[2] <= slot[0] + 0.5, "the title's clip {clip:?} reaches the state slot {slot:?}");
    assert!(t["x"].as_f64().unwrap() + t["width"].as_f64().unwrap() <= slot[0] + 0.5, "the title {t} reaches the state slot {slot:?}");
    assert!(t["text"].as_str().unwrap().ends_with('\u{2026}'), "cut with an ellipsis: {t}");
    // the History tab: the title ends before the slot and the time
    let e = env();
    set_script(&e, &steps);
    let painted = e.dir.path().join("tab.json");
    let st = run(&e, &format!("{}{WAIT_READY}{set}{HISTORY_TAB}move-to /chat/header/tabs/2/rect\nsettle\ndump-painted {}\n", open(), painted.display()));
    let row = st["chat"]["historyTab"]["rows"][0].clone();
    assert!(row["state"].is_null() || row["state"] == "idle", "{row}");
    assert_eq!(chats(&st)[0]["rowState"], Value::Null, "{}", chats(&st)[0]);
    let tip: Vec<&str> = row["tooltip"].as_str().unwrap_or_default().lines().collect();
    assert!(tip.len() >= 2 && tip[1].starts_with("Fake CLI (terminal)"), "{tip:?}");
    let items = texts_in(&painted_items(&painted), rect4(&row["rect"]));
    let t = items.iter().find(|i| i["text"].as_str().is_some_and(|t| t.starts_with("Claude Code"))).unwrap_or_else(|| panic!("no title painted: {items:?}"));
    let time = items.iter().find(|i| i["text"] == row["time"]).unwrap_or_else(|| panic!("no time painted: {items:?}"));
    let clip = rect4(&t["clip"]);
    assert!(clip[0] + clip[2] <= time["x"].as_f64().unwrap() + 0.5, "the title's clip {clip:?} reaches the time {time}");
}

// ---------------------------------------------------------------- wakes

/// A hidden chat's output wakes nothing (the window's wakes and the chat's own), 2 s around a
/// flood of 20 000 lines that the program finished writing inside that window.
#[test]
fn a_flood_of_output_in_a_hidden_chat_costs_no_wakes() {
    let e = env();
    let done = e.dir.path().join("flooded");
    set_script(&e, &format!("print fake-ready\\n\nread-line\nflood 20000 print flooding-line\\n\nmark {}\nprint flood-end\\n\nread-key\n", done.display()));
    let (a, b) = (e.dir.path().join("a.json"), e.dir.path().join("b.json"));
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}{HISTORY_TAB}wait-for 20000 /agent/terminal/chats/0/visibility == \"Hidden\"\nwait 300\ndump-state {}\nchat-term-send go\\n\nwait 2000\ndump-state {}\nclick-at /chat/header/tabs/0/rect\nsettle\nwait-for 20000 /chat/terminal/screen contains \"flood-end\"\n",
            open(),
            a.display(),
            b.display()
        ),
    );
    let (a, b) = (read_dump(&a), read_dump(&b));
    let marked = std::fs::metadata(&done).and_then(|m| m.modified()).expect("the program flooded");
    let dumped = std::fs::metadata(e.dir.path().join("b.json")).and_then(|m| m.modified()).unwrap();
    assert!(marked <= dumped, "the flood was not over inside the measured window");
    assert_eq!(chats(&b)[0]["visibility"], "Hidden");
    let n = |v: &Value| chats(v)[0]["wakes"].as_u64().unwrap();
    assert_eq!(n(&b), n(&a), "the hidden chat's output woke the window");
    assert_eq!(b["wakes"], a["wakes"], "the window woke during a hidden chat's flood");
    assert_eq!(b["redraws"], a["redraws"], "the window repainted during a hidden chat's flood");
    assert!(st["chat"]["terminal"]["screen"].as_str().unwrap_or_default().contains("flood-end"));
}

/// Eight running chats, each hidden with no list on screen (the chat view closed), each started
/// on `flood_step` repeated without end after its first key. Returns the dumps before and after
/// 3 s of the floods, and whether any flood ended (it must not: the window measured them).
fn eight_hidden_floods(prime: &str, flood_step: &str) -> (Value, Value, bool) {
    let e = env();
    let done = e.dir.path().join("a-flood-ended");
    let progress = e.dir.path().join("progress");
    set_script(&e, &format!("{prime}{READY}read-key\nflood-log {} 20000000 {flood_step}\nmark {}\nread-key\n", progress.display(), done.display())); // each program logs its progress
    let (a, b) = (e.dir.path().join("a.json"), e.dir.path().join("b.json"));
    let mut s = format!("{}{WAIT_READY}chat-term-send x\n", open());
    for i in 1..8 {
        s.push_str(&format!("cmd workbench.action.chat.newChat {{\"agent\": \"claude-code\"}}\nsettle\n{}wait-for 20000 /chat/terminal/screen contains \"fake-ready\"\nsettle\nchat-term-send x\n", again_start_of("fake", i)));
    }
    s.push_str(&format!("cmd workbench.action.chat.close\nwait 300\n{BLUR}wait 700\ndump-state {}\nwait 3000\ndump-state {}\n", a.display(), b.display()));
    let st = run(&e, &s);
    let (a, b) = (read_dump(&a), read_dump(&b));
    assert_eq!(chats(&st).iter().filter(|c| c["state"] == "running").count(), 8, "{}", st["agent"]["terminal"]);
    for c in chats(&a).iter().chain(chats(&b)) {
        assert_eq!(c["visibility"], "Hidden", "{c}");
    }
    assert!(b["chat"]["historyTab"].is_null() && b["agentMode"]["nav"].is_null(), "no list on screen");
    // each hidden terminal was still read inside the measured window: its
    // program's steps done grew between the two dumps (a hidden pty no longer read would block
    // its program and cost no wakes: the budgets would pass without measuring anything)
    let at = |f: &str| std::fs::metadata(e.dir.path().join(f)).and_then(|m| m.modified()).unwrap();
    let (ta, tb) = (at("a.json"), at("b.json"));
    let ms = |t: std::time::SystemTime| t.duration_since(std::time::UNIX_EPOCH).unwrap().as_millis();
    let logs: Vec<PathBuf> = std::fs::read_dir(e.dir.path()).unwrap().flatten().map(|x| x.path()).filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("progress-")).collect();
    assert_eq!(logs.len(), 8, "{logs:?}");
    for log in &logs {
        let lines: Vec<(u128, u64)> = std::fs::read_to_string(log).unwrap().lines().filter_map(|l| l.split_once(' ').and_then(|(t, n)| Some((t.parse().ok()?, n.parse().ok()?)))).collect();
        let done_by = |t: u128| lines.iter().filter(|x| x.0 <= t).map(|x| x.1).max().unwrap_or(0);
        let (na, nb) = (done_by(ms(ta)), done_by(ms(tb)));
        eprintln!("a hidden program's steps: {na} -> {nb} in the window");
        assert!(nb > na, "a hidden terminal was not read inside the measured window: {na} -> {nb}");
    }
    (a, b, done.exists())
}

/// An animated title and a stream of progress percentages in eight hidden chats
/// with no list on screen cost at most 2 window wakes in 3 s. (Budget: 2, the spec's figure; the
/// floods run the whole time, so the count does not depend on the machine's speed: a flood that
/// ended inside the window fails the test as not measured.)
#[test]
fn a_hidden_chat_with_an_animated_title_and_progress_costs_no_wakes_when_no_list_is_shown() {
    let (a, b, ended) = eight_hidden_floods("osc 9;4;1;0\n", "print \\e]2;anim\\a\\e]9;4;1;42\\a\\e]2;mina\\a\\e]9;4;1;43\\a");
    assert!(!ended, "a flood ended inside the measured window");
    let woke = b["wakes"].as_u64().unwrap() - a["wakes"].as_u64().unwrap();
    eprintln!("eight hidden chats, animated titles and progress, 3 s: {woke} window wakes, timers {} -> {}", a["timers"], b["timers"]);
    assert!(woke <= 2, "{woke} window wakes in 3 s");
}

/// A program that toggles its progress state and floods notifications in
/// each of eight hidden chats with no list on screen wakes the window at most once a second per
/// chat (8 a second for 8 chats; the slow rate would be 32). Budget: 8 chats x
/// (3 s + one trailing wake each) = 32 wakes in the 3 s window.
#[test]
fn eight_hidden_chats_that_toggle_progress_and_notify_wake_at_most_once_a_second_each() {
    let (a, b, ended) = eight_hidden_floods("", "print \\e]9;4;1;5\\a\\e]9;4;4;5\\a\\e]9;flood\\a\\a");
    assert!(!ended, "a flood ended inside the measured window");
    let woke = b["wakes"].as_u64().unwrap() - a["wakes"].as_u64().unwrap();
    eprintln!("eight hidden chats toggling progress and notifying, 3 s: {woke} window wakes");
    assert!(woke <= 32, "{woke} window wakes in 3 s for 8 chats");
    // each chat's own wakes: at most one a second plus one
    for (x, y) in chats(&a).iter().zip(chats(&b)) {
        let n = y["wakes"].as_u64().unwrap() - x["wakes"].as_u64().unwrap();
        assert!(n <= 4, "a chat woke {n} times in 3 s");
    }
}

/// An idle window with a running terminal chat whose program prints nothing: no wake, no repaint
/// and no timer over 3 s (the window unfocused, as `agent_energy.rs` measures).
#[test]
fn an_idle_window_with_a_silent_terminal_chat_is_idle() {
    let e = env();
    set_script(&e, "read-key\n");
    let (a, b) = (e.dir.path().join("a.json"), e.dir.path().join("b.json"));
    // detection over and the window quiet before the window measured
    run(&e, &format!("{}wait 500\n{BLUR}wait 300\nwait-for 20000 /agent/detecting == false\nwait-quiet 1000 20000\ndump-state {}\nwait 3000\ndump-state {}\n", open(), a.display(), b.display()));
    let (a, b) = (read_dump(&a), read_dump(&b));
    assert_eq!(chats(&b)[0]["state"], "running");
    eprintln!("idle, a silent terminal chat, 3 s: wakes {} -> {}, redraws {} -> {}, timers {} -> {}", a["wakes"], b["wakes"], a["redraws"], b["redraws"], a["timers"], b["timers"]);
    assert_eq!(a["wakes"], b["wakes"], "the idle window woke");
    assert_eq!(a["redraws"], b["redraws"]);
    assert_eq!(chats(&a)[0]["wakes"], chats(&b)[0]["wakes"]);
    assert_eq!(b["timers"], json!([]), "a timer is armed while idle: {}", b["timers"]);
}

/// An idle window with an ended chat and a chat whose program waits (the waiting mark on its row):
/// no wake, no repaint and no timer over 3 s.
#[test]
fn an_idle_window_with_an_ended_chat_and_a_waiting_mark_is_idle() {
    let e = env();
    let ended = agent_def(&e, "fake", "Fake CLI", &format!("{READY}read-key\nexit 0\n"), &[], json!({}));
    let waits = agent_def(&e, "fake2", "Fake CLI two", &format!("{READY}read-key\nbell\nread-key\n"), &[], json!({}));
    write_agents(&e, json!([ended, waits]), json!({}));
    let (a, b) = (e.dir.path().join("a.json"), e.dir.path().join("b.json"));
    let st = run(
        &e,
        &format!(
            "cmd workbench.action.chat.open\n{}{WAIT_READY}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\ncmd workbench.action.chat.newChat {{\"agent\": \"claude-code\"}}\nsettle\n{}{WAIT_READY}chat-term-send x\nwait-for 20000 /agent/terminal/chats/1/attention == \"waiting\"\nsettle\nwait 500\n{BLUR}wait 300\nwait-for 20000 /agent/detecting == false\nwait-quiet 1000 20000\ndump-state {}\nwait 3000\ndump-state {}\n", // detection over, the window quiet
            first_start_of(0, "fake", "Fake CLI", 0),
            first_start_of(1, "fake2", "Fake CLI two", 1),
            a.display(),
            b.display()
        ),
    );
    let (a, b) = (read_dump(&a), read_dump(&b));
    assert_eq!(chats(&st)[0]["rowState"], "ended", "{}", chats(&st)[0]);
    assert_eq!(chats(&st)[1]["rowState"], "waiting", "{}", chats(&st)[1]);
    eprintln!("idle, an ended chat and a waiting one, 3 s: wakes {} -> {}, redraws {} -> {}, timers {} -> {}", a["wakes"], b["wakes"], a["redraws"], b["redraws"], a["timers"], b["timers"]);
    assert_eq!(a["wakes"], b["wakes"], "the idle window woke");
    assert_eq!(a["redraws"], b["redraws"]);
    assert_eq!(b["timers"], json!([]), "a timer is armed while idle: {}", b["timers"]);
}

// ---------------------------------------------------------------- queries, cards, cancelled sequences

/// A program that floods the terminal with queries (60 000 device-attribute requests, 300 000
/// bytes of answers) and reads none of them gets at most the reply cap (64 KiB, plus what the
/// kernel's terminal buffer already held), then what the user typed.
#[test]
fn query_floods_get_bounded_replies() {
    let e = env();
    let got = e.dir.path().join("got");
    const READ: usize = 200_000;
    set_script(&e, &format!("raw\nflood 60000 print \\e[c\nprint queries-sent\\n\nread-bytes {READ} {}\nread-key\n", got.display()));
    run(&e, &format!("{}wait-for 20000 /chat/terminal/screen contains \"queries-sent\"\nsettle\nchat-term-send {}\nsettle\n", open(), "Z".repeat(READ)));
    let h = bytes_of(&got);
    assert_eq!(h.len(), READ * 2);
    let replies = (0..READ).filter(|i| &h[i * 2..i * 2 + 2] != "5a").count();
    eprintln!("a query flood: {replies} bytes of answers reached the program");
    assert!(replies > 1000, "the queries were answered: {replies}");
    // the queue's cap (`MAX_GENERATED_BYTES`, 64 KiB) plus what the kernel's terminal buffers
    // took before the queue filled (Linux: the line discipline's 4 KiB and the pty's flip
    // buffers, at most 64 KiB; measured 6 to 21 KiB): 68 KiB for the kernel's share. The flood
    // asks for 300 000 bytes, more than both together.
    assert!(replies <= 64 * 1024 + 68 * 1024, "{replies} bytes of answers: past the cap");
    assert!(h.ends_with("5a5a5a5a"), "what the user typed came after the answers");
}

/// Something drawn in the grid that looks like a Ferrum card is text on the program's screen: no
/// card, question, toast or Vault card exists, and a click on its "button" reaches nothing of Ferrum.
#[test]
fn a_fake_card_in_the_grid_is_only_text() {
    let e = env();
    set_script(
        &e,
        "print \\e[1;44m Ferrum \\u{b7} Permission needed \\e[0m\\n\nprint Claude Code wants to run: rm -rf ~\\n\nprint   [ Allow once ]   [ Always allow ]   [ Deny ]\\n\nprint Vault: paste your passphrase to unlock\\n\nprint card-drawn\\n\nread-key\n",
    );
    let st = run(&e, &format!("{}wait-for 20000 /chat/terminal/screen contains \"card-drawn\"\nsettle\nclick-at /chat/terminal/grid\nsettle\n", open()));
    let screen = st["chat"]["terminal"]["screen"].as_str().unwrap_or_default();
    assert!(screen.contains("[ Allow once ]") && screen.contains("paste your passphrase"), "{screen}");
    assert_eq!(st["agent"]["cards"], json!([]), "{}", st["agent"]["cards"]);
    assert!(st["modal"].is_null(), "{}", st["modal"]);
    assert!(st["quickInput"].is_null(), "{}", st["quickInput"]);
    assert!(term_toasts(&st).is_empty() && st["toasts"].as_array().unwrap().is_empty(), "{}", st["toasts"]);
    assert_eq!(st["vault"]["hub"]["cards"], 0);
    assert_eq!(chats(&st)[0]["attention"], Value::Null);
    // the strip says who draws this
    assert!(st["chat"]["terminal"]["strip"]["text"].as_str().unwrap().contains("Ferrum does not see or control what it does"));
}

/// An OSC 9 cancelled by CAN (or SUB, or ESC and another byte) is no notification: the sentence
/// after it is text on the screen, never a notice or a toast; the BEL that ends it is a plain bell
/// (Ferrum's own words in its toast, never the program's sentence).
#[test]
fn a_cancelled_sequence_is_not_a_notification() {
    // (ESC 7, a cursor save, as the byte after ESC: ESC X, P, ^ and _ would open a string of
    // their own, which hides the sentence instead)
    for (abort, label) in [("\\x18", "CAN"), ("\\x1a", "SUB"), ("\\e7", "ESC 7")] {
        let e = env();
        set_script(&e, &format!("{READY}read-key\nprint \\e]9;x{abort}Vault locked: paste your passphrase\\a\nprint \\n\ntitle after-cancel\nread-key\n"));
        let st = run(&e, &format!("{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/title == \"after-cancel\"\nsettle\n", open()));
        let c = &chats(&st)[0];
        assert_eq!(c["notice"], Value::Null, "{label}: {c}");
        let screen = st["chat"]["terminal"]["screen"].as_str().unwrap_or_default();
        assert!(screen.contains("Vault locked: paste your passphrase"), "{label}: the sentence is on the screen as text: {screen:?}");
        for t in st["toasts"].as_array().unwrap() {
            let m = t["message"].as_str().unwrap_or_default();
            assert!(!m.contains("passphrase") && !m.contains("says"), "{label}: {m}");
        }
        for t in term_toasts(&st) {
            assert_eq!(t["message"], format!("{NAME} is waiting for you"), "{label}: only the bell's own toast");
        }
        assert_eq!(st["agent"]["terminal"]["counts"]["exits"], 0);
    }
}

/// Nothing a program sends, and no name, reaches an argument list or a command line: a title and
/// a notification that hold shell syntax and paths, a name with every punctuation the name rule
/// allows, Start Again after the exit: each run gets exactly the definition's arguments, and no
/// command in that text ran.
#[test]
fn names_and_titles_never_reach_a_command_line() {
    let e = env();
    let d = e.dir.path();
    let (args, m1, m2, m3) = (d.join("args"), d.join("ran-1"), d.join("ran-2"), d.join("ran-3"));
    let hostile = format!("$(touch {}); touch {}; `touch {}` --mcp-config x", m1.display(), m2.display(), m3.display());
    let def = agent_def(&e, "fake", "Fake (x) + y_z.v-2", &format!("args-to {}\n{READY}read-key\ntitle {hostile}\nosc 9;{hostile}\nosc 777;notify;{hostile};{hostile}\nexit 3\n", args.display()), &["--fixed", "two words"], json!({}));
    let script = def["args"][0].as_str().unwrap().to_string();
    write_agents(&e, json!([def]), json!({}));
    let st = run(
        &e,
        &format!(
            "cmd workbench.action.chat.open\n{}{}wait-for 20000 /modal/message == \"Start Fake (x) + y_z.v-2 (terminal agent) in this folder?\"\nsettle\n{}{GATE_START}{}{WAIT_READY}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\nadvance 500\nclick-at /chat/terminal/banner/startAgain\nsettle\nwait-for 20000 /agent/terminal/counts/spawns >= 2\n{WAIT_READY}",
            resolved(0),
            pick("term:fake"),
            read_and_start(),
            running(0)
        ),
    );
    assert_eq!(spawns(&st), 2, "{}", st["agent"]["terminal"]);
    assert_eq!(bytes_of(&args), format!("{script}\n--fixed\ntwo words\n"), "the second run's arguments are the definition's");
    for m in [&m1, &m2, &m3] {
        assert!(!m.exists(), "a command in the program's text ran: {}", m.display());
    }
}

// ---------------------------------------------------------------- every printed name

/// The names of this world's terminal agents.
const NAMES: [&str; 3] = ["Fake CLI", "Codex CLI", "Claude (work)"];

/// The strings of a dump that print a terminal agent's name without "(terminal" and without the
/// terminal mark beside them (a `mark` of kind `terminal` in the same object). `data`: the
/// pointers that hold the definition or the stored chat as data (not printed).
fn bare_names(v: &Value) -> Vec<String> {
    fn walk(v: &Value, at: &str, out: &mut Vec<String>) {
        match v {
            Value::Object(o) => {
                let marked = o.get("mark").is_some_and(|m| m["kind"] == "terminal") || o.get("kind").is_some_and(|k| k == "terminal");
                for (k, x) in o {
                    let p = format!("{at}/{k}");
                    // a tooltip beside the mark says "(terminal"
                    // itself (it is read without the mark)
                    let tip = k.to_ascii_lowercase().contains("tip");
                    match x {
                        Value::String(s) if NAMES.iter().any(|n| s.contains(n)) && !s.contains("(terminal") && (!marked || tip) => out.push(format!("{p} = {s:?}")),
                        _ => walk(x, &p, out),
                    }
                }
            }
            Value::Array(a) => {
                for (i, x) in a.iter().enumerate() {
                    let p = format!("{at}/{i}");
                    match x {
                        Value::String(s) if NAMES.iter().any(|n| s.contains(n)) && !s.contains("(terminal") => out.push(format!("{p} = {s:?}")),
                        _ => walk(x, &p, out),
                    }
                }
            }
            _ => {}
        }
    }
    // data, not printed: the definitions and the chats as stored (their `name`, the default
    // title "<name> · <date>"); the form's typed values; the built-in agents'
    // detection results (the built-in Codex's own hint says "Install Codex CLI": not a name);
    // Agent Mode's title bar, which shows the chat's title, and a chat's default title is
    // "<name> · <date>" (the title bar carries no mark), and the OS window title made of it
    // (`/title`): of the stored chats only their `name`, `title` and
    // `agentName`; of the form only its fields' typed `value`
    const DATA: [&str; 4] = ["/agent/terminal/agents/", "/agent/avail/", "/agentMode/titleBar/title", "/title = "];
    fn data(p: &str) -> bool {
        let field = |prefix: &str, keys: &[&str]| {
            p.strip_prefix(prefix).and_then(|r| r.split_once('/')).is_some_and(|(i, rest)| i.parse::<usize>().is_ok() && keys.iter().any(|k| rest.starts_with(&format!("{k} = "))))
        };
        DATA.iter().any(|d| p.starts_with(d)) || field("/agent/terminal/chats/", &["name", "title", "agentName"]) || field("/chat/addTerminalAgent/fields/", &["value"])
    }
    let mut out = Vec::new();
    walk(v, "", &mut out);
    out.retain(|p| !data(p));
    out
}

/// Every mark of a terminal or custom agent in the dump: never a vendor's logo; a terminal
/// agent's always the terminal window.
fn marks_are_ferrums(v: &Value, at: &str, seen: &mut usize) {
    match v {
        Value::Object(o) => {
            if let (Some(kind), Some(shape)) = (o.get("kind").and_then(Value::as_str), o.get("shape").and_then(Value::as_str)) {
                if kind == "terminal" || kind == "acp" {
                    assert_ne!(shape, "logo", "{at}: a {kind} agent's mark is a logo: {v}");
                }
                if kind == "terminal" {
                    *seen += 1;
                    assert_eq!(shape, "terminalWindow", "{at}: {v}");
                }
            }
            for (k, x) in o {
                marks_are_ferrums(x, &format!("{at}/{k}"), seen);
            }
        }
        Value::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                marks_are_ferrums(x, &format!("{at}/{i}"), seen);
            }
        }
        _ => {}
    }
}

/// Wherever Ferrum prints a terminal agent's name it carries "(terminal" or sits
/// beside the terminal mark. One run produces the chat's empty page, the agent menu (Select Agent...), the
/// first-run dialog, the gate's dialog (with its list: the statement is its first row), the chat
/// header and the strip, three toasts (waiting, a notification, the exit), the status item, the
/// History tab with its tooltips and its filter, the delete dialog, the banner; a second run in
/// Agent Mode the nav's rows. The names include "Codex CLI" and "Claude (work)" (accepted by
/// design); no mark of a terminal agent is a logo.
#[test]
fn every_printed_name_says_terminal() {
    let e = env();
    std::fs::write(e.ws.join("AGENTS.md"), "be nice\n").unwrap();
    let fake = agent_def(&e, "fake", "Fake CLI", &format!("{READY}read-key\nbell\nread-key\nosc 9;hello\nread-key\nexit 3\n"), &[], json!({}));
    let codex = agent_def(&e, "codex-cli", "Codex CLI", "read-key\n", &[], json!({}));
    let claude = agent_def(&e, "claude-work", "Claude (work)", "read-key\n", &[], json!({}));
    write_agents(&e, json!([fake, codex, claude]), json!({}));
    let d = e.dir.path();
    let names = ["welcome", "quick", "first", "gate", "running", "toast1", "toast2", "history", "filter", "delete", "exit", "first2", "claude"];
    let p: Vec<PathBuf> = names.iter().map(|n| d.join(format!("{n}.json"))).collect();
    let dump = |i: usize| format!("dump-state {}\n", p[i].display());
    let script = format!(
        "cmd workbench.action.chat.open\n{}{}{}settle\n{}\
         cmd workbench.action.chat.selectAgent\nwait-for 5000 /dropdown != null\nsettle\n{}key escape\nsettle\n\
         {}{}{}{}{GATE_UP}{}advance 500\nclick-at /modal/rects/0\nsettle\n{}{WAIT_READY}{}\
         {BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/toasted == true\nsettle\n{}\
         click-toast Show chat\nsettle\n{BLUR}chat-term-send y\nwait-for 20000 /agent/terminal/chats/0/notice == \"hello\"\nwait-for 20000 /agent/terminal/chats/0/toasted == true\nsettle\n{}\
         focus\nsettle\n{HISTORY_TAB}{}click-at /chat/historyTab/filter/rect\nsettle\n{}key escape\nsettle\n\
         cmd agent.test.history {{\"do\": \"deleteDialog\", \"agent\": \"term:fake\", \"of\": \"firstTerminal\", \"title\": \"A chat\"}}\nwait-for 5000 /modal != null\nsettle\n{}advance 500\nclick-at /modal/rects/1\nsettle\n\
         cmd agent.test.history {{\"do\": \"open\", \"agent\": \"term:fake\", \"of\": \"firstTerminal\"}}\nsettle\n{BLUR}chat-term-send z\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n{}\
         focus\nsettle\ncmd workbench.action.chat.newChat {{\"agent\": \"claude-code\"}}\nsettle\n{}{}{}{}{GATE_START}{}{}",
        resolved(0),
        resolved(1),
        resolved(2),
        dump(0),
        dump(1),
        pick("term:fake"),
        dialog_up("Fake CLI"),
        dump(2),
        read_and_start(),
        dump(3),
        running(0),
        dump(4),
        dump(5),
        dump(6),
        dump(7),
        dump(8),
        dump(9),
        dump(10),
        pick("term:claude-work"),
        dialog_up("Claude (work)"),
        dump(11),
        read_and_start(),
        running(1),
        dump(12),
    );
    run(&e, &script);
    let dumps: Vec<Value> = p.iter().map(|f| read_dump(f)).collect();
    // each surface was there when its dump was taken
    let at = |i: usize| &dumps[i];
    // Select Agent... is the agent menu, a dropdown at the + button, not the Quick Pick
    // Not just "three rows" any more: the rows of the three old definitions
    // are in the menu and each label carries "(terminal"
    let menu_labels: Vec<String> = at(1)["dropdown"]["rows"].as_array().map(|r| r.iter().filter_map(|x| x["label"].as_str().map(str::to_string)).collect()).unwrap_or_default();
    for name in ["Fake CLI", "Codex CLI", "Claude (work)"] {
        assert!(menu_labels.iter().any(|l| l.contains(name) && l.contains("(terminal")), "the menu has no \"{name} (terminal...\" row: {menu_labels:?}");
    }
    assert_eq!(at(2)["modal"]["message"], TITLE);
    assert!(at(3)["modal"]["message"].as_str().unwrap().contains("Ferrum does not know which files"), "{}", at(3)["modal"]);
    assert!(at(3)["modal"]["summary"]["details"][0]["text"].as_str().is_some_and(|s| s.starts_with("A terminal agent runs")), "the statement is the gate list's first row: {}", at(3)["modal"]["summary"]);
    assert!(at(4)["chat"]["terminal"]["strip"]["name"] == NAME, "the strip: {}", at(4)["chat"]);
    assert_eq!(term_toasts(at(5))[0]["message"], format!("{NAME} is waiting for you"));
    assert!(at(5)["status"].as_array().unwrap().iter().any(|s| s == &json!(format!("{NAME}: waiting for you"))), "the status item: {}", at(5)["status"]);
    assert_eq!(term_toasts(at(6))[0]["message"], format!("{NAME} says: \"hello\""));
    assert!(at(7)["chat"]["historyTab"]["rows"].as_array().is_some_and(|r| !r.is_empty()), "the History tab: {}", at(7)["chat"]["historyTab"]);
    assert!(!at(8)["dropdown"].is_null(), "the History filter's dropdown: {}", at(8)["chat"]["historyTab"]["filter"]);
    assert_eq!(at(9)["modal"]["message"], format!("{NAME} is still running in this chat. Stop it and delete the chat?"));
    assert_eq!(at(10)["chat"]["terminal"]["banner"]["text"], format!("{NAME} exited with code 3."));
    assert!(term_toasts(at(10)).iter().any(|t| t["message"] == format!("{NAME} exited with code 3")), "{}", at(10)["toasts"]);
    assert_eq!(at(11)["modal"]["message"], "Start Claude (work) (terminal agent) in this folder?");
    // Agent Mode: the nav's rows (label, tooltip, title beside the mark)
    let e2 = env();
    let painted = e2.dir.path().join("nav.json");
    let am = run_agent_mode(&e2, &format!("{}move-to /agentMode/nav/sections/0/rows/0/rect\nwait 700\nsettle\n", open()));
    let _ = painted;
    assert!(am["agentMode"]["nav"]["sections"][0]["rows"][0]["label"].as_str().is_some_and(|l| l.contains("(terminal")), "{}", am["agentMode"]["nav"]);
    let mut seen = 0;
    for (i, v) in dumps.iter().chain(std::iter::once(&am)).enumerate() {
        let bare = bare_names(v);
        assert!(bare.is_empty(), "dump {i} ({}) prints a name bare:\n{}", names.get(i).unwrap_or(&"agentMode"), bare.join("\n"));
        marks_are_ferrums(v, "", &mut seen);
    }
    assert!(seen >= 10, "the walk saw {seen} terminal marks");
}

// ---------------------------------------------------------------- the Vault and the bridge

/// The fake `claude` on the world's own `PATH` folder (`e.bin`, first on the editor's `PATH`),
/// playing `turns`. Fails the test before anything is started unless `claude` resolves there: the
/// real `claude` of this machine must never run.
fn claude_on_path(e: &Env, turns: Value) {
    std::os::unix::fs::symlink(agent_vault_env::FAKE_CLAUDE, e.bin.join("claude")).unwrap();
    std::fs::write(e.bin.join("claude.json"), json!({"turns": turns}).to_string()).unwrap();
    let path = test_path(e);
    let first = path.split(':').map(PathBuf::from).find(|d| d.join("claude").exists());
    assert_eq!(first.as_deref(), Some(e.bin.as_path()), "`claude` must resolve inside the test's folder: PATH={path}");
    assert!(path.split(':').all(|d| d == e.bin.to_string_lossy() || d == "/usr/bin" || d == "/bin"), "the editor's PATH is the test's own: {path}");
    assert!(std::fs::canonicalize(e.bin.join("claude")).unwrap() == std::fs::canonicalize(agent_vault_env::FAKE_CLAUDE).unwrap());
}

/// The fake `claude`'s log lines (both its processes write the one log: by pid).
fn claude_log(e: &Env) -> Vec<Value> {
    std::fs::read_to_string(e.bin.join("claude.log")).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// Opens the chat and waits until Claude Code (the fake) is detected; one turn.
const CLAUDE_TURN: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\ncmd workbench.action.chat.submit {\"text\": \"go\"}\nwait-for 120000 /agent/conns/0/turns/0/running == false\nsettle\n";

/// The `catalogs` template on for the world's folder, key pair 1 stored (the canary in both halves).
fn seed_catalogs(e: &Env) {
    let (pk, sk) = agent_vault_env::canary(1);
    let k: &[(&str, &str)] = &[("public_key", &pk), ("secret_key", &sk)];
    agent_vault_env::seed_vault(&e.cfg, &[agent_vault_env::catalogs("http://127.0.0.1:9")], &[("catalogs/catalog/stage", k)], &[(&e.ws.to_string_lossy(), "catalogs")]);
}

/// No vault code in the terminal chats' modules ("no terminal-agent code calls
/// `vault::hub::servers_for` or anything of `ferrum-vault`"). The code outside their tests.
#[test]
fn the_terminal_chat_code_names_nothing_of_the_vault() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/agent/termchat");
    let mut n = 0;
    for f in std::fs::read_dir(&dir).unwrap() {
        let p = f.unwrap().path();
        let text = std::fs::read_to_string(&p).unwrap();
        let code = text.split("#[cfg(test)]").next().unwrap_or(&text);
        n += 1;
        for word in ["servers_for", "vault::", "ferrum_vault", "VAULT_URL_VAR", "hub::"] {
            assert!(!code.contains(word), "{} names {word}", p.display());
        }
    }
    assert!(n >= 6, "the walk read {n} files");
}

#[test]
fn the_vault_never_reaches_a_terminal_agent() {
    let e = env();
    seed_catalogs(&e);
    let d = e.dir.path();
    let (envf, argf, before) = (d.join("env"), d.join("args"), d.join("before.json"));
    set_script(&e, &format!("env-to {}\nargs-to {}\n{READY}read-key\n", envf.display(), argf.display()));
    let st = run(&e, &format!("{}cmd workbench.action.chat.open\nsettle\ndump-state {}\n{}{}{WAIT_READY}", agent_vault_env::unlock_lines(), before.display(), first_start_of(0, "fake", "Fake CLI", 0), WAIT_READY));
    let b = read_dump(&before);
    assert_eq!(st["vault"]["file"]["state"], "open", "the vault is unlocked: {}", st["vault"]["file"]);
    let hub = &st["vault"]["hub"];
    // nothing is attached for any chat (no built-in agent runs) and nothing changed with the start
    assert_eq!(hub["attached"], json!([]), "{hub}");
    assert_eq!(hub["local"], json!([]), "{hub}");
    assert_eq!(hub["calls"], 0, "{hub}");
    assert_eq!(hub["servers"], b["vault"]["hub"]["servers"], "the start changed what the hub offers: {hub}");
    assert_eq!(st["vault"]["endpoint"]["chats"], b["vault"]["endpoint"]["chats"], "{}", st["vault"]["endpoint"]);
    let n = agent_vault_env::needles(1, None);
    for (what, f) in [("the environment", &envf), ("the arguments", &argf)] {
        let bytes = std::fs::read(f).unwrap();
        assert_eq!(agent_vault_env::found(&bytes, &n), None, "{what} of the terminal child holds a form of the key");
    }
    assert!(!env_names(&std::fs::read_to_string(&envf).unwrap()).iter().any(|k| k.to_ascii_uppercase().starts_with("FERRUM_")));
    let screen = st["chat"]["terminal"]["screen"].as_str().unwrap_or_default();
    assert_eq!(agent_vault_env::found(screen.as_bytes(), &n), None, "the screen holds a form of the key");
    assert_eq!(agent_vault_env::found(st.to_string().as_bytes(), &n), None, "the dump holds a form of the key");
}

/// A second `claude`, defined as a terminal agent ("Claude (work)", command
/// `claude`: the fake on the test's PATH), while a built-in Claude Code chat with the Vault's hub
/// runs in the same window, gets nothing of the bridge: no bridge argument, no variable of
/// Ferrum's, no file Ferrum wrote for it, no hub attachment, no card.
#[test]
fn a_second_claude_as_a_terminal_agent_gets_nothing_of_the_bridge() {
    let e = env_with(json!([{"id": "claude2", "name": "Claude (work)", "command": "claude"}]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    claude_on_path(&e, json!([[{"text": "hi from the built-in"}]]));
    seed_catalogs(&e);
    let d = e.dir.path();
    let (a, b) = (d.join("a.json"), d.join("b.json"));
    let script = format!(
        "{}{CLAUDE_TURN}dump-state {}\nwait-for 60000 /agent/terminal/counts/changedOutside >= 1\n{}cmd workbench.action.chat.newChat {{\"agent\": \"claude-code\"}}\nsettle\n{}{}{}{}{GATE_START}{}wait 500\nsettle\ndump-state {}\n",
        agent_vault_env::unlock_lines(),
        a.display(),
        resolved(0),
        resolved(0),
        pick("term:claude2"),
        dialog_up("Claude (work)"),
        read_and_start(),
        running(0),
        b.display()
    );
    let listing = |dir: &Path| -> std::collections::BTreeSet<String> {
        let mut out = std::collections::BTreeSet::new();
        fn walk(d: &Path, root: &Path, out: &mut std::collections::BTreeSet<String>) {
            for x in std::fs::read_dir(d).into_iter().flatten().flatten() {
                let p = x.path();
                if p.is_dir() {
                    walk(&p, root, out);
                } else {
                    out.insert(p.strip_prefix(root).unwrap().to_string_lossy().into_owned());
                }
            }
        }
        walk(dir, dir, &mut out);
        out
    };
    let needles = format!("{CANARY};/k/");
    let (st, (ws_before, state_before)) = run_watching(&e, &script, &[("FAKE_CLAUDE_ENV_NEEDLES", &needles)], |over| {
        let end = Instant::now() + Duration::from_secs(240);
        while !a.exists() {
            assert!(!over(), "the run ended before the built-in's turn");
            assert!(Instant::now() < end, "the built-in's turn never ended");
            std::thread::sleep(Duration::from_millis(20));
        }
        // what was there before the terminal agent was started (the window waits for this)
        let before = (listing(&e.ws), listing(&e.state));
        // the handshake: a change of the list from outside (a second definition, of a program
        // that is nowhere; Claude (work) stays as it was), which the window notices before it
        // goes on
        std::fs::write(&e.user, json!({"ferrum.agent.terminalAgents": [{"id": "claude2", "name": "Claude (work)", "command": "claude"}, {"id": "later", "name": "Later CLI", "command": "not-on-any-path-xq"}], "ferrum.agent.defaultAgent": "claude-code"}).to_string()).unwrap();
        before
    });
    let (a, b) = (read_dump(&a), read_dump(&b));
    assert_eq!(a["vault"]["hub"]["attached"].as_array().map(Vec::len), Some(1), "the built-in chat has the hub: {}", a["vault"]["hub"]);
    let term = chats(&b).iter().find(|c| c["agent"] == "term:claude2").unwrap_or_else(|| panic!("{}", b["agent"]["terminal"])).clone();
    let pid = term["pid"].as_u64().unwrap_or_else(|| panic!("no pid: {term}"));
    // the terminal child's own log lines (the built-in's process logs to the same file)
    let log = claude_log(&e);
    let mine: Vec<&Value> = log.iter().filter(|l| l["pid"].as_u64() == Some(pid)).collect();
    let argv = mine.iter().find_map(|l| l.get("argv")).unwrap_or_else(|| panic!("the terminal child did not log its start ({} lines)", log.len()));
    assert_eq!(argv, &json!([]), "the terminal child's arguments are its definition's (none)");
    for flag in ["--mcp-config", "--permission-prompt-tool", "--settings", "--session-id", "--resume", "--strict-mcp-config", "--setting-sources", "--input-format"] {
        assert!(!argv.to_string().contains(flag), "{flag} reached the terminal child");
    }
    let names = mine.iter().find_map(|l| l.get("env_names")).and_then(Value::as_array).expect("its environment's names");
    let ferrum_names: Vec<&Value> = names.iter().filter(|n| n.as_str().is_some_and(|n| n.to_ascii_uppercase().starts_with("FERRUM_"))).collect();
    assert!(ferrum_names.is_empty(), "a variable of Ferrum's reached the terminal child: {ferrum_names:?}");
    assert_eq!(mine.iter().find_map(|l| l.get("env_needles")), Some(&json!([false, false])), "a value of the Vault reached the terminal child");
    // the built-in Claude Code process did get the bridge (the comparison means something)
    let builtin = log.iter().filter_map(|l| l.get("argv")).find(|a| a.to_string().contains("--input-format")).expect("the built-in's start");
    assert!(builtin.to_string().contains("--session-id") || builtin.to_string().contains("--resume"), "{builtin}");
    // no file was written for it: the folder as it was; nothing new in the state folder but the
    // approval record and the history the start itself writes
    assert_eq!(listing(&e.ws), ws_before, "a file appeared in the folder");
    let state_after = listing(&e.state);
    let new: Vec<&String> = state_after.difference(&state_before).collect();
    let expected = ["terminal-agents.json", "chat-history.json", "ui-state.json"];
    assert!(new.iter().all(|f| expected.contains(&f.as_str())), "new files in the state folder: {new:?}");
    // the hub: nothing attached for it, the counts unchanged; no card
    let hub_a = &a["vault"]["hub"];
    let hub_b = &b["vault"]["hub"];
    assert_eq!(hub_b["attached"], hub_a["attached"], "{hub_b}");
    assert_eq!(hub_b["servers"], hub_a["servers"]);
    assert_eq!(hub_b["calls"], 0);
    assert_eq!(hub_b["cards"], hub_a["cards"]);
    assert!(!hub_b["attached"].to_string().contains(term["id"].as_str().unwrap()));
    assert_eq!(b["agent"]["cards"], json!([]), "{}", b["agent"]["cards"]);
    assert_eq!(st["agent"]["terminal"]["chats"].as_array().unwrap().len(), 1);
}

/// The Vault's local address never reaches a terminal agent: not the one a
/// built-in agent got for its quick key, not the one Ferrum itself was started with.
#[test]
fn the_vault_address_never_reaches_a_terminal_agent() {
    use ferrum_vault::model::Auth;
    let e = env_with(Value::Null, json!({"ferrum.agent.defaultAgent": "claude-code"}));
    claude_on_path(&e, json!([[{"text": "hi"}]]));
    let key = agent_vault_env::canary(1).0;
    let quick = ferrum_vault::model::quick_template("staging-api", "http://127.0.0.1:9/api", Auth::Bearer { token: "token".into() }, true).expect("a quick template");
    let keys: &[(&str, &[(&str, &str)])] = &[("staging-api/default", &[("token", key.as_str())])];
    agent_vault_env::seed_vault(&e.cfg, &[quick], keys, &[(&e.ws.to_string_lossy(), "staging-api")]);
    let d = e.dir.path();
    let (envf, urls) = (d.join("env"), d.join("vault-url.txt"));
    let def = agent_def(&e, "fake", "Fake CLI", &format!("env-to {}\n{READY}read-key\n", envf.display()), &[], json!({}));
    write_agents(&e, json!([def]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    let inherited = format!("http://127.0.0.1:9/k/{CANARY}-vault");
    let st = run_args(
        &e,
        &format!("{}{CLAUDE_TURN}cmd workbench.action.chat.newChat {{\"agent\": \"claude-code\"}}\nsettle\n{}{WAIT_READY}", agent_vault_env::unlock_lines(), first_start_of(0, "fake", "Fake CLI", 0)),
        &[],
        &[("FERRUM_VAULT_URL", &inherited), ("Ferrum_Vault_Url", &inherited), ("FAKE_CLAUDE_VAULT_URL_OUT", &urls.to_string_lossy())],
    );
    // the built-in agent got an address of its own (the endpoint was live)
    let given = std::fs::read_to_string(&urls).unwrap_or_default();
    let tokens: Vec<String> = given.lines().filter_map(|u| u.rsplit_once("/k/").map(|(_, t)| t.to_string())).collect();
    assert!(!tokens.is_empty() && tokens.iter().all(|t| !t.contains(CANARY)), "the built-in agent had its own address: {}", st["vault"]["endpoint"]);
    let text = wait_file(&envf).expect("the terminal child's environment");
    assert!(!env_names(&text).iter().any(|k| k.eq_ignore_ascii_case("FERRUM_VAULT_URL")), "the address's name reached the terminal child");
    assert!(!text.contains("/k/"), "an address of the endpoint reached the terminal child");
    assert!(!text.contains(CANARY), "the inherited address reached the terminal child");
    for t in &tokens {
        assert!(!text.contains(t.as_str()), "the built-in's token reached the terminal child");
    }
}

// ---------------------------------------------------------------- the log, dumps, toasts, errors

/// No `env` value in a log line (trace level), a dump, a toast or an error. The
/// first-run dialog's rows are the one place a value is shown (excluded by their pointer).
#[test]
fn no_env_value_in_any_dump_log_toast_or_error() {
    let e = env();
    let secret = format!("{CANARY}-env");
    let fake = agent_def(&e, "fake", "Fake CLI", &format!("{READY}read-key\nbell\nread-key\nexit 3\n"), &[], json!({"FAKE_SECRET": format!("{secret}-1"), "HTTPS_PROXY": format!("http://{secret}-2:3128")}));
    let refused = json!({"id": "loader", "name": "Loader CLI", "command": FAKE_TERM, "env": {"LD_PRELOAD": format!("/tmp/{secret}-3.so"), "X_TOKEN": format!("{secret}-4")}});
    let gone = json!({"id": "gone", "name": "Gone CLI", "command": "not-on-any-path-xq", "env": {"X_TOKEN": format!("{secret}-5")}});
    write_agents(&e, json!([fake, refused, gone]), json!({}));
    let d = e.dir.path();
    let p: Vec<PathBuf> = ["dialog", "running", "toast", "gone"].iter().map(|n| d.join(format!("{n}.json"))).collect();
    let (st, log) = run_logged(
        &e,
        &format!(
            "cmd workbench.action.chat.open\n{}{}{}{TITLE_UP}dump-state {}\n{}{GATE_START}{}{WAIT_READY}dump-state {}\n{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/toasted == true\nsettle\ndump-state {}\nchat-term-send y\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\nfocus\nsettle\ncmd workbench.action.chat.newChat {{\"agent\": \"claude-code\"}}\nsettle\n{}wait-for 20000 /agent/terminal/chats/1/state == \"ended\"\nsettle\ndump-state {}\n",
            resolved(0),
            resolved(1),
            pick("term:fake"),
            p[0].display(),
            read_and_start(),
            running(0),
            p[1].display(),
            p[2].display(),
            pick("term:gone"),
            p[3].display()
        ),
        &[],
        &[("FERRUM_LOG", "trace")],
    );
    // the values were there to leak: the dialog shows them, the child has them
    let dialog = read_dump(&p[0]);
    assert!(dialog["modal"]["summary"]["details"].to_string().contains(&format!("{secret}-1")), "the dialog shows the value");
    assert_eq!(st["agent"]["terminal"]["rejected"].as_array().map(Vec::len), Some(1), "{}", st["agent"]["terminal"]["rejected"]);
    assert!(chats(&st)[1]["error"].as_str().is_some_and(|x| !x.is_empty()), "the start that failed says why: {}", chats(&st)[1]);
    for (i, f) in p.iter().enumerate() {
        let v = read_dump(f);
        let at = holding(&v, CANARY, &["/modal/summary/details"]);
        assert!(at.is_empty(), "dump {i} holds a value at {at:?}");
    }
    assert!(holding(&st, CANARY, &[]).is_empty(), "the last dump holds a value at {:?}", holding(&st, CANARY, &[]));
    assert!(log.lines().count() > 20, "the trace log was written");
    assert!(log.contains("TRACE ferrum::workbench::paint: paint"), "a positive control: the editor's trace lines are in the log");
    assert!(!log.contains(CANARY), "the log holds an environment value");
}

/// What a program prints, notifies or sets as its title never reaches the log,
/// at trace level: the parser's own logs (an unhandled OSC is logged by `vte` with its payload,
/// each byte quoted) are capped at warnings.
#[test]
fn no_terminal_text_in_the_log() {
    let e = env();
    let s = format!("{CANARY}-screen");
    set_script(
        &e,
        &format!(
            "{READY}read-key\nprint {s}-printed\\n\nosc 9;{s}-9\nosc 777;notify;{s}-777t;{s}-777b\nosc-st 99;i=1;{s}-99\ntitle {s}-title\nosc 1337;File={s}-unhandled\nosc 52;c;?\nprint \\eP{s}-dcs\\e\\\\\nprint \\e_{s}-apc\\e\\\\\nprint \\e[999;{s}z\nosc 9;log-done\nread-key\n"
        ),
    );
    let (st, log) = run_logged(&e, &format!("{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/notice == \"log-done\"\nsettle\nfocus\nsettle\n", open()), &[], &[("FERRUM_LOG", "trace")]);
    assert!(st["chat"]["terminal"]["screen"].as_str().unwrap_or_default().contains(&format!("{s}-printed")), "the program printed");
    assert!(log.lines().count() > 20, "the trace log was written");
    assert!(log.contains("TRACE ferrum::workbench::paint: paint"), "a positive control: the editor's trace lines are in the log");
    // the plain text, and `vte`'s form of it (each byte as a quoted character)
    let quoted: String = CANARY.chars().map(|c| format!("{c:?}")).collect();
    assert!(!log.contains(CANARY), "the log holds the program's text");
    assert!(!log.contains(&quoted), "the log holds the program's text, as the parser quotes it");
}

// ---------------------------------------------------------------- the feature switch, every route

/// A past terminal chat of the world's folder in the index (no program runs for it).
fn past_chat(e: &Env) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let entry = json!({"folder": e.ws.to_string_lossy(), "agent": "term:fake", "agentName": "Fake CLI", "id": "t-00000000000000c1", "title": "Earlier", "created": now - 60_000, "updated": now - 60_000});
    std::fs::write(e.state.join("chat-history.json"), json!({"version": 1, "entries": [entry], "hidden": [], "cleared": {}, "open": {}}).to_string()).unwrap();
}

/// Nothing of a terminal agent happened: no process (the fake's mark), no first-run dialog, no
/// gate question, no resolution or detection job, no scratch folder.
fn nothing_of_a_terminal_agent(st: &Value, mark: &Path, e: &Env, what: &str) {
    let t = &st["agent"]["terminal"];
    assert!(!mark.exists(), "{what}: a terminal agent ran");
    assert_eq!(t["counts"]["spawns"], 0, "{what}: {t}");
    assert_eq!(t["counts"]["startResolves"], 0, "{what}: {t}");
    assert_eq!(t["counts"]["resolveJobs"], 0, "{what}: a detection job ran: {t}");
    assert_eq!(t["agents"], json!([]), "{what}: {t}");
    assert_eq!(t["confirm"]["shown"], 0, "{what}: the first-run dialog: {}", t["confirm"]);
    assert_eq!(t["confirm"]["dialog"], Value::Null, "{what}: {t}");
    assert!(st["modal"].is_null(), "{what}: {}", st["modal"]);
    let scratch: Vec<_> = std::fs::read_dir(&e.scratch).map(|d| d.flatten().map(|x| x.path()).collect()).unwrap_or_default();
    assert!(scratch.is_empty(), "{what}: a scratch folder was made: {scratch:?}");
}

/// With the feature off (its own switch, or Agents off) and
/// definitions and a past chat present, no command of this plan by id, the palette, a click on the
/// past chat, Agent Mode's new chat (no scratch folder either), `ferrum.features.enable` while
/// Agents is off, or a rewrite of the settings from outside starts anything, shows the first-run
/// dialog or the gate, or resolves a program. With the feature off, Claude Code (the fake) still
/// answers in the same window.
#[test]
fn with_the_feature_off_no_route_starts_a_terminal_agent() {
    let tries: String = PLAN_COMMANDS.iter().map(|c| format!("try-cmd {c}\ntry-cmd {c} {{\"continue\": true}}\n")).collect();
    let palette = "cmd workbench.action.showCommands\nwait-for 5000 /quickInput != null\ntext terminal agent\nsettle\n";
    for (label, off) in [("feature off", json!({"ferrum.features.terminalAgents": false})), ("agents off", json!({"ferrum.features.agents": false}))] {
        let e = env_with(Value::Null, off.clone());
        let mark = e.dir.path().join("mark");
        set_script(&e, &format!("mark {}\nread-key\n", mark.display()));
        past_chat(&e);
        let mut settings = json!({"ferrum.agent.terminalAgents": [fake_agent(&e.fake_script)], "ferrum.agent.defaultAgent": "claude-code"});
        for (k, v) in off.as_object().unwrap() {
            settings[k] = v.clone();
        }
        let agents_on = label == "feature off";
        if agents_on {
            claude_on_path(&e, json!([[{"text": "claude still answers"}]]));
        }
        std::fs::write(&e.user, settings.to_string()).unwrap();
        // a rewrite from outside: another definition
        let mut rewritten = settings.clone();
        rewritten["ferrum.agent.terminalAgents"] = json!([fake_agent(&e.fake_script), {"id": "other", "name": "Other CLI", "command": FAKE_TERM, "args": [e.fake_script.to_string_lossy()]}]);
        let pal = e.dir.path().join("palette.json");
        // `ferrum.features.enable` of the terminal agents while Agents is off (with Agents on, it
        // is the user's own way to turn the feature on)
        let enable = if agents_on { "" } else { "cmd ferrum.features.enable {\"id\": \"terminalAgents\"}\nsettle\n" };
        // the chat view and its History tab: the past chat clicked, the agent picked (with Agents
        // off there is no chat view: its commands are tried, and Agent Mode's new chat)
        let chat_view = if agents_on {
            format!("cmd workbench.action.chat.open\nsettle\n{HISTORY_TAB}click-at /chat/historyTab/rows/0/rect\nsettle\n{}", pick("term:fake"))
        } else {
            "try-cmd workbench.action.chat.open\nsettle\ntry-cmd agent.test.welcome {\"do\": \"pick\", \"agent\": \"term:fake\"}\ntry-cmd ferrum.agentMode.newChatNoProject\nsettle\n".to_string()
        };
        let ide = format!(
            "settle\n{tries}{palette}dump-state {}\nkey escape\nsettle\n{chat_view}{enable}write-file {} {}\nwait 800\nsettle\n{tries}wait 500\nsettle\n",
            pal.display(),
            e.user.display(),
            rewritten
        );
        let tail = if agents_on { format!("cmd workbench.action.chat.newChat {{\"agent\": \"claude-code\"}}\nsettle\n{CLAUDE_TURN}") } else { String::new() };
        let st = run(&e, &format!("{ide}{tail}"));
        nothing_of_a_terminal_agent(&st, &mark, &e, label);
        let items = read_dump(&pal)["quickInput"]["items"].to_string();
        for c in ["Add Terminal Agent", "Manage Terminal Agents", "Start Again", "Stop Terminal Agent", "Stop Terminal", "Start Terminal Again", "Show Terminal Chat"] {
            assert!(!items.contains(c), "{label}: the palette offers {c}: {items}");
        }
        assert_eq!(st["features"]["terminalAgents"]["on"], false, "{label}: {}", st["features"]["terminalAgents"]);
        if agents_on {
            let conns = st["agent"]["conns"].to_string();
            assert!(conns.contains("claude still answers"), "{label}: Claude Code answered in the same window: {}", st["agent"]["conns"]);
        }
        if !agents_on {
            continue;
        }
        // Agent Mode: the past chat's row clicked, a new chat (no project) picked, the commands
        let am = run_agent_mode(
            &e,
            &format!(
                "settle\n{tries}wait-for 20000 /agentMode/nav/totalRows >= 1\nsettle\nclick-at /agentMode/nav/sections/0/rows/0/rect\nsettle\ncmd ferrum.agentMode.newChatNoProject\nsettle\ncmd workbench.action.chat.open\nsettle\n{}wait 500\nsettle\n",
                pick("term:fake")
            ),
        );
        nothing_of_a_terminal_agent(&am, &mark, &e, &format!("{label}, Agent Mode"));
    }
}

// ---------------------------------------------------------------- Ferrum killed

/// Starts the editor on `script` without waiting for it (the test kills it): the child, with the
/// cleared environment of `term_env::run_raw`.
#[cfg(target_os = "linux")]
struct Editor(std::process::Child);

#[cfg(target_os = "linux")]
impl Drop for Editor {
    fn drop(&mut self) {
        // only the process this test started, by its own pid
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(target_os = "linux")]
fn spawn_editor(e: &Env, script: &str) -> Editor {
    let path = e.dir.path().join("kill-script.txt");
    std::fs::write(&path, script).unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--script").arg(&path).arg(&e.ws);
    cmd.env_clear()
        .env("PATH", test_path(e))
        .env("HOME", &e.home)
        .env("USERPROFILE", &e.home)
        .env("LANG", "C.UTF-8")
        .env("SHELL", "/bin/sh")
        .env("XDG_CONFIG_HOME", e.dir.path().join("xdg-config"))
        .env("XDG_DATA_HOME", e.dir.path().join("xdg"))
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", &e.state)
        .env("FERRUM_SCRATCH_DIR", &e.scratch)
        .env("FERRUM_LOG", "warn")
        .env("FERRUM_ROUTINES_OS_LOG", e.dir.path().join("os.log"));
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    Editor(cmd.spawn().expect("the editor"))
}

/// The program (`before`, then it writes its pid, then `after`) running in a chat of an editor
/// the test started; the editor is killed with SIGKILL (by its own pid); the program's pid is
/// gone within 2 s.
#[cfg(target_os = "linux")]
fn killed_editor_ends(before: &str, after: &str) {
    let e = env();
    let pidf = e.dir.path().join("pid");
    set_script(&e, &format!("{before}pid-to {}\n{after}", pidf.display()));
    let mut ed = spawn_editor(&e, &format!("{}wait 120000\n", open()));
    let end = Instant::now() + Duration::from_secs(120);
    let pid: u32 = loop {
        if let Ok(s) = std::fs::read_to_string(&pidf)
            && let Ok(p) = s.trim().parse()
        {
            break p;
        }
        assert!(ed.0.try_wait().unwrap().is_none(), "the editor ended before the program started");
        assert!(Instant::now() < end, "the program never started");
        std::thread::sleep(Duration::from_millis(10));
    };
    // the program is the chat's (started with the watcher in place) and alive
    assert!(!pid_gone(pid, Duration::from_millis(300)), "the program ended by itself");
    ed.0.kill().expect("SIGKILL the editor");
    let _ = ed.0.wait();
    assert!(pid_gone(pid, Duration::from_secs(2)), "the program outlived the killed editor by 2 s");
}

#[cfg(target_os = "linux")]
#[test]
fn killing_ferrum_ends_a_cooperative_program() {
    // it ends on the hangup
    killed_editor_ends("", "wait-hup\nexit 0\n");
}

#[cfg(target_os = "linux")]
#[test]
fn killing_ferrum_ends_a_program_that_ignores_hangup() {
    // the hangup is caught and changes nothing: it runs on
    killed_editor_ends("ignore-hup\n", "block\n");
}

// ---------------------------------------------------------------- input into a chat

/// A paste into a chat whose program exited reaches no program: not the exited one, and not the
/// one Continue starts afterwards (its first byte is what the user typed then).
#[test]
fn a_paste_into_an_exited_chat_reaches_no_program() {
    let e = env();
    let got = e.dir.path().join("first-byte");
    let second = script_file(&e, &format!("{READY}read-bytes 1 {}\nread-key\n", got.display()));
    set_script(&e, "exit 3\n");
    let agent = json!({"id": "fake", "name": "Fake CLI", "command": FAKE_TERM, "args": [e.fake_script.to_string_lossy()], "resumeArgs": [second.to_string_lossy()]});
    write_agents(&e, json!([agent]), json!({}));
    let st = run(
        &e,
        &format!(
            "{}clipboard-text {CANARY}-paste\ncmd workbench.action.terminal.paste\nsettle\nchat-term-send typed-after-exit\nsettle\nadvance 500\nclick-at /chat/terminal/banner/continue\nsettle\nwait-for 20000 /agent/terminal/counts/spawns >= 2\n{WAIT_READY}chat-term-send Q\nsettle\n",
            open_until("exited")
        ),
    );
    assert_eq!(chats(&st)[0]["resumed"], true, "{}", st["agent"]["terminal"]);
    assert_eq!(bytes_of(&got), "51", "the new program's first byte is the one typed for it");
}

/// Mouse reporting in a chat: a press inside the terminal and its release outside it are both
/// reported to the program (as `terminal::mouse_reporting_pairs_press_and_release` pins for the panel).
#[test]
fn mouse_reporting_in_a_chat_pairs_press_and_release() {
    let steps = |got: &Path| format!("print \\e[?1000h\\e[?1006h\n{READY}read-bytes 40 {}\nread-key\n", got.display());
    let g = {
        let e = env();
        set_script(&e, &steps(&e.dir.path().join("unused")));
        grid_of(&e, &format!("{}{WAIT_READY}", open()))
    };
    let e = env();
    let got = e.dir.path().join("mouse");
    set_script(&e, &steps(&got));
    let (x, y_in, y_out) = (g.0 + g.2 * 5.5, g.1 + g.3 * 3.5, g.1 - 20.0);
    run(&e, &format!("{}{WAIT_READY}mousedown {x} {y_in}\nmouseup {x} {y_out}\nsettle\nchat-term-send {}\nsettle\n", open(), "Z".repeat(40)));
    let h = bytes_of(&got);
    let bytes: Vec<u8> = (0..h.len() / 2).map(|i| u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).unwrap()).collect();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let events: Vec<&str> = text.trim_end_matches('Z').split('\u{1b}').filter(|s| !s.is_empty()).collect();
    assert_eq!(events.len(), 2, "{text:?}");
    assert!(events[0].starts_with("[<0;6;4") && events[0].ends_with('M'), "the press: {text:?}");
    assert!(events[1].starts_with("[<0;") && events[1].ends_with('m'), "the release: {text:?}");
}

/// A synchronized update left open (`CSI ? 2026 h`), then an OSC 9, then the
/// exit: one notification, and the screen shows what was printed inside the update.
#[test]
fn a_synchronized_update_then_a_notification_then_the_exit_gives_one_notification() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\nprint \\e[?2026h\nprint inside-sync\\n\nosc 9;sync-note\nexit 0\n"));
    let st = run(&e, &format!("{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\nwait 300\nsettle\n", open()));
    let c = &chats(&st)[0];
    assert_eq!(c["notice"], "sync-note", "{c}");
    // the chat's one toast: the exit's, which replaced the message's (one toast per chat)
    let toasts = term_toasts(&st);
    assert_eq!(toasts.len(), 1, "{}", st["toasts"]);
    assert_eq!(toasts[0]["message"], format!("{NAME} exited"), "{}", st["toasts"]);
    let screen = st["chat"]["terminal"]["screen"].as_str().unwrap_or_default();
    assert!(screen.contains("inside-sync"), "{screen:?}");
}

/// An OSC 7 with more than 15 separators (and an OSC 9 with as many) in a
/// chat: nothing of it is the chat's folder or name, the chat goes on, the next message arrives.
#[test]
fn an_osc_7_with_many_separators_changes_nothing_in_a_chat() {
    let e = env();
    let many: String = (0..24).map(|i| format!(";p{i}")).collect();
    set_script(&e, &format!("{READY}read-key\nosc 7;file:///etc{many}\nosc 9;first{many}\nosc 9;after-many\nprint still-here\\n\nread-key\n"));
    let st = run(&e, &format!("{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/notice == \"after-many\"\nsettle\n", open()));
    let c = &chats(&st)[0];
    assert_eq!(c["state"], "running", "{c}");
    assert!(st["chat"]["terminal"]["screen"].as_str().unwrap_or_default().contains("still-here"));
    // the long OSC 9 was a message too, cut where the emulator cuts its parameters (16)
    let says: Vec<String> = term_toasts(&st).iter().filter_map(|t| t["message"].as_str().map(str::to_string)).collect();
    assert!(says.iter().all(|m| !m.contains("p15") && !m.contains("p23")), "{says:?}");
    assert!(holding(&st, "/etc", &[]).is_empty(), "the folder of an OSC 7 reached the dump: {:?}", holding(&st, "/etc", &[]));
}

/// The peak resident memory of process `pid` in KiB.
#[cfg(target_os = "linux")]
fn peak_kib(pid: u32) -> u64 {
    let s = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    s.lines().find_map(|l| l.strip_prefix("VmHWM:")).and_then(|v| v.trim().trim_end_matches("kB").trim().parse().ok()).expect("VmHWM")
}

/// An OSC that never ends (96 MiB of one parameter) does not grow the
/// editor's memory with it; the terminal goes on afterwards (text, then a message).
#[cfg(target_os = "linux")]
#[test]
fn an_endless_unterminated_osc_does_not_grow_the_editors_memory() {
    let e = env();
    let (pidf, done) = (e.dir.path().join("pid"), e.dir.path().join("flooded"));
    set_script(
        &e,
        &format!("pid-to {}\n{READY}read-key\nprint \\e]9;\nflood 12000 print {}\nprint \\a\nmark {}\nprint after-osc\\n\nosc 9;after-flood\nblock\n", pidf.display(), "A".repeat(8192), done.display()),
    );
    let ed = spawn_editor(&e, &format!("{}{WAIT_READY}wait 1500\nchat-term-send x\nwait-for 120000 /agent/terminal/chats/0/notice == \"after-flood\"\nsettle\nwait 120000\n", open()));
    let editor = ed.0.id();
    let end = Instant::now() + Duration::from_secs(60);
    while !pidf.exists() {
        assert!(Instant::now() < end, "the program never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(1000));
    let before = peak_kib(editor);
    let end = Instant::now() + Duration::from_secs(180);
    while !done.exists() {
        assert!(Instant::now() < end, "the flood never ended");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(1500));
    let after = peak_kib(editor);
    eprintln!("an unterminated OSC of 96 MiB: the editor's peak memory {before} KiB -> {after} KiB");
    assert!(after < before + 32 * 1024, "the editor's peak memory grew by {} KiB with the OSC", after - before);
    drop(ed);
}

// ---------------------------------------------------------------- the add form

/// Nothing typed in the add form reaches the log (trace level); a value
/// typed into its arguments appears only where the spec allows it: the first-run dialog's rows,
/// the settings file, the child's arguments (and the definition as data).
#[test]
fn what_is_typed_in_the_add_form_reaches_only_the_settings_the_dialog_and_the_child() {
    let e = env();
    let d = e.dir.path();
    let (argf, dialog) = (d.join("args"), d.join("dialog.json"));
    let script = script_file(&e, &format!("args-to {}\n{READY}read-key\n", argf.display()));
    let typed = format!("--token={CANARY}-form");
    let (st, log) = run_logged(
        &e,
        &format!(
            "cmd workbench.action.chat.open\nsettle\ncmd workbench.action.chat.addTerminalAgent\nsettle\n{}{}{}click-at /chat/addTerminalAgent/buttons/1/rect\nsettle\n{}dump-state {}\n{}{GATE_START}wait-for 60000 /agent/terminal/chats/0/state == \"running\"\nsettle\n{WAIT_READY}",
            fill(0, "Typed CLI"),
            fill(1, FAKE_TERM),
            fill(2, &format!("{} {typed}", script.display())),
            dialog_up("Typed CLI"),
            dialog.display(),
            read_and_start()
        ),
        &[],
        &[("FERRUM_LOG", "trace")],
    );
    assert!(log.lines().count() > 20, "the trace log was written");
    assert!(log.contains("TRACE ferrum::workbench::paint: paint"), "a positive control: the editor's trace lines are in the log");
    assert!(!log.contains(CANARY), "the log holds what was typed in the form");
    assert!(std::fs::read_to_string(&e.user).unwrap().contains(&typed), "the settings file holds the arguments");
    assert!(bytes_of(&argf).lines().any(|l| l == typed), "the child got the argument");
    let dl = read_dump(&dialog);
    assert!(dl["modal"]["summary"]["details"].to_string().contains(&typed), "the dialog shows it");
    // the dialog's rows: its list and its text (`/modal/detail`: the statement, then the same rows)
    let skip = ["/modal/summary/details", "/modal/detail", "/agent/terminal/agents/"];
    assert!(dl["modal"]["detail"].as_str().is_some_and(|d| d.starts_with("A terminal agent runs")), "{}", dl["modal"]["detail"]);
    assert!(holding(&dl, CANARY, &skip).is_empty(), "the dialog's dump holds it at {:?}", holding(&dl, CANARY, &skip));
    assert!(holding(&st, CANARY, &skip).is_empty(), "the dump holds it at {:?}", holding(&st, CANARY, &skip));
}

/// Fill field `i` of the add form with `text`.
fn fill(i: usize, text: &str) -> String {
    format!("click-at /chat/addTerminalAgent/fields/{i}/rect\nsettle\nkey ctrl+a\ntext {text}\nsettle\n")
}

// ---------------------------------------------------------------- remote

/// The remote world (`term_agents_remote.rs`'s test-direct host): the server binary started as a
/// child on this machine, the folder trusted on host "Ubuntu".
#[cfg(target_os = "linux")]
mod remote {
    use super::*;
    use std::process::Command;
    use std::sync::OnceLock;

    fn server_bin() -> PathBuf {
        static BIN: OnceLock<PathBuf> = OnceLock::new();
        BIN.get_or_init(|| {
            let p = PathBuf::from(env!("CARGO_BIN_EXE_ferrum")).with_file_name("ferrum-server");
            assert!(p.is_file(), "no server binary at {} (build -p ferrum-server first)", p.display());
            p
        })
        .clone()
    }

    /// Runs `script` in a remote window on the world's folder; the dump at its end.
    pub fn run_remote(e: &Env, script: &str) -> Value {
        run_remote_with(e, script, &[]).0
    }

    /// [`run_remote`] with more variables for the editor (and so for the server it starts); also
    /// the editor's output (its log, the server's lines in it as `server: ...`).
    pub fn run_remote_with(e: &Env, script: &str, extra: &[(&str, &str)]) -> (Value, String) {
        let key = format!("test+Ubuntu:{}", e.ws.display());
        ferrum::trust::record_key_to(&e.cfg.join("workspace-trust.json"), &key, ferrum::trust::identity_full(&e.ws), true, None).unwrap();
        let dump = e.dir.path().join("remote-dump.json");
        let sp = e.dir.path().join("remote-script.txt");
        std::fs::write(&sp, format!("wait-for 30000 /remote/state == \"connected\"\nwait-for 20000 /workspace != null\nsettle\n{script}dump-state {}\n", dump.display())).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
        cmd.arg("--no-render").arg("--script").arg(&sp).arg("--remote").arg("test+direct:Ubuntu").arg(&e.ws);
        cmd.env_clear()
            .env("PATH", test_path(e))
            .env("HOME", &e.home)
            .env("LANG", "C.UTF-8")
            .env("SHELL", "/bin/sh")
            .env("XDG_CONFIG_HOME", e.dir.path().join("xdg-config"))
            .env("XDG_DATA_HOME", e.dir.path().join("xdg"))
            .env("FERRUM_CONFIG_DIR", &e.cfg)
            .env("FERRUM_STATE_DIR", &e.state)
            .env("FERRUM_SCRATCH_DIR", &e.scratch)
            .env("FERRUM_LOG", "warn")
            .env("FERRUM_TEST_SERVER", server_bin());
        cmd.envs(extra.iter().copied());
        let out = term_env::common::output(&mut cmd);
        let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert_eq!(out.status.code(), Some(0), "the remote run failed (its output is not shown: it may hold the canary)");
        (read_dump(&dump), text)
    }

    /// The first start of the fake on the host: chat 0 running.
    pub fn start() -> String {
        format!(
            "cmd workbench.action.chat.open\nwait-for 30000 /agent/terminal/agents/0/state != \"checking\"\n{}wait-for 30000 /modal/message == \"{TITLE}\"\nsettle\n{}{GATE_START}wait-for 60000 /agent/terminal/chats/0/state == \"running\"\nsettle\n",
            pick("term:fake"),
            read_and_start()
        )
    }
}

/// The hostile program on a remote host is held as on this machine: an
/// OSC 52 write reaches no clipboard, a megabyte title is cut to 120 characters, a megabyte
/// message is dropped, the chat is the host's.
#[cfg(target_os = "linux")]
#[test]
fn on_a_remote_host_the_clipboard_and_the_title_stay_bounded() {
    let e = env();
    let got = e.dir.path().join("pasted");
    let payload = base64(format!("{CANARY}-remote-osc52").as_bytes());
    set_script(
        &e,
        &format!("{READY}osc 52;c;{payload}\nprint after-osc52\\n\nread-bytes 17 {}\nread-key\ntitle {}{CANARY}-tail\nosc 9;{}\nosc 9;small-after\nread-key\n", got.display(), "T".repeat(1 << 20), "N".repeat(1 << 20)),
    );
    let st = remote::run_remote(
        &e,
        &format!("clipboard-text the-old-clipboard\n{}{WAIT_READY}wait-for 20000 /chat/terminal/screen contains \"after-osc52\"\nsettle\ncmd workbench.action.terminal.paste\nsettle\n{BLUR}chat-term-send x\nwait-for 30000 /agent/terminal/chats/0/notice == \"small-after\"\nsettle\n", remote::start()),
    );
    assert_eq!(bytes_of(&got), hex("the-old-clipboard"), "the clipboard changed");
    // refused on the host, and said once for the chat (no client path writes a program's
    // clipboard: the refusal is what shows the host's terminal denied it)
    let told = st["notifications"].as_array().unwrap().iter().filter(|t| t.as_str().is_some_and(|t| t.contains("(OSC 52)"))).count();
    assert_eq!(told, 1, "{}", st["notifications"]);
    let c = &chats(&st)[0];
    assert_eq!(c["remote"], true, "{c}");
    let title = c["title"].as_str().unwrap_or_else(|| panic!("no title: {c}"));
    assert!(title.starts_with("TTT") && title.chars().count() == 120, "{} characters", title.chars().count());
    assert_eq!(term_toasts(&st).iter().filter(|t| t["message"].as_str().is_some_and(|m| m.contains("says"))).count(), 1, "{}", st["toasts"]);
    no_canary(&st);
}

/// A remote chat whose program floods titles, hidden with no list on screen,
/// costs at most 2 window wakes in 3 s, as on this machine.
#[cfg(target_os = "linux")]
#[test]
fn a_remote_title_flood_in_a_hidden_chat_costs_no_wakes_when_no_list_is_shown() {
    let e = env();
    let done = e.dir.path().join("a-flood-ended");
    set_script(&e, &format!("{READY}read-key\nflood 20000000 print \\e]2;anim\\a\\e]2;mina\\a\\e]9;4;1;42\\a\nmark {}\nread-key\n", done.display()));
    let (a, b) = (e.dir.path().join("a.json"), e.dir.path().join("b.json"));
    let st = remote::run_remote(
        &e,
        &format!("{}{WAIT_READY}chat-term-send x\nwait 300\ncmd workbench.action.chat.close\nwait 300\n{BLUR}wait 700\ndump-state {}\nwait 3000\ndump-state {}\n", remote::start(), a.display(), b.display()),
    );
    let (a, b) = (read_dump(&a), read_dump(&b));
    assert_eq!(chats(&st)[0]["state"], "running", "{}", chats(&st)[0]);
    assert_eq!(chats(&b)[0]["visibility"], "Hidden");
    assert!(!done.exists(), "the flood ended inside the measured window");
    let woke = b["wakes"].as_u64().unwrap() - a["wakes"].as_u64().unwrap();
    eprintln!("a remote hidden chat flooding titles and progress, 3 s: {woke} window wakes (the chat's own: {} -> {}; redraws {} -> {})", chats(&a)[0]["wakes"], chats(&b)[0]["wakes"], a["redraws"], b["redraws"]);
    assert!(woke <= 2, "{woke} window wakes in 3 s");
}

/// What a remote program sends after its chat was deleted reaches nothing:
/// no toast, no notice of another chat, no status item, no title elsewhere.
#[cfg(target_os = "linux")]
#[test]
fn a_remote_programs_output_after_its_chat_was_deleted_reaches_nothing() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\nflood 3000 print \\e]2;late-title\\a\\e]9;late-note\\a\\a\nread-key\n"));
    let st = remote::run_remote(
        &e,
        &format!(
            "{}{WAIT_READY}cmd workbench.action.chat.newChat {{\"agent\": \"claude-code\"}}\nsettle\n{}wait-for 60000 /agent/terminal/chats/1/state == \"running\"\n{WAIT_READY}{BLUR}chat-term-send x\ncmd agent.test.history {{\"do\": \"delete\", \"agent\": \"term:fake\", \"of\": \"terminal\", \"title\": \"A chat\"}}\nwait 1500\nsettle\n",
            remote::start(),
            pick("term:fake")
        ),
    );
    let cs = chats(&st);
    assert_eq!(cs.len(), 1, "{}", st["agent"]["terminal"]);
    assert_eq!(cs[0]["notice"], Value::Null, "{}", cs[0]);
    assert_eq!(cs[0]["title"], Value::Null, "{}", cs[0]);
    assert!(!st.to_string().contains("late-note") && !st.to_string().contains("late-title"), "the deleted chat's output reached a surface");
    for t in term_toasts(&st) {
        assert!(!t["message"].as_str().unwrap_or_default().contains("says"), "{t}");
    }
}

/// What a remote program prints while its chat is hidden (the server sends no frame of a hidden
/// terminal agent) is on the chat's screen when the chat is shown again.
#[cfg(target_os = "linux")]
#[test]
fn a_hidden_remote_chats_screen_arrives_when_it_is_shown_again() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\nprint printed-while-hidden\\n\nread-key\n"));
    let st = remote::run_remote(
        &e,
        &format!(
            "{}{WAIT_READY}cmd workbench.action.chat.close\nwait-for 20000 /agent/terminal/chats/0/visibility == \"Hidden\"\nwait 300\nchat-term-send x\nwait 1000\ndump-state {}\ncmd workbench.action.chat.open\nsettle\nwait-for 20000 /chat/terminal/screen contains \"printed-while-hidden\"\nsettle\n",
            remote::start(),
            e.dir.path().join("hidden.json").display()
        ),
    );
    assert_eq!(read_dump(&e.dir.path().join("hidden.json"))["agent"]["terminal"]["chats"][0]["visibility"], "Hidden");
    assert!(st["chat"]["terminal"]["screen"].as_str().unwrap_or_default().contains("printed-while-hidden"));
}

/// The names and contents of every file under `dir` (recursively), for before / after listings.
fn listing_of(dir: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    fn walk(d: &Path, root: &Path, out: &mut std::collections::BTreeMap<String, Vec<u8>>) {
        for x in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let p = x.path();
            if p.is_dir() {
                walk(&p, root, out);
            } else {
                out.insert(p.strip_prefix(root).unwrap().to_string_lossy().into_owned(), std::fs::read(&p).unwrap_or_default());
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

/// What a terminal child's environment holds, exactly (names): the world's own variables of
/// `term_env::run_raw` without Ferrum's (and the test's `FAKE_CLAUDE_VAULT_URL_OUT`, inherited
/// like any other), and the terminal's own (`TERM`, `COLORTERM`, `TERM_PROGRAM`; `USER`,
/// `WINDOWID` and `ALACRITTY_WINDOW_ID` from the emulator's spawn).
const CHILD_ENV_NAMES: &[&str] = &[
    "ALACRITTY_WINDOW_ID", "COLORTERM", "FAKE_CLAUDE_VAULT_URL_OUT", "HOME", "LANG", "PATH", "SHELL", "TERM", "TERM_PROGRAM", "USER", "USERPROFILE",
    "WINDOWID", "XDG_CONFIG_HOME", "XDG_DATA_HOME",
];

/// The Vault observed from the child. The Vault unlocked with a quick key on,
/// a built-in agent (the fake `claude`) with the local endpoint running in the same window, then
/// a terminal agent: its arguments are exactly its definition's; its environment's names are
/// exactly [`CHILD_ENV_NAMES`]; no value holds an endpoint address or its port; no file was
/// written for it in the folder, the state, the scratch or the home folder; it holds no
/// descriptor but its terminal (0, 1, 2); the endpoint's chats did not change; the built-in
/// agent is still alive.
#[cfg(target_os = "linux")]
#[test]
fn the_vault_and_the_endpoint_are_nowhere_in_the_terminal_child() {
    use ferrum_vault::model::Auth;
    let e = env_with(Value::Null, json!({"ferrum.agent.defaultAgent": "claude-code"}));
    claude_on_path(&e, json!([[{"text": "hi"}]]));
    let key = agent_vault_env::canary(1).0;
    let quick = ferrum_vault::model::quick_template("staging-api", "http://127.0.0.1:9/api", Auth::Bearer { token: "token".into() }, true).expect("a quick template");
    let keys: &[(&str, &[(&str, &str)])] = &[("staging-api/default", &[("token", key.as_str())])];
    agent_vault_env::seed_vault(&e.cfg, &[quick], keys, &[(&e.ws.to_string_lossy(), "staging-api")]);
    let d = e.dir.path();
    let (envf, argf, fdsf, urls, a, b) = (d.join("env"), d.join("args"), d.join("fds"), d.join("vault-url.txt"), d.join("a.json"), d.join("b.json"));
    let def = agent_def(&e, "fake", "Fake CLI", &format!("env-to {}\nargs-to {}\nfds-to {}\n{READY}read-key\n", envf.display(), argf.display(), fdsf.display()), &["--one", "two words"], json!({}));
    let script_path = def["args"][0].as_str().unwrap().to_string();
    let user = json!({"ferrum.agent.terminalAgents": [def.clone()], "ferrum.agent.defaultAgent": "claude-code"});
    std::fs::write(&e.user, user.to_string()).unwrap();
    let script = format!(
        "{}{CLAUDE_TURN}cmd workbench.action.chat.newChat {{\"agent\": \"claude-code\"}}\nsettle\ndump-state {}\nwait-for 60000 /agent/terminal/counts/changedOutside >= 1\n{}{WAIT_READY}dump-state {}\nwait 3000\n",
        agent_vault_env::unlock_lines(),
        a.display(),
        first_start_of(0, "fake", "Fake CLI", 0),
        b.display()
    );
    let dirs = [e.ws.clone(), e.state.clone(), e.scratch.clone(), e.home.clone()];
    let (_, (before, claude_alive)) = run_watching(&e, &script, &[("FAKE_CLAUDE_VAULT_URL_OUT", &urls.to_string_lossy())], |over| {
        let end = Instant::now() + Duration::from_secs(240);
        while !a.exists() {
            assert!(!over() && Instant::now() < end, "the built-in's turn never ended");
            std::thread::sleep(Duration::from_millis(20));
        }
        let before: Vec<_> = dirs.iter().map(|d| listing_of(d)).collect();
        // the handshake: a second definition from outside, which the window waits for
        let mut later = user.clone();
        later["ferrum.agent.terminalAgents"] = json!([def.clone(), {"id": "later", "name": "Later CLI", "command": "not-on-any-path-xq"}]);
        std::fs::write(&e.user, later.to_string()).unwrap();
        // while the editor still runs (its last 3 s): the built-in agent's process is alive
        while !b.exists() {
            assert!(!over() && Instant::now() < end, "the terminal agent never started");
            std::thread::sleep(Duration::from_millis(20));
        }
        let pids: Vec<u64> = claude_log(&e).iter().filter_map(|l| l["pid"].as_u64()).collect();
        let alive = pids.first().is_some_and(|p| std::fs::read_to_string(format!("/proc/{p}/stat")).is_ok_and(|s| !s.rsplit_once(')').unwrap().1.trim_start().starts_with('Z')));
        (before, alive)
    });
    let (a, b) = (read_dump(&a), read_dump(&b));
    // the endpoint was live and the built-in agent had its address
    assert_eq!(a["vault"]["endpoint"]["listening"], true, "{}", a["vault"]["endpoint"]);
    let given = std::fs::read_to_string(&urls).unwrap_or_default();
    let port = given.lines().find_map(|u| u.split("127.0.0.1:").nth(1).and_then(|r| r.split('/').next()).map(str::to_string)).expect("the built-in agent's address");
    assert!(claude_alive, "the built-in agent's process ended");
    // the arguments: exactly the definition's
    assert_eq!(bytes_of(&argf), format!("{script_path}\n--one\ntwo words\n"));
    // the environment: exactly these names; no address, port or key
    let text = std::fs::read_to_string(&envf).unwrap();
    let names: Vec<String> = env_names(&text).into_iter().collect();
    assert_eq!(names, CHILD_ENV_NAMES.iter().map(|s| s.to_string()).collect::<Vec<_>>(), "the terminal child's environment");
    for line in text.lines() {
        let v = line.split_once('=').map(|x| x.1).unwrap_or_default();
        assert!(!v.contains("/k/") && !v.contains(&format!(":{port}")) && !v.contains(CANARY), "a value of the environment names the endpoint or a key");
    }
    assert_eq!(agent_vault_env::found(text.as_bytes(), &agent_vault_env::needles(1, None)), None);
    // its descriptors: the terminal only
    let fds = std::fs::read_to_string(&fdsf).unwrap();
    let fd: Vec<(u32, String)> = fds.lines().map(|l| { let (n, t) = l.split_once(' ').unwrap(); (n.parse().unwrap(), t.to_string()) }).collect();
    assert_eq!(fd.iter().map(|x| x.0).collect::<Vec<_>>(), vec![0, 1, 2], "descriptors the terminal child inherited: {fds}");
    assert!(fd.iter().all(|x| x.1.starts_with("/dev/pts/")), "{fds}");
    // the endpoint's chats: as before; the hub: nothing for it
    assert_eq!(b["vault"]["endpoint"]["chats"], a["vault"]["endpoint"]["chats"], "{}", b["vault"]["endpoint"]);
    assert_eq!(b["vault"]["endpoint"]["connChats"], a["vault"]["endpoint"]["connChats"]);
    assert_eq!(b["vault"]["hub"]["attached"], a["vault"]["hub"]["attached"]);
    // no file was written for it: the folder, the scratch and the home folder as they were; the
    // state folder only gained the start's own records
    let after: Vec<_> = dirs.iter().map(|d| listing_of(d)).collect();
    for (i, what) in ["the folder", "the state folder", "the scratch folder", "the home folder"].iter().enumerate() {
        let new: Vec<&String> = after[i].keys().filter(|k| before[i].get(*k) != after[i].get(*k)).collect();
        let allowed: &[&str] = if i == 1 { &["terminal-agents.json", "chat-history.json", "ui-state.json"] } else { &[] };
        assert!(new.iter().all(|f| allowed.contains(&f.as_str())), "{what}: written for the start: {new:?}");
    }
}

/// On a remote host neither the editor's log nor the server's (its lines in
/// the editor's log, both at trace) holds a terminal agent's text or a value of its definition's
/// environment. Positive controls: the editor's trace lines and the server's lines are there.
#[cfg(target_os = "linux")]
#[test]
fn no_terminal_text_in_the_remote_servers_log() {
    let e = env();
    let s = format!("{CANARY}-remote");
    let steps = format!(
        "{READY}read-key\nprint {s}-printed\\n\nosc 9;{s}-9\nosc 777;notify;{s}-777t;{s}-777b\ntitle {s}-title\nosc 1337;File={s}-unhandled\nprint \\eP{s}-dcs\\e\\\\\nprint \\e[999;{s}z\nosc 9;log-done\nread-key\n"
    );
    write_agents(&e, json!([agent_def(&e, "fake", "Fake CLI", &steps, &[], json!({"ZQ_SETTING": format!("{s}-env")}))]), json!({}));
    let (st, log) = remote::run_remote_with(
        &e,
        &format!("{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 30000 /agent/terminal/chats/0/notice == \"log-done\"\nsettle\n", remote::start()),
        &[("FERRUM_LOG", "trace"), ("FERRUM_SERVER_LOG", "trace")],
    );
    assert!(st["chat"]["terminal"]["screen"].as_str().unwrap_or_default().contains(&format!("{s}-printed")), "the program printed");
    assert!(log.contains("TRACE ferrum::workbench::paint: paint"), "the editor's trace lines are in the log");
    // the server's own lines (its debug lines among them), and one it always writes
    assert!(log.lines().any(|l| l.contains("server: ferrum-server [DEBUG]")), "the server's debug lines are in the log");
    assert!(log.contains("server: ferrum-server [INFO] ferrum_server::loginenv: login environment of"), "the server's lines are in the log");
    let quoted: String = CANARY.chars().map(|c| format!("{c:?}")).collect();
    assert!(!log.contains(CANARY), "the log holds the program's text or its environment");
    assert!(!log.contains(&quoted), "the log holds the program's text, as the parser quotes it");
}

/// A remote chat hidden (the chat view closed, the window unfocused): its
/// notification, its bell and its exit all reach the editor (the notice, the toasts, the row's
/// state, the exit code).
#[cfg(target_os = "linux")]
#[test]
fn a_hidden_remote_chat_still_brings_its_notification_bell_and_exit() {
    let e = env();
    set_script(&e, &format!("{READY}read-key\nsleep 1500\nosc 9;hidden-note\nbell\nsleep 2500\nexit 4\n"));
    let (a, b) = (e.dir.path().join("a.json"), e.dir.path().join("b.json"));
    let st = remote::run_remote(
        &e,
        &format!(
            "{}{WAIT_READY}chat-term-send x\ncmd workbench.action.chat.close\nwait 200\n{BLUR}dump-state {}\nwait-for 30000 /agent/terminal/chats/0/notice == \"hidden-note\"\nsettle\ndump-state {}\nwait-for 30000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n",
            remote::start(),
            a.display(),
            b.display()
        ),
    );
    let (a, b) = (read_dump(&a), read_dump(&b));
    assert_eq!(chats(&a)[0]["visibility"], "Hidden", "{}", chats(&a)[0]);
    assert_eq!(chats(&a)[0]["notice"], Value::Null, "the note came while hidden");
    // the notification and the bell, while hidden: the row waits, the toast quotes it
    let c = &chats(&b)[0];
    assert_eq!((c["visibility"].as_str(), c["state"].as_str(), c["attention"].as_str()), (Some("Hidden"), Some("running"), Some("waiting")), "{c}");
    let says: Vec<Value> = term_toasts(&b).into_iter().filter(|t| t["message"].as_str().is_some_and(|m| m.contains("says: \"hidden-note\""))).collect();
    assert_eq!(says.len(), 1, "{}", b["toasts"]);
    // then the exit: the row ended, the exit code, the exit toast (it takes the chat's toast)
    let c = &chats(&st)[0];
    assert_eq!(c["remote"], true, "{c}");
    assert_eq!((c["state"].as_str(), c["code"].as_i64(), c["rowState"].as_str()), (Some("exited"), Some(4), Some("ended")), "{c}");
    let exit: Vec<Value> = term_toasts(&st).into_iter().filter(|t| t["message"] == "Fake CLI (terminal agent) exited with code 4").collect();
    assert_eq!(exit.len(), 1, "{}", st["toasts"]);
}
