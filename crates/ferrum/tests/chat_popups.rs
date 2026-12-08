//! The chat panel's popups are opaque boxes painted above the conversation: the `/` suggestions
//! (they used to be painted before the conversation, which then showed through and over them),
//! the model / mode dropdowns, the right-click menu and the context popover; what lies under a
//! popup is not hit. And the dropdown's rows show a description in full: when label and
//! description do not fit on one line, every row of the list has the description wrapped on a
//! second line under the label (VS Code's Quick Pick), so the sentence that says what Auto
//! does is never cut with "...". The real `ferrum` in scripted headless mode, the fake `claude`.
#![cfg(unix)]

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};

const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");
const OPEN_CLAUDE: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n";
const HELLO: &str = "cmd workbench.action.chat.submit {\"text\": \"hello user\"}\n";

fn claude_env(script: Value, settings: Value) -> Env {
    let mut s = json!({"ferrum.agent.defaultAgent": "claude-code"});
    for (k, v) in settings.as_object().unwrap() {
        s[k] = v.clone();
    }
    let e = env_with(true, "generic", json!([]), s);
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(FAKE_CLAUDE, bin.join("claude")).unwrap();
    std::fs::write(bin.join("claude.json"), script.to_string().replace("$ROOT", &e.ws.to_string_lossy())).unwrap();
    e
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}

fn rect(v: &Value) -> [f64; 4] {
    [f(&v[0]), f(&v[1]), f(&v[2]), f(&v[3])]
}

fn centre(r: [f64; 4]) -> String {
    format!("{} {}", r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
}

fn hits(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

fn inside(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] >= b[0] - 0.5 && a[1] >= b[1] - 0.5 && a[0] + a[2] <= b[0] + b[2] + 0.5 && a[1] + a[3] <= b[1] + b[3] + 0.5
}

/// Run `script` (the window `w` x `h` at `scale`) and return the dump and the painted items.
fn go(e: &Env, script: &str, size: (u32, u32), scale: f32) -> (Value, Vec<Value>) {
    let s = format!("{script}settle\n{}dump-painted {}\n", dump(e, "end.json"), e.root.join("painted.json").display());
    let wh = format!("{}x{}", size.0, size.1);
    let sc = scale.to_string();
    let (code, out) = run(e, &s, &[&p(&e.ws), "--size", &wh, "--scale", &sc]);
    assert_eq!(code, 0, "{out}");
    let painted: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(e.root.join("painted.json")).unwrap()).unwrap();
    (state(e, "end.json"), painted)
}

// ------------------------------------------------------------------ a long conversation

const ASK: &str = "{\"subtype\": \"can_use_tool\", \"tool_name\": \"Bash\", \"tool_use_id\": \"tb\", \"input\": {\"command\": \"ls\"}}";

/// A long conversation that ends in a waiting permission card: a pile of paragraphs (one with
/// a link), a code block, then the card with its buttons right above the message box.
fn long_env() -> Env {
    long_env_with(json!({}))
}

fn long_env_with(settings: Value) -> Env {
    let mut reply = String::new();
    for i in 0..14 {
        reply.push_str(&format!("Paragraph {i}: the other session was started four days ago, before the connection was set up, so it cannot use the tools yet.\n\n"));
    }
    reply.push_str("Use [the docs](https://example.com/docs) and `code` here.\n\n```rust\nfn main() {\n    println!(\"hello\");\n}\n```\n\nIf you open that session and tell me its name, I can message it from here to start the tests.");
    let ask: Value = serde_json::from_str(ASK).unwrap();
    claude_env(json!({"turns": [[{"text": reply}, {"ask": ask, "id": "r1", "allow": [{"text": "allowed"}], "deny": [{"text": "refused"}]}]]}), settings)
}

const LONG_SETUP: &str = "wait-for 20000 /agent/cards >= 1\nsettle\nwait 400\nadvance 600\nsettle\n";

fn long_setup() -> String {
    format!("{OPEN_CLAUDE}{HELLO}{LONG_SETUP}")
}

fn bbox(p: &Value) -> [f64; 4] {
    match p["kind"].as_str().unwrap() {
        "text" => {
            let c = rect(&p["clip"]);
            let t = [f(&p["x"]), f(&p["y"]), f(&p["width"]), f(&p["size"]) * 1.3];
            // what is drawn: the text clipped
            let (x0, y0) = (t[0].max(c[0]), t[1].max(c[1]));
            let (x1, y1) = ((t[0] + t[2]).min(c[0] + c[2]), (t[1] + t[3]).min(c[1] + c[3]));
            [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)]
        }
        _ => {
            let r = rect(&p["rect"]);
            let c = rect(&p["clip"]);
            let (x0, y0) = (r[0].max(c[0]), r[1].max(c[1]));
            let (x1, y1) = ((r[0] + r[2]).min(c[0] + c[2]), (r[1] + r[3]).min(c[1] + c[3]));
            [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)]
        }
    }
}

/// Everything painted AFTER the popup's opaque box that touches the box and is not part of
/// the box: what would show through, or over, the popup. (Painted before it, in the same or an
/// earlier layer, is hidden by it: that is what a popup is.)
fn on_top_of(painted: &[Value], popup: [f64; 4], own: &dyn Fn(&Value) -> bool) -> Vec<String> {
    let at = painted
        .iter()
        .position(|p| p["kind"] == "rect" && rect(&p["rect"]).iter().zip(popup).all(|(a, b)| (a - b).abs() < 0.6) && p["fill"].as_str().unwrap().ends_with("FF"))
        .unwrap_or_else(|| panic!("no opaque box at {popup:?} in the painted items"));
    painted[at + 1..]
        .iter()
        .filter(|p| matches!(p["kind"].as_str().unwrap(), "text" | "rect" | "line") && p["kind"] != "line")
        .filter(|p| {
            let b = bbox(p);
            b[2] > 0.0 && b[3] > 0.0 && hits(b, popup) && !own(p)
        })
        .map(|p| p.to_string())
        .collect()
}

/// A painted item that belongs to the `/` suggestions: a row's texts, a selected row's fill.
fn slash_own<'a>(popup: [f64; 4], names: &'a [String]) -> impl Fn(&Value) -> bool + 'a {
    move |p| match p["kind"].as_str().unwrap() {
        "text" => names.iter().any(|n| p["text"] == n.as_str()),
        _ => inside(bbox(p), expand(popup)),
    }
}

fn expand(r: [f64; 4]) -> [f64; 4] {
    [r[0] - 1.0, r[1] - 1.0, r[2] + 2.0, r[3] + 2.0]
}

fn slash_state(st: &Value) -> Value {
    st["chat"]["composer"]["slash"].clone()
}

#[test]
fn the_slash_popup_is_painted_above_the_conversation_and_nothing_shows_through_it() {
    let e = long_env();
    for scale in [1.0f32, 2.0] {
        let (st, painted) = go(&e, &format!("{}text /\nsettle\nwait 300\n", long_setup()), (900, 720), scale);
        let sl = slash_state(&st);
        assert!(sl["rect"].is_array(), "the popup is shown: {sl}");
        let popup = rect(&sl["rect"]);
        let names: Vec<String> = sl["items"].as_array().unwrap().iter().flat_map(|i| [format!("/{}", i["name"].as_str().unwrap()), i["description"].as_str().unwrap().to_string(), i["source"].as_str().unwrap().to_string()]).collect();
        // the conversation does lie under it (the test means something)
        let own = slash_own(popup, &names);
        assert!(painted.iter().any(|p| p["kind"] == "text" && p["layer"] == 0 && hits(bbox(p), popup) && !own(p)), "conversation text under the popup at scale {scale}: {popup:?}");
        let over = on_top_of(&painted, popup, &own);
        assert!(over.is_empty(), "scale {scale}: painted over the popup: {over:#?}");
    }
}

const TYPE_SLASH: &str = "text /\nsettle\nwait 300\n";

fn running(st: &Value) -> bool {
    st["agent"]["conns"][0]["turns"][0]["running"] == true
}

fn card_waits(st: &Value) -> bool {
    st["agent"]["cards"].as_array().is_some_and(|c| c.len() == 1 && c[0]["answer"].is_null())
}

fn stop_under(st: &Value, popup: [f64; 4]) -> [f64; 4] {
    st["agent"]["view"]["acts"].as_array().unwrap().iter().filter(|a| a["act"] == "Stop").map(|a| rect(&a["rect"])).find(|r| r[2] > 40.0 && hits(*r, popup)).unwrap_or_else(|| panic!("no run-control Stop under the popup {popup:?}"))
}

/// The long conversation scrolled to its end. A permission card that is on screen HOLDS the
/// scroll (new output never moves it, see `paint_transcript`), and the text above the card is
/// laid out in budgeted frames: where the scroll stood when the card first showed depended on how
/// many frames the machine had managed by then, so the card could end up anywhere (under load:
/// below the message box). Wait until all the text is laid out, then scroll to the end (the
/// wheel sets the position itself): the card is then always right above the message box.
fn long_at_the_end() -> String {
    format!("{}wait-for 20000 /agent/chatBehind == 0\nscroll-at /rects/aux 100000\nsettle\n", long_setup())
}

#[test]
fn a_click_on_the_popup_row_accepts_it_and_presses_nothing_under_it() {
    let e = long_env();
    let (st, _) = go(&e, &format!("{}{TYPE_SLASH}", long_at_the_end()), (900, 720), 1.0);
    let sl = slash_state(&st);
    let rows = sl["rows"].as_array().unwrap();
    // the card's Allow lies under one of the popup's rows: the popup takes the click there
    let allow = st["agent"]["view"]["acts"].as_array().unwrap().iter().find(|a| a["act"].as_str().unwrap().contains("AllowOnce")).map(|a| rect(&a["rect"])).unwrap_or_else(|| panic!("no Allow button: {}", st["agent"]["view"]["acts"]));
    let k = rows.iter().position(|r| hits(allow, rect(&r["rect"]))).unwrap_or_else(|| panic!("Allow {allow:?} lies under no row of the popup {rows:?}"));
    let name = sl["items"][k]["name"].as_str().unwrap().to_string();
    let r1 = rect(&rows[k]["rect"]);
    let (st, _) = go(&e, &format!("{}{TYPE_SLASH}click {}\nsettle\nwait 400\n", long_at_the_end(), centre(r1)), (900, 720), 1.0);
    assert_eq!(st["agent"]["view"]["input"], format!("/{name} "), "the row was accepted");
    assert!(slash_state(&st)["rect"].is_null(), "the popup closed");
    assert!(card_waits(&st), "the card under the row was not pressed: {}", st["agent"]["cards"]);
    assert!(st["chat"]["transcript"]["selection"].is_null(), "no selection under the popup");
}

/// A waiting permission card keeps its place on screen while the text above it is laid out (the
/// the product side of the race the popup-row test used to wait out). The layout budget is made tiny
/// (a test hook), so each frame lays out a little more and the text above the card grows frame by
/// frame: the card used to be held at one absolute scroll and drifted down under the message box,
/// its Allow button with it. Now it stays where it was, and what the conversation registers never
/// lies outside the conversation's rectangle.
#[test]
fn a_waiting_card_keeps_its_place_while_the_layout_catches_up_and_its_buttons_stay_in_the_conversation() {
    let e = long_env();
    let mut s = format!("{OPEN_CLAUDE}{HELLO}wait-for 20000 /agent/cards >= 1\nsettle\n");
    for i in 0..14 {
        s.push_str(&format!("advance 150\nsettle\n{}", dump(&e, &format!("s{i}.json"))));
    }
    let wh = "900x720";
    let (code, out) = run_local_env(&e, &s, &[&p(&e.ws), "--size", wh, "--scale", "1"], &[("FERRUM_TEST_CHAT_LAYOUT_BUDGET_NS", "20000")]);
    assert_eq!(code, 0, "{out}");
    let mut allow_y: Vec<f64> = Vec::new();
    let mut behind: Vec<f64> = Vec::new();
    for i in 0..14 {
        let st = state(&e, &format!("s{i}.json"));
        let tr = rect(&st["agent"]["view"]["transcriptRect"]);
        let acts = st["agent"]["view"]["acts"].as_array().unwrap();
        // the card's OWN Allow rectangle (what the card painted, not what was registered: the
        // registered one is clipped to the conversation and so always inside it)
        let card = st["agent"]["view"]["cards"].as_array().and_then(|c| c.first());
        if let Some(r) = card.and_then(|c| c["options"].as_array()).and_then(|o| o.iter().find(|o| o["label"] == "Allow Once")).map(|o| rect(&o["rect"])) {
            assert!(r[1] >= tr[1] - 0.5 && r[1] + r[3] <= tr[1] + tr[3] + 0.5, "step {i}: the card's Allow {r:?} lies outside the conversation {tr:?}");
            allow_y.push(r[1]);
        }
        // and what is registered lies inside it, too (the clip)
        for a in acts.iter().filter(|a| a["act"].as_str().unwrap().contains("AllowOnce")) {
            let r = rect(&a["rect"]);
            assert!(r[1] >= tr[1] - 0.5 && r[1] + r[3] <= tr[1] + tr[3] + 0.5, "step {i}: registered Allow {r:?} lies outside {tr:?}");
        }
        behind.push(f(&st["agent"]["chatBehind"]));
    }
    assert!(behind[0] > behind[behind.len() - 1], "the layout caught up while the card waited (else this tests nothing): {behind:?}");
    if allow_y.len() < 3 {
        for i in [0usize, 3, 13] {
            let v = &state(&e, &format!("s{i}.json"))["agent"]["view"];
            eprintln!("step {i}: scroll {} content {} tr {} behind {} cards {} acts {}", v["scroll"], v["contentHeight"], v["transcriptRect"], behind[i], v["cards"], v["acts"].as_array().unwrap().iter().map(|a| a["act"].to_string()).collect::<Vec<_>>().join(","));
        }
    }
    assert!(allow_y.len() >= 3, "the card's Allow was on screen: {allow_y:?}");
    let (lo, hi) = allow_y.iter().fold((f64::MAX, f64::MIN), |(l, h), y| (l.min(*y), h.max(*y)));
    assert!(hi - lo <= 1.0, "the card stayed where it was while the text above it grew: {allow_y:?} (behind {behind:?})");
}

#[test]
fn the_popup_owns_its_whole_area_borders_and_gaps_included() {
    let e = long_env();
    let (st, _) = go(&e, &format!("{}{TYPE_SLASH}", long_setup()), (900, 720), 1.0);
    let popup = rect(&st["chat"]["composer"]["slash"]["rect"]);
    let stop = stop_under(&st, popup);
    // the popup's left border lies over the Stop button of the run control
    let (bx, by) = (popup[0] + 0.5, stop[1] + stop[3] / 2.0);
    assert!(stop[0] <= bx && bx < stop[0] + stop[2], "{stop:?} {popup:?}");
    let (st, _) = go(&e, &format!("{}{TYPE_SLASH}click {bx} {by}\nsettle\nwait 300\n", long_setup()), (900, 720), 1.0);
    assert!(running(&st), "Stop under the popup's border was not pressed: {}", st["agent"]["conns"][0]["turns"][0]);
    assert!(card_waits(&st), "{}", st["agent"]["cards"]);
    assert_eq!(st["agent"]["view"]["input"], "/", "nothing was accepted");
    assert!(!slash_state(&st)["rect"].is_null(), "the popup stays");
    // a drag that starts in the popup does not select the conversation under it
    let (st, _) = go(&e, &format!("{}{TYPE_SLASH}drag {bx} 450 700 200\nsettle\nwait 300\n", long_setup()), (900, 720), 1.0);
    assert!(st["chat"]["transcript"]["selection"].is_null(), "{}", st["chat"]["transcript"]["selection"]);
    // a right click on it opens no menu for the conversation under it; outside it does
    let (st, _) = go(&e, &format!("{}{TYPE_SLASH}rclick {bx} 450\nsettle\n", long_setup()), (900, 720), 1.0);
    assert!(st["contextMenu"].is_null(), "{}", st["contextMenu"]);
    let (st, _) = go(&e, &format!("{}{TYPE_SLASH}rclick 700 200\nsettle\n", long_setup()), (900, 720), 1.0);
    assert!(!st["contextMenu"].is_null(), "outside the popup the menu still opens");
}

// ------------------------------------------------------------------ the mode dropdown

/// Claude Code's descriptions, as words them.
const AUTO: &str = "Claude Code's auto mode: its safety check approves what it judges safe and asks you about the rest.";

fn mode_env() -> Env {
    mode_env_with(json!({}))
}

fn mode_env_with(extra: Value) -> Env {
    // Auto is the user's own default: the chat starts in it (no confirmation)
    let mut s = json!({"ferrum.agent.claude.defaultMode": "auto"});
    for (k, v) in extra.as_object().unwrap() {
        s[k] = v.clone();
    }
    claude_env(json!({"turns": [[{"text": "ok"}]]}), s)
}

fn chip(st: &Value, act: &str) -> usize {
    st["chat"]["composer"]["chips"].as_array().and_then(|c| c.iter().position(|x| x["act"] == act)).unwrap_or_else(|| panic!("no {act} chip: {}", st["chat"]["composer"]))
}

/// The chat with a turn done, then the mode control clicked.
fn open_mode(e: &Env, size: (u32, u32), scale: f32) -> (Value, Vec<Value>) {
    let wh = format!("{}x{}", size.0, size.1);
    let sc = scale.to_string();
    let pre = format!("{OPEN_CLAUDE}{HELLO}{}settle\nresize {} {}\nsettle\nwait 200\nsettle\n{}", turn_done(0), size.0, size.1, dump(e, "pre.json"));
    let (code, out) = run(e, &pre, &[&p(&e.ws), "--size", &wh, "--scale", &sc]);
    assert_eq!(code, 0, "{out}");
    let at = chip(&state(e, "pre.json"), "PickMode");
    go(e, &format!("{pre}click-at /chat/composer/chips/{at}/rect\nsettle\nwait 200\n"), size, scale)
}

/// The texts painted in the dropdown's own layer, with their position.
fn dropdown_texts(painted: &[Value], dd: [f64; 4]) -> Vec<(String, f64, f64)> {
    painted.iter().filter(|p| p["kind"] == "text" && p["layer"].as_u64().unwrap() > 0).filter(|p| hits(bbox(p), dd)).map(|p| (p["text"].as_str().unwrap().to_string(), f(&p["x"]), f(&p["y"]))).collect()
}

#[test]
fn every_mode_row_shows_its_whole_description_inside_the_window() {
    let e = mode_env();
    for (size, scale) in [((760u32, 640u32), 1.0f32), ((1600, 900), 1.0), ((760, 640), 2.0), ((1600, 900), 2.0)] {
        let (st, painted) = open_mode(&e, size, scale);
        let dd = &st["dropdown"];
        assert!(dd.is_object(), "{size:?}: {st}");
        let r = rect(&dd["rect"]);
        let tag = format!("{size:?} at {scale}x");
        assert!(r[0] >= 0.0 && r[1] >= 0.0 && r[0] + r[2] <= size.0 as f64 + 0.5 && r[1] + r[3] <= size.1 as f64 + 0.5, "{tag}: inside the window: {r:?}");
        let rows = dd["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 4, "{tag}");
        let texts = dropdown_texts(&painted, r);
        // nothing is cut: no ellipsis in any text of the dropdown but the filter field's hint
        for (t, ..) in &texts {
            assert!(!t.contains('\u{2026}') || t == "Select an option\u{2026}", "{tag}: a cut text {t:?}");
            assert!(!t.ends_with("..."), "{tag}: {t:?}");
        }
        let mut prev_bottom = f64::MIN;
        for row in rows {
            let rr = rect(&row["rect"]);
            assert!(inside(rr, r), "{tag}: the row {rr:?} is inside {r:?}");
            assert!(rr[1] >= prev_bottom - 0.01, "{tag}: rows do not overlap: {rr:?} after {prev_bottom}");
            prev_bottom = rr[1] + rr[3];
            // the description, whole: its painted lines (those inside the row, under the label) joined
            let desc = row["description"].as_str().unwrap();
            let mut lines: Vec<&(String, f64, f64)> = texts.iter().filter(|t| t.2 >= rr[1] - 1.0 && t.2 < rr[1] + rr[3] && t.0 != row["label"].as_str().unwrap()).collect();
            lines.sort_by(|a, b| a.2.partial_cmp(&b.2).unwrap().then(a.1.partial_cmp(&b.1).unwrap()));
            let got = lines.iter().map(|t| t.0.as_str()).collect::<Vec<_>>().join(" ");
            assert_eq!(got, desc, "{tag}: the whole description of {} is painted", row["label"]);
            // the label is painted in the row, too
            assert!(texts.iter().any(|t| t.0 == row["label"].as_str().unwrap() && t.2 >= rr[1] - 1.0 && t.2 < rr[1] + rr[3]), "{tag}: label {}", row["label"]);
        }
        // the Auto row says it in full
        let auto = rows.iter().find(|x| x["id"] == "auto").unwrap();
        assert!(auto["description"].as_str().unwrap().starts_with(AUTO), "{}", auto["description"]);
        // consistent rows: every description sits under its label (the same on every row)
        assert_eq!(dd["stacked"], true, "{tag}: Auto's sentence does not fit beside its label");
        // the check mark: on the checked row only, level with its label
        let checked: Vec<&Value> = rows.iter().filter(|x| x["checked"] == true).collect();
        assert_eq!(checked.len(), 1, "{tag}");
        assert_eq!(checked[0]["id"], "auto", "{tag}: Auto is the current mode");
        let rr = rect(&checked[0]["rect"]);
        let marks: Vec<&Value> = painted.iter().filter(|p| p["kind"] == "line" && p["layer"].as_u64().unwrap() > 0 && f(&p["from"][1]) >= rr[1] && f(&p["to"][1]) <= rr[1] + rr[3]).collect();
        assert_eq!(marks.len(), 2, "{tag}: the check mark is two strokes in the checked row");
        let label = texts.iter().find(|t| t.0 == "Auto" && t.2 >= rr[1] - 1.0 && t.2 < rr[1] + rr[3]).unwrap();
        let mid = (f(&marks[0]["from"][1]) + f(&marks[1]["to"][1])) / 2.0;
        let size_px = painted.iter().find(|p| p["text"] == "Auto" && p["layer"].as_u64().unwrap() > 0).map(|p| f(&p["size"])).unwrap();
        // (a text's y is its baseline)
        assert!(mid > label.2 - size_px && mid < label.2, "{tag}: the mark ({mid}) is level with the label (baseline {} size {size_px})", label.2);
        // the selected row's highlight is the row's own rect
        let sel = dd["selected"].as_u64().unwrap() as usize;
        let selr = rect(&rows[sel]["rect"]);
        assert!(painted.iter().any(|p| p["kind"] == "rect" && p["layer"].as_u64().unwrap() > 0 && rect(&p["rect"]).iter().zip(selr).all(|(a, b)| (a - b).abs() < 0.6)), "{tag}: the selected row {selr:?} is highlighted");
    }
}

#[test]
fn a_dropdown_stays_inside_the_chat_panel() {
    let e = mode_env();
    let (st, _) = open_mode(&e, (1400, 800), 1.0);
    let r = rect(&st["dropdown"]["rect"]);
    let panel = rect(&st["layout"]["aux"]);
    assert!(r[0] >= panel[0] && r[0] + r[2] <= panel[0] + panel[2] + 0.5, "the dropdown {r:?} is inside the chat panel {panel:?}");
}

// ------------------------------------------------------------------ no popup is see-through

/// A long finished conversation with a context gauge (no card).
fn gauge_env() -> Env {
    let mut reply = String::new();
    for i in 0..14 {
        reply.push_str(&format!("Paragraph {i}: the other session was started four days ago, before the connection was set up, so it cannot use the tools yet.\n\n"));
    }
    reply.push_str("```rust\nfn main() {\n    println!(\"hello\");\n}\n```\n\nIf you open that session and tell me its name, I can message it from here.");
    claude_env(json!({"usage": {"base": 20000, "per_turn": 30000, "window": 200000}, "turns": [[{"text": reply}]]}), json!({"ferrum.agent.claude.defaultMode": "auto"}))
}

const GAUGE_SETUP: &str = "wait-for 20000 /agent/conns/0/turns/0/running == false\nsettle\nwait 400\nsettle\n";

/// What is painted after the opaque box of `popup` and touches it must start inside it.
fn only_its_own(painted: &[Value], popup: [f64; 4], what: &str) {
    let own = |p: &Value| match p["kind"].as_str().unwrap() {
        "text" => inside([f(&p["x"]), f(&p["y"]) - 1.0, 0.0, 0.0], expand(popup)),
        "line" => true,
        _ => inside(bbox(p), expand(popup)),
    };
    let over = on_top_of(painted, popup, &own);
    assert!(over.is_empty(), "{what}: painted over the popup {popup:?}: {over:#?}");
}

#[test]
fn no_popup_of_the_chat_panel_is_see_through() {
    let long = long_env();
    let gauge = gauge_env();
    let size = (900, 720);
    let setup = long_setup();
    let gsetup = format!("{OPEN_CLAUDE}{HELLO}{GAUGE_SETUP}");
    // each popup kind: how it is opened, where its rect is in the dump
    let (st, painted) = go(&long, &format!("{setup}{TYPE_SLASH}"), size, 1.0);
    only_its_own(&painted, rect(&st["chat"]["composer"]["slash"]["rect"]), "the / suggestions");
    let pre = go(&gauge, &gsetup, size, 1.0).0;
    for (what, act) in [("the model dropdown", "PickModel"), ("the mode dropdown", "PickMode")] {
        let at = chip(&pre, act);
        let (st, painted) = go(&gauge, &format!("{gsetup}click-at /chat/composer/chips/{at}/rect\nsettle\nwait 200\n"), size, 1.0);
        only_its_own(&painted, rect(&st["dropdown"]["rect"]), what);
    }
    let (st, painted) = go(&gauge, &format!("{gsetup}rclick 700 200\nsettle\n"), size, 1.0);
    only_its_own(&painted, rect(&st["popupMenu"]["rect"]), "the right-click menu");
    let (st, painted) = go(&gauge, &format!("{gsetup}click-at /chat/gauge/rect\nsettle\nwait 200\n"), size, 1.0);
    assert!(st["chat"]["gaugePopover"].is_array(), "{}", st["chat"]);
    only_its_own(&painted, rect(&st["chat"]["gaugePopover"]), "the context popover");
}

// ------------------------------------------------------------------ pixels

/// Run `script` rendered (not `--no-render`) and decode the PNG it wrote to `out`:
/// (width, height, RGBA).
fn render(e: &Env, script: &str, size: (u32, u32), scale: f32, out: &std::path::Path) -> (u32, u32, Vec<u8>) {
    let path = e.root.join("shots.txt");
    std::fs::write(&path, format!("{script}settle\nwait 200\nshot {}\n", out.display())).unwrap();
    let o = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .args(["--size", &format!("{}x{}", size.0, size.1), "--scale", &scale.to_string(), "--script"])
        .arg(&path)
        .arg(&e.ws)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn")
        .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let bytes = std::fs::read(out).unwrap();
    ferrum_gfx::clipimage::png_thumbnail(&bytes, 1_000_000).unwrap()
}

fn px(img: &(u32, u32, Vec<u8>), x: f64, y: f64, scale: f64) -> [u8; 3] {
    let (xi, yi) = ((x * scale) as u32, (y * scale) as u32);
    let i = ((yi.min(img.1 - 1) * img.0 + xi.min(img.0 - 1)) * 4) as usize;
    [img.2[i], img.2[i + 1], img.2[i + 2]]
}

fn hex(c: &str) -> [u8; 3] {
    [u8::from_str_radix(&c[1..3], 16).unwrap(), u8::from_str_radix(&c[3..5], 16).unwrap(), u8::from_str_radix(&c[5..7], 16).unwrap()]
}

/// The gutter inside a popup (left of its row texts, right of its border) is its own
/// background: no glyph of the conversation under it shows there.
#[test]
fn the_slash_popup_is_the_popups_own_colour_in_the_rendered_pixels() {
    let e = long_env();
    let size = (900, 720);
    for scale in [1.0f32, 2.0] {
        let (st, painted) = go(&e, &format!("{}{TYPE_SLASH}", long_setup()), size, scale);
        let popup = rect(&st["chat"]["composer"]["slash"]["rect"]);
        let bg = painted.iter().find(|p| p["kind"] == "rect" && rect(&p["rect"]).iter().zip(popup).all(|(a, b)| (a - b).abs() < 0.6) && p["fill"].as_str().unwrap().ends_with("FF")).map(|p| hex(p["fill"].as_str().unwrap())).unwrap();
        let img = render(&e, &format!("{}{TYPE_SLASH}", long_setup()), size, scale, &e.root.join(format!("slash-{scale}.png")));
        let rows = st["chat"]["composer"]["slash"]["rows"].as_array().unwrap();
        let sel = st["chat"]["composer"]["slash"]["selected"].as_u64().unwrap() as usize;
        let mut bad = Vec::new();
        for (k, row) in rows.iter().enumerate().filter(|(k, _)| *k != sel) {
            let r = rect(&row["rect"]);
            // the row's left gutter (the name starts 8 px in)
            for dx in [2.0, 3.0, 4.0, 5.0] {
                for dy in [4.0, 8.0, 12.0, 16.0, 20.0] {
                    let c = px(&img, r[0] + dx, r[1] + dy, scale as f64);
                    if c != bg {
                        bad.push((k, dx, dy, c));
                    }
                }
            }
        }
        assert!(bad.is_empty(), "scale {scale}: pixels of the popup that are not its background {bg:?}: {bad:?}");
    }
}

/// With `FERRUM_SHOTS=dir` set: PNGs of the `/` suggestions over a long conversation and of the
/// mode dropdown with Auto checked, dark at 1x and 2x and light at 1x. Without it: nothing.
#[test]
fn screenshots_when_asked_for() {
    let Some(dir) = std::env::var_os("FERRUM_SHOTS").map(std::path::PathBuf::from) else { return };
    std::fs::create_dir_all(&dir).unwrap();
    for (theme, scale, tag) in [("Default Dark Modern", 1.0f32, "dark-1x"), ("Default Dark Modern", 2.0, "dark-2x"), ("Default Light Modern", 1.0, "light-1x")] {
        let settings = json!({"workbench.colorTheme": theme});
        let e = long_env_with(settings.clone());
        render(&e, &format!("{}{TYPE_SLASH}", long_setup()), (900, 720), scale, &dir.join(format!("slash-{tag}.png")));
        let e = mode_env_with(settings);
        let wh = (1000, 640);
        let pre = format!("{OPEN_CLAUDE}{HELLO}{}settle\nresize {} {}\nsettle\nwait 200\nsettle\n{}", turn_done(0), wh.0, wh.1, dump(&e, "pre.json"));
        let (code, out) = run(&e, &pre, &[&p(&e.ws)]);
        assert_eq!(code, 0, "{out}");
        let at = chip(&state(&e, "pre.json"), "PickMode");
        render(&e, &format!("{pre}click-at /chat/composer/chips/{at}/rect\nsettle\nwait 200\n"), wh, scale, &dir.join(format!("mode-{tag}.png")));
    }
}
