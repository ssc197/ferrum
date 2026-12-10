//! Word wrap, folding and the minimap: the real `ferrum` binary in scripted headless mode
//! (keybindings, settings, interactions, huge files with bounded per-frame work, idle
//! energy). Unit tests of the data structures live next to them (`editor::display`,
//! `editor::fold`, `editor::minimap`).

mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
}

fn env(settings: Value) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).expect("tempdir");
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(cfg.join("settings.json"), settings.to_string()).unwrap();
    Env { _dir: dir, root, ws, cfg }
}

fn run(e: &Env, script: &str, args: &[&str]) -> (i32, String) {
    run_with(e, script, args, &[])
}

fn run_with(e: &Env, script: &str, args: &[&str], envs: &[(&str, &str)]) -> (i32, String) {
    let script_path = e.root.join("script.txt");
    // Big files load for a while on a loaded machine (`settle` gives up after 10 s): every
    // script starts once the file it opens is loaded.
    std::fs::write(&script_path, format!("wait-for 120000 /active/loaded == true\n{script}")).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render")
        .arg("--size")
        .arg("1000x700")
        .arg("--script")
        .arg(&script_path)
        .args(args)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("FERRUM_LOG", "warn");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = common::output(&mut cmd);
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stderr).into_owned() + &String::from_utf8_lossy(&out.stdout))
}

fn state(e: &Env, name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(e.root.join(name)).unwrap_or_default()).unwrap_or(Value::Null)
}

fn dump(e: &Env, name: &str) -> String {
    format!("dump-state {}\n", e.root.join(name).display())
}

fn p(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn display(s: &Value) -> &Value {
    &s["active"]["display"]
}

fn caret(s: &Value) -> (u64, u64, u64) {
    let c = &display(s)["caret"];
    (c["line"].as_u64().unwrap_or(0), c["sub"].as_u64().unwrap_or(0), s["active"]["cursors"][0]["col"].as_u64().unwrap_or(0))
}

const LONG: &str = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau upsilon phi chi psi omega alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau upsilon phi chi psi omega";

fn sample() -> String {
    format!("short line\n    {LONG}\nlast line\n")
}

#[test]
fn alt_z_toggles_wrap_and_movement_follows_visual_rows() {
    let e = env(json!({ "editor.wordWrap": "off", "editor.wordWrapColumn": 40 }));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, sample()).unwrap();
    let s = [
        "settle\n".to_string(),
        dump(&e, "off.json"),
        "key alt+z\n".into(),
        dump(&e, "on.json"),
        // Line 2's first row, then down by visual row.
        "key down\n".into(),
        dump(&e, "l2.json"),
        "key down\n".into(),
        dump(&e, "l2b.json"),
        // End: the end of the visual row first, then of the line.
        "key end\n".into(),
        dump(&e, "end1.json"),
        "key end\n".into(),
        dump(&e, "end2.json"),
        // Home on a continuation row: its start, then the line's first non-blank.
        "key home\n".into(),
        dump(&e, "home1.json"),
        "key home\n".into(),
        dump(&e, "home2.json"),
        "key alt+z\n".into(),
        dump(&e, "off2.json"),
    ]
    .concat();
    let (code, err) = run(&e, &s, &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    let off = state(&e, "off.json");
    assert!(display(&off)["wrap"].is_null(), "wrap starts off: {}", display(&off));
    let on = state(&e, "on.json");
    let w = display(&on)["wrap"].as_u64().expect("Alt+Z turns wrap on");
    assert!(w > 10, "wrap at the viewport width: {w}");
    let rows: Vec<Value> = display(&on)["rows"].as_array().unwrap().clone();
    let l2_rows = rows.iter().filter(|r| r[0] == 2).count();
    assert!(l2_rows >= 2, "line 2 wraps: {rows:?}");
    assert!(display(&on)["visualRows"].as_u64().unwrap() >= 5);
    assert_eq!(caret(&state(&e, "l2.json")).0, 2);
    assert_eq!(caret(&state(&e, "l2.json")).1, 0);
    let (l, sub, _) = caret(&state(&e, "l2b.json"));
    assert_eq!((l, sub), (2, 1), "Down moves to the next visual row of the same line");
    let (l, sub, col1) = caret(&state(&e, "end1.json"));
    assert_eq!((l, sub), (2, 1), "End stays on the visual row (shown at its end)");
    let (_, sub2, col2) = caret(&state(&e, "end2.json"));
    assert!(col2 > col1 && sub2 >= 1, "End again goes to the end of the line: {col1} -> {col2}");
    assert_eq!(col2 as usize, LONG.len() + 5);
    let (_, hs, hc) = caret(&state(&e, "home1.json"));
    assert!(hc > 5, "Home on a continuation row stops at the row start (col {hc}, row {hs})");
    let (_, _, hc2) = caret(&state(&e, "home2.json"));
    assert_eq!(hc2, 5, "Home again goes to the first non-blank character");
    assert!(display(&state(&e, "off2.json"))["wrap"].is_null(), "Alt+Z again turns it off");
}

#[test]
fn wrap_modes_follow_settings() {
    for (mode, col, want) in [("wordWrapColumn", 30u64, Some(30u64)), ("bounded", 2000, None), ("on", 30, None)] {
        let e = env(json!({ "editor.wordWrap": mode, "editor.wordWrapColumn": col, "editor.wrappingIndent": "none" }));
        let f = e.ws.join("a.txt");
        std::fs::write(&f, sample()).unwrap();
        let (code, err) = run(&e, &format!("settle\n{}", dump(&e, "s.json")), &[&p(&f)]);
        assert_eq!(code, 0, "{err}");
        let s = state(&e, "s.json");
        let w = display(&s)["wrap"].as_u64().expect("wrapping");
        match want {
            Some(x) => assert_eq!(w, x, "{mode}"),
            None => assert!(w < 2000 && w > 20, "{mode}: the viewport width, got {w}"),
        }
        // Row texts concatenate to the line (wrapping is visual only).
        let texts: Vec<String> = display(&s)["rowText"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
        let rows = display(&s)["rows"].as_array().unwrap();
        let joined: String = rows.iter().zip(&texts).filter(|(r, _)| r[0] == 2).map(|(_, t)| t.as_str()).collect();
        assert_eq!(joined, format!("    {LONG}"), "{mode}");
        assert_eq!(s["active"]["text"].as_str().unwrap(), sample(), "the text is untouched");
    }
}

#[test]
fn click_find_and_typing_on_wrapped_rows() {
    let e = env(json!({ "editor.wordWrap": "wordWrapColumn", "editor.wordWrapColumn": 30 }));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, sample()).unwrap();
    // Probe the geometry first.
    let (code, err) = run(&e, &format!("settle\n{}", dump(&e, "g.json")), &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    let g = state(&e, "g.json");
    assert!(g["active"]["display"]["rows"].as_array().unwrap().len() > 4);
    // Find a word that sits on a continuation row of line 2: the match is selected and the
    // caret is on that row.
    let s = format!("settle\ncmd actions.find\ntext omega\nkey enter\nsettle\n{}key escape\ntype !\n{}", dump(&e, "find.json"), dump(&e, "typed.json")).replace("key escape\ntype !", "key escape\nkey right\ntype !");
    let (code, err) = run(&e, &s, &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    let fs = state(&e, "find.json");
    assert_eq!(fs["active"]["find"]["matches"], 2, "{}", fs["active"]["find"]);
    let (l, sub, _) = caret(&fs);
    assert_eq!(l, 2);
    assert!(sub >= 1, "the match is on a continuation row: {}", display(&fs));
    let t = state(&e, "typed.json");
    assert!(t["active"]["text"].as_str().unwrap().contains("omega!"), "typing replaces / extends at the caret");
    assert!(t["active"]["display"]["lastCost"].as_u64().unwrap() < 4096, "an edit re-wraps only its line");
}

/// A 100 MB file with word wrap on: typing stays within the per-key budget (only the
/// edited line is re-wrapped), the rest is wrapped progressively with a visible note, and
/// once complete nothing runs while idle.
#[test]
fn huge_file_wraps_progressively_and_typing_stays_cheap() {
    let e = env(json!({ "editor.wordWrap": "on" }));
    let f = e.ws.join("huge.txt");
    {
        use std::io::Write;
        let mut w = std::io::BufWriter::new(std::fs::File::create(&f).unwrap());
        let line = format!("{LONG} {LONG}\n");
        let mut n = 0;
        while n < 100 << 20 {
            w.write_all(line.as_bytes()).unwrap();
            n += line.len();
        }
    }
    let s = format!(
        "{}key ctrl+end\nkey up\nbench-type 40\n{}settle\nsettle\nsettle\nblur\nsettle\n{}wait 1500\n{}",
        "settle\n",
        dump(&e, "typed.json"),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, err) = run(&e, &s, &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    let t = state(&e, "typed.json");
    let median = t["benchType"]["median_ms"].as_f64().unwrap();
    assert!(median < 25.0, "per-key cost with wrap on a 100 MB file: {median} ms");
    assert!(t["active"]["display"]["lastCost"].as_u64().unwrap() < 64 * 1024, "{}", t["active"]["display"]);
    let a = state(&e, "a.json");
    let b = state(&e, "b.json");
    assert_eq!(a["redraws"], b["redraws"], "idle with wrap on repainted");
    assert!(!display(&b)["pending"].as_bool().unwrap(), "wrapping completed: {}", display(&b));
    assert!(display(&b)["note"].is_null());
}

/// A 10 MB single line (minified JSON): going to its end wraps it in bounded steps per
/// frame (with a note while it does) instead of hanging; typing there is cheap.
#[test]
fn ten_megabyte_line_wraps_in_bounded_steps() {
    let e = env(json!({ "editor.wordWrap": "on" }));
    let f = e.ws.join("min.json");
    let mut s = String::from("{\"items\":[");
    let mut i = 0;
    while s.len() < 10 << 20 {
        s.push_str(&format!("{{\"id\":{i},\"name\":\"item {i}\",\"tags\":[\"a\",\"b\"],\"ok\":true}},"));
        i += 1;
    }
    s.push_str("{}]}");
    std::fs::write(&f, &s).unwrap();
    let script = format!("settle\nkey ctrl+end\n{}settle\n{}key left\ntype x\n{}", dump(&e, "end0.json"), dump(&e, "end.json"), dump(&e, "typed.json"));
    let (code, err) = run(&e, &script, &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    let e0 = state(&e, "end0.json");
    assert!(e0["active"]["display"]["lastCost"].as_u64().unwrap() <= (2 << 20) + (64 << 10), "one frame's work is bounded: {}", e0["active"]["display"]["lastCost"]);
    let end = state(&e, "end.json");
    let d = display(&end);
    assert!(d["note"].is_null(), "complete after settling: {d}");
    assert!(d["caret"]["sub"].as_u64().unwrap() > 1000, "the caret is on the line's last rows: {}", d["caret"]);
    assert_eq!(d["caret"]["line"], 1);
    let t = state(&e, "typed.json");
    assert!(t["active"]["display"]["lastCost"].as_u64().unwrap() <= 256 * 1024, "typing in the long line re-wraps a bounded part: {}", t["active"]["display"]["lastCost"]);
}

#[test]
fn idle_with_wrap_on_costs_nothing() {
    let e = env(json!({ "editor.wordWrap": "on" }));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, sample().repeat(200)).unwrap();
    let s = format!("blur\nsettle\n{}wait 2000\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, err) = run(&e, &s, &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(a["redraws"], b["redraws"]);
    assert_eq!(a["wakes"], b["wakes"]);
}

// ------------------------------------------------------------------------------ folding

const CODE: &str = "fn a() {\n    let x = 1;\n    if x > 0 {\n        y();\n    }\n}\n// #region Helpers\nfn b() {}\n// #endregion\nfn c() {\n    z();\n}\n";

fn folds(s: &Value) -> Vec<(u64, u64)> {
    display(s)["folds"].as_array().unwrap().iter().map(|f| (f[0].as_u64().unwrap(), f[1].as_u64().unwrap())).collect()
}

fn rows(s: &Value) -> Vec<u64> {
    display(s)["rows"].as_array().unwrap().iter().map(|r| r[0].as_u64().unwrap()).collect()
}

/// Every fold keybinding of VS Code, on indentation + `#region` ranges.
#[test]
fn fold_keybindings() {
    let e = env(json!({}));
    let f = e.ws.join("a.rs");
    std::fs::write(&f, CODE).unwrap();
    let steps: &[(&str, &str)] = &[
        ("key ctrl+g\ntext 3\nkey enter", "start.json"),
        ("key ctrl+shift+[", "fold1.json"),
        ("key ctrl+shift+[", "fold2.json"),
        ("key ctrl+shift+]", "unfold.json"),
        ("key ctrl+k ctrl+0", "all.json"),
        ("key ctrl+k ctrl+j", "none.json"),
        ("key ctrl+k ctrl+8", "regions.json"),
        ("key ctrl+k ctrl+9", "noregions.json"),
        ("key ctrl+k ctrl+[", "rec.json"),
        ("key ctrl+k ctrl+]", "unrec.json"),
        ("key ctrl+k ctrl+l", "toggle.json"),
        ("key ctrl+k ctrl+l", "toggle2.json"),
        ("key ctrl+k ctrl+1", "level1.json"),
    ];
    let mut s = String::from("settle\n");
    for (keys, name) in steps {
        s.push_str(keys);
        s.push('\n');
        s.push_str(&dump(&e, name));
    }
    let (code, err) = run(&e, &s, &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    let r = state(&e, "fold1.json");
    let ranges = r["folding"]["ranges"].as_array().unwrap().clone();
    let pairs: Vec<(u64, u64)> = ranges.iter().map(|x| (x[0].as_u64().unwrap(), x[1].as_u64().unwrap())).collect();
    assert_eq!(pairs, vec![(1, 5), (3, 4), (7, 9), (10, 11)], "indentation + region ranges: {ranges:?}");
    assert_eq!(ranges[2][2], "Region");
    assert_eq!(folds(&r), vec![(3, 4)], "Ctrl+Shift+[ folds the innermost region at the caret");
    assert!(!rows(&r).contains(&4), "line 4 is hidden: {:?}", rows(&r));
    let r2 = state(&e, "fold2.json");
    assert_eq!(folds(&r2), vec![(1, 5), (3, 4)], "again: the enclosing region");
    assert_eq!(caret(&r2).0, 1, "the caret leaves the hidden lines for the fold's header");
    assert_eq!(folds(&state(&e, "unfold.json")), vec![(3, 4)], "Ctrl+Shift+] unfolds at the caret");
    assert_eq!(folds(&state(&e, "all.json")), vec![(1, 5), (3, 4), (7, 9), (10, 11)], "Ctrl+K Ctrl+0 folds all");
    assert!(folds(&state(&e, "none.json")).is_empty(), "Ctrl+K Ctrl+J unfolds all");
    assert_eq!(folds(&state(&e, "regions.json")), vec![(7, 9)], "Ctrl+K Ctrl+8 folds the #region markers");
    assert!(folds(&state(&e, "noregions.json")).is_empty());
    assert_eq!(folds(&state(&e, "rec.json")), vec![(1, 5), (3, 4)], "Ctrl+K Ctrl+[ folds recursively");
    assert!(folds(&state(&e, "unrec.json")).is_empty(), "Ctrl+K Ctrl+] unfolds recursively");
    assert_eq!(folds(&state(&e, "toggle.json")), vec![(1, 5)], "Ctrl+K Ctrl+L toggles");
    assert!(folds(&state(&e, "toggle2.json")).is_empty());
    let l1 = folds(&state(&e, "level1.json"));
    assert_eq!(l1, vec![(7, 9), (10, 11)], "fold level 1 except the region holding the caret");
}

/// Edits inside a fold unfold it; search and go to line reveal (unfold) what they find.
#[test]
fn edits_search_and_goto_unfold() {
    let e = env(json!({}));
    let f = e.ws.join("a.rs");
    std::fs::write(&f, CODE).unwrap();
    let s = [
        "settle\nkey ctrl+k ctrl+0\n".to_string(),
        dump(&e, "all.json"),
        // Find a word inside a fold: the fold opens.
        "cmd actions.find\ntext z()\nkey enter\nkey escape\n".into(),
        dump(&e, "found.json"),
        // Go to a hidden line: its fold opens.
        "key ctrl+k ctrl+0\nkey ctrl+g\ntext 4\nkey enter\n".into(),
        dump(&e, "goto.json"),
        // Another program changes hidden lines (the document reloads through the edit path):
        // the fold opens (VS Code: edits inside a folded region expand it); the others stay.
        format!("key ctrl+k ctrl+0\nsettle\nwrite-file {} {}\nwait-for 10000 /active/text contains \"let w\"\n", p(&f), CODE.replace("let x", "let w").replace('\n', "\\n")),
        dump(&e, "edited.json"),
    ]
    .concat();
    let (code, err) = run(&e, &s, &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(folds(&state(&e, "all.json")).len(), 4);
    let found = state(&e, "found.json");
    assert!(!folds(&found).contains(&(10, 11)), "search revealed line 11: {:?}", folds(&found));
    assert_eq!(caret(&found).0, 11);
    let g = state(&e, "goto.json");
    assert_eq!(caret(&g).0, 4);
    assert!(!folds(&g).iter().any(|f| f.0 < 4 && 4 <= f.1), "go to line opened the folds around line 4: {:?}", folds(&g));
    let ed = state(&e, "edited.json");
    assert!(ed["active"]["text"].as_str().unwrap().contains("let w = 1"), "{}", ed["active"]["text"]);
    assert!(!folds(&ed).contains(&(1, 5)), "the edit inside fold 1-5 opened it: {:?}", folds(&ed));
    assert!(folds(&ed).contains(&(10, 11)), "a fold the edit did not touch stays: {:?}", folds(&ed));
}

/// Folds persist per file across restarts, keyed by path + the text's identity.
#[test]
fn folds_persist_for_the_same_text() {
    let e = env(json!({}));
    let f = e.ws.join("a.rs");
    std::fs::write(&f, CODE).unwrap();
    let (code, err) = run(&e, &format!("settle\nkey ctrl+k ctrl+0\nkey ctrl+k ctrl+8\nkey ctrl+shift+]\n{}", dump(&e, "first.json")), &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    let first = folds(&state(&e, "first.json"));
    assert!(!first.is_empty());
    let (code, err) = run(&e, &format!("settle\n{}", dump(&e, "second.json")), &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(folds(&state(&e, "second.json")), first, "restored after a restart");
    // Another text at that path: nothing is restored.
    std::fs::write(&f, format!("// new first line\n{CODE}")).unwrap();
    let (code, err) = run(&e, &format!("settle\n{}", dump(&e, "third.json")), &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert!(folds(&state(&e, "third.json")).is_empty(), "folds of another text are not applied");
}

/// `editor.foldingStrategy: auto` takes the language server's folding ranges.
#[test]
fn language_server_folding_ranges() {
    let e = env(json!({}));
    std::fs::create_dir_all(e.ws.join("src")).unwrap();
    let f = e.ws.join("src/main.rs");
    std::fs::write(&f, CODE).unwrap();
    let fake = json!({
        "caps": { "foldingRangeProvider": true },
        "responses": { "textDocument/foldingRange": { "result": [ { "startLine": 0, "endLine": 4 }, { "startLine": 6, "endLine": 8, "kind": "region" }, { "startLine": 9, "endLine": 10, "kind": "comment" } ] } }
    });
    let fake_cfg = e.root.join("fake.json");
    std::fs::write(&fake_cfg, fake.to_string()).unwrap();
    std::fs::write(e.cfg.join("settings.json"), json!({ "ferrum.lsp.servers": { "rust": { "command": env!("CARGO_BIN_EXE_ferrum-fake-lsp"), "args": [] } } }).to_string()).unwrap();
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &e.ws, true).unwrap();
    let s = format!(
        "wait-for 10000 /lsp/servers/0/status == \"Ready\"\nwait-for 5000 /lsp/activeTracked == true\nkey ctrl+k ctrl+0\nwait-for 5000 /folding/source == \"Lsp\"\n{}key ctrl+k ctrl+j\nkey ctrl+k ctrl+/\n{}",
        dump(&e, "lsp.json"),
        dump(&e, "comments.json")
    );
    let (code, err) = run_with(&e, &s, &[&p(&e.ws), &p(&f)], &[("FERRUM_FAKE_LSP", &p(&fake_cfg))]);
    assert_eq!(code, 0, "{err}");
    let st = state(&e, "lsp.json");
    let ranges: Vec<(u64, u64)> = st["folding"]["ranges"].as_array().unwrap().iter().map(|x| (x[0].as_u64().unwrap(), x[1].as_u64().unwrap())).collect();
    assert_eq!(ranges, vec![(1, 5), (7, 9), (10, 11)], "{}", st["folding"]);
    assert_eq!(folds(&state(&e, "comments.json")), vec![(10, 11)], "fold all block comments uses the server's kinds");
}

/// Folding with word wrap: the folded header's rows stay, the hidden lines' rows go; Down
/// from the header goes past the fold.
#[test]
fn folding_with_word_wrap() {
    let e = env(json!({ "editor.wordWrap": "wordWrapColumn", "editor.wordWrapColumn": 20 }));
    let f = e.ws.join("a.rs");
    let text = "fn long_header_name_that_wraps(argument_one: u32, argument_two: u32) {\n    first_body_line_is_long_enough_to_wrap_too();\n    second();\n}\nafter();\n";
    std::fs::write(&f, text).unwrap();
    let s = format!("settle\n{}key ctrl+shift+[\n{}key end\nkey end\nkey down\n{}", dump(&e, "open.json"), dump(&e, "folded.json"), dump(&e, "down.json"));
    let (code, err) = run(&e, &s, &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    let open = state(&e, "open.json");
    let header_rows = rows(&open).iter().filter(|&&r| r == 1).count();
    assert!(header_rows >= 3, "the header wraps: {:?}", rows(&open));
    let folded = state(&e, "folded.json");
    assert_eq!(folds(&folded), vec![(1, 3)]);
    let r = rows(&folded);
    assert_eq!(r.iter().filter(|&&x| x == 1).count(), header_rows, "the header keeps its rows");
    assert!(!r.contains(&2) && !r.contains(&3), "hidden lines have no rows: {r:?}");
    assert_eq!(caret(&state(&e, "down.json")).0, 4, "Down from the folded header's last row goes to line 4");
}

/// Chevrons: shown while the pointer is over the gutter (`mouseover`), a click folds /
/// unfolds; the `⋯` of a folded line tells how many lines it hides and unfolds on click.
#[test]
fn gutter_chevrons_and_placeholder() {
    let e = env(json!({}));
    let f = e.ws.join("a.rs");
    std::fs::write(&f, CODE).unwrap();
    let (code, err) = run(&e, &format!("settle\n{}", dump(&e, "geo.json")), &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    let g = state(&e, "geo.json");
    let lane = display(&g)["foldLane"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
    let lh = display(&g)["lineH"].as_f64().unwrap();
    let (x, y1) = (lane[0] + lane[2] / 2.0, lane[1] + lh * 0.5);
    let s = format!(
        "settle\n{}move {x} {y1}\nsettle\n{}click {x} {y1}\n{}",
        dump(&e, "before.json"),
        dump(&e, "hover.json"),
        dump(&e, "clicked.json")
    );
    let (code, err) = run(&e, &s, &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    let b = state(&e, "before.json");
    assert_eq!(b["folding"]["computed"], 0, "nothing computes ranges until they are needed");
    let h = state(&e, "hover.json");
    assert!(display(&h)["gutterHover"].as_bool().unwrap());
    assert!(h["folding"]["computed"].as_u64().unwrap() >= 1, "hovering the gutter computes the ranges for the chevrons");
    let c = state(&e, "clicked.json");
    assert_eq!(folds(&c), vec![(1, 5)], "a click on the chevron folds");
    let marker = display(&c)["foldMarkers"][0].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
    let (mx, my) = (marker[0] + marker[2] / 2.0, marker[1] + marker[3] / 2.0);
    let s = format!(
        "settle\nkey ctrl+shift+[\nmove {mx} {my}\nwait 800\n{}click {mx} {my}\n{}",
        dump(&e, "tip.json"),
        dump(&e, "unfolded.json")
    );
    let (code, err) = run(&e, &s, &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    let tip = state(&e, "tip.json");
    assert_eq!(tip["tooltip"]["shown"], "4 lines folded", "{}", tip["tooltip"]);
    assert!(folds(&state(&e, "unfolded.json")).is_empty(), "a click on ⋯ unfolds");
}

#[test]
fn idle_with_folds_costs_nothing() {
    let e = env(json!({ "editor.showFoldingControls": "always" }));
    let f = e.ws.join("a.rs");
    std::fs::write(&f, CODE.repeat(50)).unwrap();
    let s = format!("blur\nsettle\nkey ctrl+k ctrl+0\nsettle\n{}wait 2000\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, err) = run(&e, &s, &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(a["redraws"], b["redraws"]);
    assert_eq!(a["wakes"], b["wakes"]);
    assert_eq!(a["folding"]["computed"], b["folding"]["computed"], "no recomputation while idle");
}

// ------------------------------------------------------------------------------ minimap

fn mm(s: &Value) -> &Value {
    &s["active"]["minimapState"]
}

fn rect(v: &Value) -> Vec<f64> {
    v.as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect()
}

fn numbered(n: usize) -> String {
    (0..n).map(|i| format!("fn line_{i}() {{ let value = {i} * 2; }}\n")).collect()
}

#[test]
fn minimap_settings() {
    let cases = [
        (json!({}), "default"),
        (json!({ "editor.minimap.enabled": false }), "off"),
        (json!({ "editor.minimap.side": "left" }), "left"),
        (json!({ "editor.minimap.maxColumn": 30 }), "narrow"),
        (json!({ "editor.minimap.scale": 2 }), "scale2"),
    ];
    let mut widths = std::collections::HashMap::new();
    for (settings, name) in cases {
        let e = env(settings);
        let f = e.ws.join("a.rs");
        std::fs::write(&f, numbered(300)).unwrap();
        let (code, err) = run(&e, &format!("settle\n{}", dump(&e, "s.json")), &[&p(&f)]);
        assert_eq!(code, 0, "{err}");
        let s = state(&e, "s.json");
        let r = rect(&mm(&s)["rect"]);
        let t = rect(&display(&s)["text"]);
        match name {
            "off" => assert_eq!(r[2], 0.0, "editor.minimap.enabled: false"),
            "left" => assert!(r[2] > 0.0 && r[0] < t[0], "on the left of the text: {r:?} {t:?}"),
            _ => {
                assert!(r[2] > 0.0 && r[0] >= t[0] + t[2] - 0.5, "right of the text: {r:?} {t:?}");
                assert!(mm(&s)["layout"]["rowH"].as_f64().unwrap() >= 2.0);
            }
        }
        widths.insert(name, r[2]);
        if name == "scale2" {
            assert_eq!(mm(&s)["layout"]["rowH"], 4.0);
        }
    }
    // (: 30 columns + the 8 px decorations lane + a 10 px margin each
    // side; at most 72 px)
    assert!(widths["narrow"] <= 30.0 + 8.0 + 20.0 && widths["narrow"] < widths["default"], "maxColumn bounds the width: {widths:?}");
    assert!(widths["default"] <= 72.0, "{widths:?}");
}

/// The slider: shown on hover, a click centres it there, dragging scrolls the editor.
#[test]
fn minimap_click_drag_and_hover() {
    let e = env(json!({}));
    let f = e.ws.join("a.rs");
    std::fs::write(&f, numbered(3000)).unwrap();
    let (code, err) = run(&e, &format!("settle\n{}", dump(&e, "g.json")), &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    let g = state(&e, "g.json");
    let r = rect(&mm(&g)["rect"]);
    // (Low, but not so low that the slider would have to leave the minimap to centre.)
    let (x, ytop, ylow) = (r[0] + r[2] / 2.0, r[1] + 20.0, r[1] + r[3] * 0.7);
    let s = format!(
        "settle\nmove {x} {ytop}\n{}click {x} {ylow}\n{}drag {x} {ylow} {x} {}\n{}",
        dump(&e, "hover.json"),
        dump(&e, "clicked.json"),
        ylow - 100.0,
        dump(&e, "dragged.json")
    );
    let (code, err) = run(&e, &s, &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    let h = state(&e, "hover.json");
    assert_eq!(mm(&h)["hover"], true);
    let c = state(&e, "clicked.json");
    let top_c = c["active"]["scrollTop"].as_f64().unwrap();
    assert!(top_c > 0.0, "a click low in the minimap scrolls down");
    let lay = &mm(&c)["layout"];
    let slider_mid = r[1] + lay["sliderTop"].as_f64().unwrap() + lay["sliderH"].as_f64().unwrap() / 2.0;
    assert!((slider_mid - ylow).abs() < 3.0, "the slider is centred on the click: {slider_mid} vs {ylow}");
    let d = state(&e, "dragged.json");
    assert!(d["active"]["scrollTop"].as_f64().unwrap() < top_c, "dragging the slider up scrolls up");
}

/// `editor.minimap.size: fit` on a long document samples rows; the slider stays exact.
#[test]
fn minimap_fit_samples_with_an_exact_slider() {
    let e = env(json!({ "editor.minimap.size": "fit" }));
    let f = e.ws.join("a.rs");
    std::fs::write(&f, numbered(100_000)).unwrap();
    let (code, err) = run(&e, &format!("settle\nkey ctrl+end\n{}", dump(&e, "s.json")), &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    let s = state(&e, "s.json");
    let lay = &mm(&s)["layout"];
    assert_eq!(lay["sampled"], true);
    let r = rect(&mm(&s)["rect"]);
    let bottom = lay["sliderTop"].as_f64().unwrap() + lay["sliderH"].as_f64().unwrap();
    assert!(bottom <= r[3] + 1.0 && bottom > r[3] * 0.98, "at the end the slider reaches the bottom: {lay} in {r:?}");
}

/// Typing redraws only the minimap band of the edited row; a minimap over its frame budget
/// pauses with a visible note.
#[test]
fn minimap_damage_and_budget() {
    let e = env(json!({}));
    // Plain text: no re-highlighting lands in the middle of the measurement.
    let f = e.ws.join("a.txt");
    std::fs::write(&f, numbered(400)).unwrap();
    let s = format!(
        "settle\nkey ctrl+g\ntext 20\nkey enter\nsettle\ntype x\n{}cmd workbench.test.minimapBudget {{\"us\": 0}}\ntype y\ntype z\ntype w\nsettle\n{}",
        dump(&e, "typed.json"),
        dump(&e, "paused.json")
    );
    let (code, err) = run(&e, &s, &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    let t = state(&e, "typed.json");
    assert!(mm(&t)["lastBands"].as_u64().unwrap() <= 2, "one band (two when the row straddles) per keystroke: {}", mm(&t));
    let p = state(&e, "paused.json");
    assert_eq!(mm(&p)["paused"], "Minimap paused\nfor this file size", "{}", mm(&p));
}

/// A 100 MB file with the minimap on: per-key cost stays small, scrolling frames bounded,
/// idle costs nothing.
#[test]
fn huge_file_with_minimap() {
    let e = env(json!({}));
    let f = e.ws.join("huge.rs");
    {
        use std::io::Write;
        let mut w = std::io::BufWriter::new(std::fs::File::create(&f).unwrap());
        let mut n = 0;
        let mut i = 0u64;
        while n < 100 << 20 {
            let l = format!("    let value_{i} = compute({i}, \"text\") + other; // comment\n");
            w.write_all(l.as_bytes()).unwrap();
            n += l.len();
            i += 1;
        }
    }
    let s = format!(
        "settle\nkey ctrl+g\ntext 900000\nkey enter\nsettle\nbench-type 30\n{}bench-scroll 30 700 300 57\nblur\nsettle\n{}wait 1500\n{}",
        dump(&e, "typed.json"),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, err) = run(&e, &s, &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    let t = state(&e, "typed.json");
    assert!(t["benchType"]["median_ms"].as_f64().unwrap() < 25.0, "{}", t["benchType"]);
    assert!(mm(&t)["lastUs"].as_u64().unwrap() < 20_000, "{}", mm(&t));
    assert!(mm(&t)["paused"].is_null());
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    assert_eq!(a["redraws"], b["redraws"], "idle with the minimap repainted");
}

/// `editor.action.toggleMinimap` (VS Code's View > Appearance > Minimap) turns
/// `editor.minimap.enabled` off and on in the user settings; the View menu has it.
#[test]
fn toggle_minimap_writes_the_user_setting() {
    let e = env(json!({}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, sample()).unwrap();
    let s = format!("settle\n{}cmd editor.action.toggleMinimap\nsettle\n{}cmd editor.action.toggleMinimap\nsettle\n{}", dump(&e, "a.json"), dump(&e, "b.json"), dump(&e, "c.json"));
    let (code, out) = run(&e, &s, &[&p(&f)]);
    assert_eq!(code, 0, "{out}");
    let w = |n: &str| display(&state(&e, n))["minimap"][2].as_f64().unwrap_or(-1.0);
    assert!(w("a.json") > 0.0, "on by default");
    assert_eq!(w("b.json"), 0.0, "off after the toggle");
    assert!(w("c.json") > 0.0, "on again");
    let settings: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    assert_eq!(settings["editor.minimap.enabled"], json!(true), "{settings}");
    let menu = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/menu.rs")).unwrap();
    assert!(menu.contains("\"editor.action.toggleMinimap\""), "in the View menu");
}
