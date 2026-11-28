//! A 10 MB single line (minified JSON) — the UI thread's CPU per key
//! and per frame stays bounded at any position of the line, with word wrap off and on
//! (the real binary, scripted headless; private config / state folders). The numbers are
//! printed (`--nocapture`); the bounds asserted are generous against a loaded machine
//! (the UI thread's own CPU time, not wall time) but far below the seconds these took.
#![cfg(unix)]

mod common;

use serde_json::{Value, json};
use std::path::PathBuf;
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
    let (ws, cfg) = (root.join("ws"), root.join("cfg"));
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(cfg.join("settings.json"), settings.to_string()).unwrap();
    Env { _dir: dir, root, ws, cfg }
}

fn run(e: &Env, script: &str, file: &std::path::Path) -> String {
    let script_path = e.root.join("script.txt");
    std::fs::write(&script_path, format!("wait-for 120000 /active/loaded == true\n{script}")).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render")
        .arg("--size")
        .arg("1000x700")
        .arg("--script")
        .arg(&script_path)
        .arg(file)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("FERRUM_LOG", "warn");
    let out = common::output(&mut cmd);
    let s = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "the script failed:\n{s}");
    s
}

/// `(median, max)` of the "thread CPU" part of each line starting with `tag`, in order.
fn cpu(out: &str, tag: &str) -> Vec<(f64, f64)> {
    let num = |s: &str, k: &str| -> f64 { s.split(k).nth(1).and_then(|r| r.trim_start().split(' ').next()).and_then(|n| n.parse().ok()).unwrap_or(f64::NAN) };
    out.lines()
        .filter(|l| l.starts_with(tag))
        .map(|l| {
            let t = l.split("thread CPU").nth(1).unwrap_or("");
            if tag == "bench-key" {
                let v = t.trim_start().split(' ').next().and_then(|n| n.parse().ok()).unwrap_or(f64::NAN);
                (v, v)
            } else {
                (num(t, "median"), num(t, "max"))
            }
        })
        .collect()
}

/// The two measurements never run at the same time (two 10 MB editors would measure each
/// other).
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The asserted bound of a median (ms of the UI thread's CPU): the target is 16 ms (met on a
/// quiet machine: see the printed numbers); the bound leaves room
/// for a loaded machine, where thread CPU time grows too (shared cores and caches).
const MEDIAN_BOUND: f64 = 25.0;

fn json_line() -> String {
    let mut text = String::from("{\"items\":[");
    let mut i = 0;
    while text.len() < 10 << 20 {
        text.push_str(&format!("{{\"id\":{i},\"name\":\"item {i}\",\"tags\":[\"a\",\"b\"],\"ok\":true}},"));
        i += 1;
    }
    text.push_str("{}]}");
    text
}

/// Typing on a 10 MB JSON line (wrap, minimap and folding off — and on) at its start,
/// its middle and its end: each key's event + paint is bounded.
#[test]
fn n5a_typing_on_a_10_mb_json_line_is_bounded_at_any_position() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let text = json_line();
    for (fold, mm) in [(false, false), (true, true)] {
        let e = env(json!({ "editor.wordWrap": "off", "editor.minimap.enabled": mm, "editor.folding": fold }));
        let f = e.ws.join("min.json");
        std::fs::write(&f, &text).unwrap();
        let s = "settle\nbench-type 10\nsettle\nbench-type 10\nkey ctrl+g\ntext 1:5000000\nkey enter\nsettle\nbench-type 10\nsettle\nbench-type 10\nkey ctrl+end\nsettle\nbench-type 10\nsettle\nbench-type 10\n";
        let out = run(&e, s, &f);
        let v = cpu(&out, "bench-type");
        eprintln!("long line folding={fold} minimap={mm}: start {:?} (again {:?}), middle {:?} ({:?}), end {:?} ({:?}) [thread CPU median, max ms]", v[0], v[1], v[2], v[3], v[4], v[5]);
        assert_eq!(v.len(), 6, "{out}");
        for (i, (med, max)) in v.iter().enumerate() {
            assert!(*med <= MEDIAN_BOUND, "long line folding={fold}: median {med} ms per key (bench {i}) > {MEDIAN_BOUND} ms\n{out}");
            assert!(*max <= 100.0, "long line folding={fold}: a key took {max} ms (bench {i})\n{out}");
        }
    }
}

/// Word wrap on, at the end of a 10 MB line: per key and per scroll frame bounded, and
/// no single frame over 100 ms after Ctrl+End (the rows near the caret first, the rest
/// progressively).
#[test]
fn n5b_wrap_at_the_end_of_a_10_mb_line_is_bounded() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let text = json_line();
    for mm in [false, true] {
        let e = env(json!({ "editor.wordWrap": "on", "editor.minimap.enabled": mm }));
        let f = e.ws.join("min.json");
        std::fs::write(&f, &text).unwrap();
        let s = "settle\nbench-key ctrl+end\nbench-frames 400\nsettle\nkey left\nbench-type 20\nbench-scroll 30 500 300 -57\nbench-key ctrl+home\nbench-frames 400\nsettle\nbench-scroll 30 500 300 57\n";
        let out = run(&e, s, &f);
        let keys = cpu(&out, "bench-key");
        let frames = cpu(&out, "bench-frames");
        let typed = cpu(&out, "bench-type");
        let scroll = cpu(&out, "bench-scroll");
        eprintln!("wrapped line minimap={mm}: ctrl+end {:?}, its frames {:?}; typing {:?}; scroll up {:?}; ctrl+home {:?}, frames {:?}; scroll down {:?} [thread CPU median, max ms]", keys[0], frames[0], typed[0], scroll[0], keys[1], frames[1], scroll[1]);
        for (what, (med, max)) in [("ctrl+end", keys[0]), ("frames after ctrl+end", frames[0]), ("ctrl+home", keys[1]), ("frames after ctrl+home", frames[1])] {
            assert!(max <= 100.0 && med <= 100.0, "wrapped line minimap={mm}: {what}: a frame took {max} ms\n{out}");
        }
        for (what, (med, max)) in [("typing at the end", typed[0]), ("scrolling up from the end", scroll[0]), ("scrolling down from the start", scroll[1])] {
            assert!(med <= MEDIAN_BOUND, "wrapped line minimap={mm}: {what}: median {med} ms > {MEDIAN_BOUND} ms\n{out}");
            assert!(max <= 100.0, "wrapped line minimap={mm}: {what}: max {max} ms\n{out}");
        }
    }
}
