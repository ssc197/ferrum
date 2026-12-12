//! The title bar in narrow windows: the smallest window the platform layer
//! allows is 400x300 (`WindowConfig::min_size`); at that size and at two widths between it and
//! the full bar, no two items of the title bar overlap. Items go in this order as the window
//! narrows: the Agent mode button, the Share button, the command centre, then the menu titles
//! that no longer fit (whole titles only; there is no collapsed menu).

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};
use std::process::Command;

fn run(e: &Env, w: u32, h: u32) -> Value {
    let sp = e.root.join("script.txt");
    // two settles: the menu bar is measured when it is painted, the controls then follow it
    std::fs::write(&sp, format!("settle\nsettle\n{}", dump(e, "bar.json"))).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    c.arg("--no-render").arg("--size").arg(format!("{w}x{h}")).arg("--script").arg(&sp).arg(&e.ws);
    c.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn")
        .env("HOME", e.root.join("home"))
        .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()));
    let out = common::output(&mut c);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    state(e, "bar.json")
}

fn rect(v: &Value) -> [f64; 4] {
    let a = v.as_array().unwrap_or_else(|| panic!("no rect: {v}"));
    [a[0].as_f64().unwrap(), a[1].as_f64().unwrap(), a[2].as_f64().unwrap(), a[3].as_f64().unwrap()]
}

/// Every item of the bar as (name, rect).
fn items(st: &Value) -> Vec<(String, [f64; 4])> {
    let t = &st["titleBar"];
    let mut v: Vec<(String, [f64; 4])> = Vec::new();
    for (i, m) in t["menus"].as_array().unwrap().iter().enumerate() {
        v.push((format!("menu {i}"), rect(m)));
    }
    for c in t["controls"].as_array().unwrap() {
        v.push((c["id"].as_str().unwrap().to_string(), rect(&c["rect"])));
    }
    if t["commandCenter"]["visible"] == true {
        v.push(("commandCenter".into(), rect(&t["commandCenter"]["rect"])));
    }
    v
}

fn overlaps(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] < b[0] + b[2] - 0.5 && b[0] < a[0] + a[2] - 0.5 && a[1] < b[1] + b[3] - 0.5 && b[1] < a[1] + a[3] - 0.5
}

fn assert_no_overlap(st: &Value, w: u32) {
    let v = items(st);
    for (i, (na, ra)) in v.iter().enumerate() {
        assert!(ra[0] >= 0.0 && ra[0] + ra[2] <= w as f64 + 0.5, "{w}: {na} leaves the window: {ra:?}");
        for (nb, rb) in &v[i + 1..] {
            assert!(!overlaps(*ra, *rb), "{w}: {na} {ra:?} overlaps {nb} {rb:?}");
        }
    }
}

fn names(st: &Value) -> Vec<String> {
    st["titleBar"]["controls"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap().to_string()).collect()
}

#[test]
fn no_title_bar_items_overlap_at_the_minimum_size_and_between() {
    let e = env(true, "claude", json!([]));
    for w in [400, 520, 700, 1280] {
        let st = run(&e, w, 300);
        assert_no_overlap(&st, w);
        assert!(!st["titleBar"]["menus"].as_array().unwrap().is_empty(), "{w}: at least the first menu title stays");
        assert!(names(&st).contains(&"chat".to_string()), "{w}: Chat stays: {:?}", names(&st));
    }
}

#[test]
fn the_title_bar_gives_up_agent_mode_then_share_then_menus_as_it_narrows() {
    let e = env(true, "claude", json!([]));
    let wide = run(&e, 1280, 800);
    let n = names(&wide);
    assert!(n.contains(&"agentMode".to_string()) && n.contains(&"share".to_string()), "control: {n:?}");
    let all_menus = wide["titleBar"]["menus"].as_array().unwrap().len();
    let min = run(&e, 400, 300);
    let n = names(&min);
    assert!(!n.contains(&"agentMode".to_string()) && !n.contains(&"share".to_string()), "narrowest: {n:?}");
    assert_eq!(min["titleBar"]["commandCenter"]["visible"], false);
    let shown = min["titleBar"]["menus"].as_array().unwrap().len();
    assert!(shown >= 1 && shown <= all_menus, "{shown} of {all_menus}");
    // the order: at some width Agent mode is gone while Share is still there
    let mut seen_share_without_agent = false;
    // (a fine step: the widths where Share and the command centre trade places are a few pixels wide)
    for w in (420..=1100).step_by(8) {
        let st = run(&e, w, 300);
        let n = names(&st);
        // the order: the command centre outlasts Share, which outlasts Agent mode
        let cc = st["titleBar"]["commandCenter"]["visible"] == true;
        assert!(cc || !n.contains(&"share".to_string()), "{w}: Share outlived the command centre: {n:?}");
        assert!(cc || !n.contains(&"agentMode".to_string()), "{w}: Agent mode outlived the command centre: {n:?}");
        if n.contains(&"share".to_string()) && !n.contains(&"agentMode".to_string()) {
            seen_share_without_agent = true;
        }
        assert!(!(n.contains(&"agentMode".to_string()) && !n.contains(&"share".to_string())), "{w}: Agent mode outlived Share: {n:?}");
        assert_no_overlap(&st, w);
    }
    assert!(seen_share_without_agent, "Share outlasts Agent mode");
}
