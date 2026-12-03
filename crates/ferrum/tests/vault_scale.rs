//! The Vault section at scale (9 990 instances, close to the 10 000 limit):
//! it loads collapsed, paints only the rows on screen, keeps typing in the filter under the
//! frame budget, never rebuilds its rows on a repaint without a change, and costs nothing
//! while idle. The real `ferrum` in scripted mode; helpers in `vault_env`.
//!
//! The view also lists the user's own agent inventory (skills, subagents...): counts here
//! read `/vault/tree` only.

#[path = "vault_env/mod.rs"]
mod vault_env;

use vault_env::*;
use serde_json::{Value, json};

/// 5 templates × 666 projects × 3 environments.
const INSTANCES: usize = 9_990;

/// The window of these tests.
const WINDOW: &str = "resize 1400 860\n";

/// Shows the view and waits (5 s at most) for the snapshot and a frame that painted it.
const SHOWN_5S: &str = "cmd workbench.view.agentCustomizations\nwait-for 5000 /vault/loaded == true\nwait-for 5000 /vault/tree/painted > 0\n";

/// The typing measurement runs alone: the other tests of this file each run a `ferrum` with
/// 9 990 instances, and would measure themselves into its UI thread's CPU time (shared
/// cores and caches). They take this lock to read; the measurement takes it to write.
static ALONE: std::sync::RwLock<()> = std::sync::RwLock::new(());

fn seeded() -> Env {
    let e = env();
    assert_eq!(seed_many(&e, 5, 666), INSTANCES);
    e
}

fn tree(e: &Env, name: &str) -> Value {
    state(e, name)["vault"]["tree"].clone()
}

/// The Agent Customizations view's own dump.
fn view(e: &Env, name: &str) -> Value {
    let st = state(e, name);
    st["sidebarViews"].as_array().into_iter().flatten().find(|v| v["id"] == "workbench.view.agentCustomizations").map(|v| v["state"].clone()).unwrap_or(Value::Null)
}

fn rect(v: &Value) -> [f64; 4] {
    let a = v.as_array().unwrap_or_else(|| panic!("a rect: {v}"));
    [a[0].as_f64().unwrap(), a[1].as_f64().unwrap(), a[2].as_f64().unwrap(), a[3].as_f64().unwrap()]
}

fn n(v: &Value) -> u64 {
    v.as_u64().unwrap_or_else(|| panic!("a count: {v}"))
}

/// The painted rows of a tree dump (those with a rect).
fn painted_rows(t: &Value) -> Vec<Value> {
    t["list"].as_array().into_iter().flatten().filter(|r| r["rect"].is_array()).cloned().collect()
}

#[test]
fn ten_thousand_instances_load_and_show_collapsed() {
    let _shared = ALONE.read().unwrap_or_else(|e| e.into_inner());
    let e = seeded();
    let t0 = std::time::Instant::now();
    let (code, out) = run(&e, &format!("{WINDOW}{SHOWN_5S}settle\n{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    println!("ten_thousand_instances_load_and_show_collapsed: run {:.0} ms (start, load, show)", t0.elapsed().as_secs_f64() * 1000.0);
    let st = state(&e, "a.json");
    assert_eq!(st["vault"]["counts"]["instances"], INSTANCES);
    let t = &st["vault"]["tree"];
    println!("  rows {} painted {} builds {}", t["rows"], t["painted"], t["builds"]);
    // The no-keyring banner wraps to as many rows as its text needs (and shows only where
    // there is no keyring): count the rest.
    let rest = t["list"].as_array().unwrap().iter().filter(|r| r["kind"] != "Banner" && r["kind"] != "Link").count();
    assert_eq!(rest, 6, "the header and the 5 templates, all collapsed: {}", t["list"]);
    let templates: Vec<&Value> = t["list"].as_array().unwrap().iter().filter(|r| r["kind"] == "Template").collect();
    assert_eq!(templates.len(), 5);
    assert!(templates.iter().all(|r| r["expanded"] == false), "666 projects: collapsed: {}", t["list"]);
    assert_eq!(t["painted"], t["rows"], "every row of the collapsed section is on screen and painted");
}

#[test]
fn an_expanded_template_paints_only_what_is_visible() {
    let _shared = ALONE.read().unwrap_or_else(|e| e.into_inner());
    let e = seeded();
    let s = format!("{WINDOW}{SHOWN_5S}{}settle\n{}", cmd("vault.test.toggle", json!({"key": "t:t0"})), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let t = tree(&e, "a.json");
    println!("an_expanded_template_paints_only_what_is_visible: rows {} painted {}", t["rows"], t["painted"]);
    assert!(n(&t["rows"]) > 660, "the 666 projects of t0: {}", t["rows"]);
    assert!(n(&t["painted"]) > 0 && n(&t["painted"]) < 60, "only the rows on screen are painted: {}", t["painted"]);
    assert_eq!(painted_rows(&t).len() as u64, n(&t["painted"]), "the dump lists every painted row");
}

#[test]
fn typing_in_the_filter_stays_under_the_frame_budget() {
    let _alone = ALONE.write().unwrap_or_else(|e| e.into_inner());
    let e = seeded();
    // `bench-type 26` types "abcdefghijklmnopqrstuvwxyz" one key at a time: each prefix is a
    // substring of every project name, so every key matches all 9 990 and expands them all
    let s = format!(
        "{WINDOW}{SHOWN_5S}settle\ncmd agentCustomizations.focusFilter\nsettle\n{}bench-type 26\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run_rendered(&e, &s);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    let bench = &b["benchType"];
    println!("typing_in_the_filter_stays_under_the_frame_budget: {bench}");
    for l in out.lines().filter(|l| l.starts_with("bench-type")) {
        println!("  {l}");
    }
    let tb = &b["vault"]["tree"];
    let builds = n(&tb["builds"]) - n(&a["vault"]["tree"]["builds"]);
    println!("  builds during the 26 keys: {builds}; rows {} shown {}", tb["rows"], tb["shown"]);
    assert_eq!(bench["keys"], 26, "{bench}");
    assert_eq!(n(&tb["shown"]), INSTANCES as u64, "the typed text matches every instance: {tb}");
    assert!(n(&tb["rows"]) > INSTANCES as u64, "every project open under a filter: {}", tb["rows"]);
    // The CPU budgets are wall-clock measures: they fail on a busy machine,
    // release checklist), so they run only with `FERRUM_PERF=1`, alone, on a quiet machine.
    // They run on Unix only: thread CPU time is not measured on Windows.
    #[cfg(unix)]
    if std::env::var("FERRUM_PERF").is_ok_and(|v| v == "1") {
        let (med, p95) = (bench["cpu_median_ms"].as_f64().unwrap(), bench["cpu_p95_ms"].as_f64().unwrap());
        assert!(med < 8.0, "a key's UI-thread CPU, median {med:.3} ms (budget 8 ms): {bench}");
        assert!(p95 < 16.7, "a key's UI-thread CPU, p95 {p95:.3} ms (budget one 60 Hz frame): {bench}");
    }
    assert!(builds >= 26, "a stale cache would pass the upper bound: {builds} builds for 26 keys");
    assert!(builds <= 26 + 2, "the rows are built once per key at most: {builds} builds for 26 keys");
}

/// The script up to a painted, settled view of t0 expanded (the rows under the pointer
/// below are connection rows).
fn expanded_t0() -> String {
    format!("{WINDOW}{SHOWN_5S}{}settle\n", cmd("vault.test.toggle", json!({"key": "t:t0"})))
}

#[test]
fn a_repaint_without_a_change_does_not_rebuild_the_tree() {
    let _shared = ALONE.read().unwrap_or_else(|e| e.into_inner());
    let e = seeded();
    // a first run finds the rows' rects (the layout is the same in the second)
    let (code, out) = run(&e, &format!("{}{}", expanded_t0(), dump(&e, "rects.json")));
    assert_eq!(code, 0, "{out}");
    let rows = painted_rows(&tree(&e, "rects.json"));
    let moves: String = rows
        .iter()
        .filter(|r| r["kind"] == "Project")
        .take(10)
        .map(|r| {
            let [x, y, w, h] = rect(&r["rect"]);
            format!("move {} {}\n", x + w * 0.5, y + h * 0.5)
        })
        .collect();
    assert_eq!(moves.lines().count(), 10, "10 project rows on screen: {rows:?}");
    let s = format!("{}{}{moves}{}", expanded_t0(), dump(&e, "a.json"), dump(&e, "b.json"));
    let minute = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() / 60).unwrap_or(0);
    let minute_before = minute();
    let (code, out) = run(&e, &s);
    let ticked = minute() != minute_before;
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    println!(
        "a_repaint_without_a_change_does_not_rebuild_the_tree: builds {} -> {}, redraws {} -> {}",
        a["vault"]["tree"]["builds"], b["vault"]["tree"]["builds"], a["redraws"], b["redraws"]
    );
    assert!(n(&b["redraws"]) > n(&a["redraws"]), "the hover repainted the view");
    // the tree rebuilds once when the clock minute changes (its "x min ago" texts)
    let (ba, bb) = (n(&a["vault"]["tree"]["builds"]), n(&b["vault"]["tree"]["builds"]));
    assert!(bb == ba || (ticked && bb == ba + 1), "a hover repaints; it does not rebuild the rows: {ba} -> {bb} (minute changed: {ticked})");
}

#[test]
fn the_open_view_with_ten_thousand_instances_is_idle() {
    let _shared = ALONE.read().unwrap_or_else(|e| e.into_inner());
    let e = seeded();
    let s = format!("{WINDOW}{SHOWN_5S}settle\nwait 500\nblur\nwait 300\n{}wait 3000\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    println!("the_open_view_with_ten_thousand_instances_is_idle: wakes {} -> {}, redraws {} -> {}", a["wakes"], b["wakes"], a["redraws"], b["redraws"]);
    assert_eq!(a["vault"]["loaded"], true);
    assert_eq!(a["wakes"], b["wakes"], "the open view woke the UI");
    assert_eq!(a["redraws"], b["redraws"]);
    assert_eq!(a["timers"], b["timers"], "no timer armed while idle: {}", b["timers"]);
    assert_eq!(a["vault"]["events"], b["vault"]["events"]);
}

#[test]
fn scrolling_ten_thousand_rows_paints_a_window() {
    let _shared = ALONE.read().unwrap_or_else(|e| e.into_inner());
    let e = seeded();
    // "p" matches every project (and maybe some of the user's own skills and plugins, listed
    // after the section): scroll so the section's last row is the list's last one
    let filtered = format!("{WINDOW}{SHOWN_5S}{}settle\n", cmd("agentCustomizations.filter", json!({"text": "p"})));
    // a first run finds where the section starts in the list, unscrolled
    let (code, out) = run(&e, &format!("{filtered}{}", dump(&e, "top.json")));
    assert_eq!(code, 0, "{out}");
    let top = tree(&e, "top.json");
    let first = painted_rows(&top).into_iter().next().unwrap_or_else(|| panic!("the section is on screen unscrolled: {top}"));
    let [lx, ly, lw, lh] = rect(&view(&e, "top.json")["listRect"]);
    let [_, y, _, row_h] = rect(&first["rect"]);
    let section_top = y - n(&first["i"]) as f64 * row_h - ly;
    let end = section_top + n(&top["rows"]) as f64 * row_h - lh;
    let s = format!("{filtered}scroll {} {} {end}\nsettle\n{}", lx + lw * 0.5, ly + lh * 0.5, dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let t = tree(&e, "a.json");
    let painted = painted_rows(&t);
    println!("scrolling_ten_thousand_rows_paints_a_window: rows {} painted {} (scrolled {end} px)", t["rows"], t["painted"]);
    assert_eq!(n(&t["shown"]), INSTANCES as u64, "\"p\" matches every instance: {}", t["shown"]);
    assert!(n(&t["rows"]) > INSTANCES as u64, "every project open under a filter: {}", t["rows"]);
    assert!(n(&t["painted"]) > 0 && n(&t["painted"]) < 60, "a window of rows is painted: {}", t["painted"]);
    // X13: the dump lists the first 400 rows and every painted one; the largest index painted
    let last = painted.iter().max_by_key(|r| n(&r["i"])).expect("a painted row");
    assert_eq!(n(&last["i"]), n(&t["rows"]) - 1, "scrolled to the section's last row: {last}");
    let lr = rect(&view(&e, "a.json")["listRect"]);
    let r = rect(&last["rect"]);
    assert!(r[1] >= lr[1] - 0.5 && r[1] + r[3] <= lr[1] + lr[3] + 0.5, "the last row {r:?} is inside the list {lr:?}");
}
