//! The chat's message box wraps a long line at its width: the text breaks at spaces (inside a
//! long path that has none), the box grows with the rows up to its limit, every row is drawn
//! inside the box, and the caret moves by visual rows (Up recalls history only from the first
//! row). The text itself is not changed: what is sent is what was typed. The real `ferrum` in
//! scripted headless mode with the fake `claude`.
#![cfg(unix)]

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");
const OPEN_CLAUDE: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\nsettle\n";

const SENTENCE: &str = "I checked the website test folder again. It still has the old build in it, so the page shows the previous header and the broken link at the bottom of the page.";
const PATH: &str = "C:\\Work\\Documents\\Projects\\Clients\\Example-Company\\Website-Test\\src\\components\\layout\\header\\Header.module.css";

fn claude_env() -> Env {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(FAKE_CLAUDE, bin.join("claude")).unwrap();
    std::fs::write(bin.join("claude.json"), json!({"turns": [[{"text": "ok"}], [{"text": "ok again"}]]}).to_string()).unwrap();
    e
}

/// Run `script` in a 900 x 700 window; the final dump and the painted items of its last paint.
fn go(e: &Env, script: &str) -> (Value, Vec<Value>) {
    let s = format!("{script}settle\n{}dump-painted {}\n", dump(e, "end.json"), e.root.join("painted.json").display());
    let (code, out) = run(e, &s, &[&p(&e.ws), "--size", "900x700"]);
    assert_eq!(code, 0, "{out}");
    let painted: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(e.root.join("painted.json")).unwrap()).unwrap();
    (state(e, "end.json"), painted)
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}

fn rect(v: &Value) -> [f64; 4] {
    [f(&v[0]), f(&v[1]), f(&v[2]), f(&v[3])]
}

fn input(st: &Value) -> String {
    st["agent"]["view"]["input"].as_str().unwrap_or("?").to_string()
}

fn rows(st: &Value) -> Vec<(usize, usize)> {
    st["chat"]["composer"]["rows"].as_array().unwrap().iter().map(|r| (r[0].as_u64().unwrap() as usize, r[1].as_u64().unwrap() as usize)).collect()
}

fn caret(st: &Value) -> usize {
    st["chat"]["composer"]["selection"]["end"].as_u64().unwrap() as usize
}

/// The row of `rows` that shows the caret before byte `i`.
fn row_of(rows: &[(usize, usize)], i: usize) -> usize {
    rows.iter().rposition(|r| r.0 <= i).unwrap_or(0)
}

/// The texts painted inside the message box's text area, top to bottom.
fn box_texts(st: &Value, painted: &[Value], typed: &str) -> Vec<(String, [f64; 4])> {
    let ta = rect(&st["chat"]["composer"]["textRect"]);
    let mut out: Vec<(String, [f64; 4])> = painted
        .iter()
        .filter(|p| p["kind"] == "text")
        .filter(|p| {
            let y = f(&p["y"]);
            y >= ta[1] - 0.5 && y < ta[1] + ta[3] && f(&p["x"]) < ta[0] + ta[2] && f(&p["x"]) >= ta[0] - 1.0
        })
        .filter_map(|p| p["text"].as_str().filter(|t| !t.is_empty() && typed.contains(*t)).map(|t| (t.to_string(), [f(&p["x"]), f(&p["y"]), f(&p["width"]), f(&p["size"])])))
        .collect();
    out.sort_by(|a, b| a.1[1].total_cmp(&b.1[1]));
    out
}

fn no_spaces(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// A long line, typed: the box is taller (rows, not one line), every row is drawn inside it,
/// together the rows are the text, and the text in the box is what was typed.
fn wraps_inside_the_box(typed: &str) {
    let e = claude_env();
    let (empty, _) = go(&e, OPEN_CLAUDE);
    let one = rect(&empty["chat"]["composer"]["textRect"]);
    let one_box = rect(&empty["chat"]["composer"]["rect"]);
    let lh = f(&empty["chat"]["composer"]["lineHeight"]);
    let (st, painted) = go(&e, &format!("{OPEN_CLAUDE}text {typed}\n"));
    assert_eq!(input(&st), typed, "the text is not changed by the wrapping");
    let rs = rows(&st);
    assert!(rs.len() >= 3, "the long line wraps: {rs:?} in {:?}", rect(&st["chat"]["composer"]["textRect"]));
    let ta = rect(&st["chat"]["composer"]["textRect"]);
    assert_eq!(ta[2], one[2], "the same width");
    assert!((ta[3] - (one[3] + (rs.len() as f64 - 1.0) * lh)).abs() < 0.6, "the text area grows by a line per row: {ta:?} from {one:?}, {} rows", rs.len());
    let cbox = rect(&st["chat"]["composer"]["rect"]);
    assert!((cbox[3] - one_box[3] - (ta[3] - one[3])).abs() < 0.6, "the message box grows with it: {cbox:?} from {one_box:?}");
    assert!((cbox[1] + cbox[3] - one_box[1] - one_box[3]).abs() < 0.6, "it grows upwards, its bottom stays");
    let texts = box_texts(&st, &painted, typed);
    assert_eq!(texts.len(), rs.len(), "a drawn run per row: {texts:?}");
    for (t, r) in &texts {
        assert!(r[0] >= ta[0] - 0.5 && r[0] + r[2] <= ta[0] + ta[2] + 1.0, "{t:?} at {r:?} is drawn past the box {ta:?}");
    }
    let joined: String = texts.iter().map(|t| t.0.as_str()).collect();
    assert_eq!(no_spaces(&joined), no_spaces(typed), "the rows are the text, in order");
}

#[test]
fn a_long_sentence_wraps_at_spaces_inside_the_message_box() {
    wraps_inside_the_box(SENTENCE);
}

#[test]
fn a_long_path_without_spaces_breaks_inside_the_message_box() {
    wraps_inside_the_box(PATH);
    wraps_inside_the_box(&format!("I checked {PATH} again. It still has the old header."));
}

#[test]
fn up_and_down_move_by_rows_and_recall_history_only_from_the_first_and_last_row() {
    let e = claude_env();
    let first = format!("{OPEN_CLAUDE}cmd workbench.action.chat.submit {{\"text\": \"earlier\"}}\n{}text {SENTENCE}\n", turn_done(0));
    let (st, _) = go(&e, &first);
    let rs = rows(&st);
    assert!(rs.len() >= 3, "{rs:?}");
    assert_eq!(caret(&st), SENTENCE.len());
    // Up from the last row: the row above, the text stays
    let (st, _) = go(&e, &format!("{first}key up\n"));
    assert_eq!(input(&st), SENTENCE, "Up on a lower row moves the caret, it does not recall");
    assert_eq!(row_of(&rs, caret(&st)), rs.len() - 2, "the caret is on the row above");
    // Home and End: the visual row's ends
    let (st, _) = go(&e, &format!("{first}key up\nkey home\n"));
    assert_eq!(caret(&st), rs[rs.len() - 2].0);
    let (st, _) = go(&e, &format!("{first}key up\nkey end\n"));
    assert_eq!(row_of(&rs, caret(&st)), rs.len() - 2, "End stays on the row: {}", caret(&st));
    assert!(caret(&st) < rs[rs.len() - 2].1);
    // up to the first row: the text stays; one more Up recalls
    let ups = "key up\n".repeat(rs.len() - 1);
    let (st, _) = go(&e, &format!("{first}{ups}"));
    assert_eq!(input(&st), SENTENCE);
    assert_eq!(row_of(&rs, caret(&st)), 0);
    let (st, _) = go(&e, &format!("{first}{ups}key up\n"));
    assert_eq!(input(&st), "earlier", "Up on the first row recalls");
    // Down in a recalled long message: by rows until the last one, then on in the history
    let (st, _) = go(&e, &format!("{OPEN_CLAUDE}cmd workbench.action.chat.submit {{\"text\": \"{SENTENCE}\"}}\n{}key up\nkey ctrl+home\nkey down\n", turn_done(0)));
    assert_eq!(input(&st), SENTENCE, "Down on an upper row moves the caret");
    assert_eq!(row_of(&rows(&st), caret(&st)), 1);
}

#[test]
fn a_click_on_a_lower_row_places_the_caret_there() {
    let e = claude_env();
    let setup = format!("{OPEN_CLAUDE}text {SENTENCE}\n");
    let (st, painted) = go(&e, &setup);
    let rs = rows(&st);
    let ta = rect(&st["chat"]["composer"]["textRect"]);
    let lh = f(&st["chat"]["composer"]["lineHeight"]);
    let (st, _) = go(&e, &format!("{setup}click {} {}\n", ta[0] + 1.0, ta[1] + 3.0 + lh * 1.5));
    assert_eq!(caret(&st), rs[1].0, "the second row's start");
    // the run drawn on that row starts with the text after the caret
    let texts = box_texts(&st, &painted, SENTENCE);
    assert!(SENTENCE[caret(&st)..].starts_with(texts[1].0.as_str()), "{texts:?}");
    let (st, _) = go(&e, &format!("{setup}drag {} {} {} {}\n", ta[0] + 1.0, ta[1] + 3.0 + lh * 0.5, ta[0] + 1.0, ta[1] + 3.0 + lh * 1.5));
    let s = &st["chat"]["composer"]["selection"];
    assert_eq!(s["text"].as_str().unwrap(), &SENTENCE[..rs[1].0], "a drag over a row selects its text");
}
