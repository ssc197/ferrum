//! End-to-end tests of the Source Control view's Worktrees section (scripted headless mode,
//! real temporary repositories from the agent-worktrees fixture, isolated git configuration).

#[path = "agent_env/mod.rs"]
mod agent_env;
use agent_env::common;

#[path = "../../ferrum-workspace/tests/worktrees_fixture/mod.rs"]
mod worktrees_fixture;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use worktrees_fixture::Fixture;

struct Env {
    fx: Fixture,
    root: PathBuf,
    cfg: PathBuf,
    xdg: PathBuf,
}

/// The fixture repository and, beside it, the app's configuration and state folders.
fn env(fx: Fixture) -> Env {
    let root = fx.root().join("app");
    let cfg = root.join("cfg");
    let xdg = root.join("xdg");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&xdg).unwrap();
    // The repository-open scan (the size reminder) is off unless a test turns it on, so the
    // scan counts of the other tests stay those of Show / Refresh / actions.
    std::fs::write(cfg.join("settings.json"), json!({ "git.agentWorktrees.sizeReminder": 0 }).to_string()).unwrap();
    Env { fx, root, cfg, xdg }
}

/// Record a workspace-trust decision for `ws` (a folder with no decision gets the trust
/// prompt on first open).
fn record_trust(cfg: &Path, ws: &Path, trusted: bool) {
    let store = cfg.join("workspace-trust.json");
    let _ = std::fs::remove_file(&store);
    ferrum::trust::record_to(&store, ws, trusted).unwrap();
}

/// Existing scripts model a user who pauses before each key / click (the dialog input guard).
fn deliberate(script: &str) -> String {
    const STEPS: &[&str] = &["key", "click", "dblclick", "tripleclick", "rclick", "mclick", "altclick", "shiftclick", "ctrlclick", "mousedown", "mouseup", "tclick"];
    let mut out = String::new();
    for line in script.lines() {
        let op = line.split_whitespace().next().unwrap_or("");
        if STEPS.contains(&op) {
            out.push_str("advance 500\n");
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Run `script` (a `dump-state` is appended) on the window opened at `folder`; returns
/// (exit code, stderr, state).
fn run(e: &Env, folder: &Path, script: &str) -> (i32, String, Value) {
    run_raw(e, folder, &deliberate(script))
}

/// Run `script` exactly as written (no pause before keys).
fn run_raw(e: &Env, folder: &Path, script: &str) -> (i32, String, Value) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::SeqCst);
    let state = e.root.join(format!("state-{n}.json"));
    let script_path = e.root.join(format!("script-{n}.txt"));
    std::fs::write(&script_path, format!("{script}\ndump-state {}\n", state.display())).unwrap();
    let out = common::output(
        Command::new(env!("CARGO_BIN_EXE_ferrum"))
            .arg("--no-render")
            .arg("--script")
            .arg(&script_path)
            .arg(folder)
            .envs(e.fx.git_env())
            .env("FERRUM_CONFIG_DIR", &e.cfg)
            .env("FERRUM_STATE_DIR", e.cfg.join("state"))
            .env("XDG_DATA_HOME", &e.xdg)
            .env("FERRUM_LOG", "warn"),
    );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let v = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), stderr, v)
}

/// The user settings of the run.
fn settings(e: &Env, v: Value) {
    std::fs::write(e.cfg.join("settings.json"), v.to_string()).unwrap();
}

const WAIT_DONE: &str = "wait-state 30000 /scm/worktrees/busy false\n";

fn wt(st: &Value) -> &Value {
    let w = &st["scm"]["worktrees"];
    assert!(w.is_object(), "/scm/worktrees is {w}");
    w
}

/// The row whose path is `path` (compared canonically).
fn row<'a>(st: &'a Value, path: &Path) -> &'a Value {
    let want = ferrum_platform::paths::canonicalize(path).unwrap();
    wt(st)["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| ferrum_platform::paths::canonicalize(Path::new(r["path"].as_str().unwrap())).is_ok_and(|p| ferrum_platform::paths::eq(&p, &want)))
        .unwrap_or_else(|| panic!("no row for {} in {}", path.display(), wt(st)["rows"]))
}

#[test]
fn show_lists_every_worktree_with_its_badge() {
    let fx = worktrees_fixture::repo();
    let merged = fx.merged("m");
    fx.with_target(&merged);
    let unmerged = fx.unmerged("u");
    let dirty = fx.dirty("d");
    let e = env(fx);
    record_trust(&e.cfg, &e.fx.main, false);
    let script = format!("cmd git.worktrees.show\n{WAIT_DONE}");
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    assert_eq!(wt(&st)["rows"].as_array().unwrap().len(), 4, "{}", wt(&st));
    assert_eq!(row(&st, &merged)["badge"], "safe", "{}", row(&st, &merged));
    assert_eq!(row(&st, &unmerged)["badge"], "hasWork");
    assert_eq!(row(&st, &dirty)["badge"], "hasWork");
    assert!(row(&st, &dirty)["changes"].as_array().unwrap().iter().any(|c| c == "M README.md"), "{}", row(&st, &dirty));
    assert_eq!(row(&st, &e.fx.main)["protected"], true);
    assert_eq!(row(&st, &e.fx.main)["creator"], "main");
    assert_eq!(row(&st, &merged)["protected"], false);
    assert_eq!(row(&st, &merged)["creator"], "claudeCode");
    assert!(row(&st, &merged)["caches"]["target"].as_u64().unwrap() >= 3_000_000, "{}", row(&st, &merged));
    assert_eq!(row(&st, &unmerged)["lost"][0]["subject"], "add parser");
    assert_eq!(wt(&st)["expanded"], true);
    assert_eq!(wt(&st)["scans"], 1);
    assert_eq!(wt(&st)["error"], Value::Null);
    assert!(wt(&st)["lastRequest"].as_str().unwrap().contains("\"op\":\"scan\""), "{}", wt(&st)["lastRequest"]);
    assert!(wt(&st)["agentTotal"].as_u64().unwrap() >= 3_000_000);
}

#[test]
fn startup_runs_no_scan_and_show_runs_one() {
    let fx = worktrees_fixture::repo();
    fx.merged("m");
    let e = env(fx);
    record_trust(&e.cfg, &e.fx.main, false);
    // The repository-open scan is an allowed start (the size reminder); with the reminder off
    // nothing scans by itself.
    settings(&e, json!({ "git.agentWorktrees.sizeReminder": 0 }));
    let (code, err, st) = run(&e, &e.fx.main, "wait 500\n");
    assert_eq!(code, 0, "{err}");
    assert_eq!(wt(&st)["scans"], 0, "{}", wt(&st));
    assert_eq!(wt(&st)["busy"], false);
    assert_eq!(wt(&st)["lastRequest"], Value::Null);
    assert_eq!(wt(&st)["expanded"], false);
    let script = format!("wait 500\ncmd git.worktrees.show\n{WAIT_DONE}");
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    assert_eq!(wt(&st)["scans"], 1, "{}", wt(&st));
}

#[test]
fn a_window_in_a_linked_worktree_protects_it() {
    let fx = worktrees_fixture::repo();
    let merged = fx.merged("m");
    let unmerged = fx.unmerged("u");
    let e = env(fx);
    record_trust(&e.cfg, &merged, false);
    let script = format!("cmd git.worktrees.show\n{WAIT_DONE}");
    let (code, err, st) = run(&e, &merged, &script);
    assert_eq!(code, 0, "{err}");
    assert_eq!(row(&st, &merged)["protected"], true, "{}", wt(&st));
    assert_eq!(row(&st, &e.fx.main)["protected"], true);
    assert_eq!(row(&st, &unmerged)["protected"], false);
}

#[test]
fn actions_queue_behind_a_scan_and_are_not_dropped() {
    let fx = worktrees_fixture::repo();
    fx.merged("m");
    fx.unmerged("u");
    let e = env(fx);
    record_trust(&e.cfg, &e.fx.main, false);
    // The two refreshes arrive while the first scan runs: they merge into one queued scan.
    let script = format!(
        "cmd git.worktrees.show\ncmd git.worktrees.refresh\ncmd git.worktrees.refresh\n\
         assert-state /scm/worktrees/busy true\nassert-state /scm/worktrees/queuedScan true\n\
         assert-state /scm/worktrees/queuedActions 0\nassert-state /scm/worktrees/scans 1\n\
         wait-state 30000 /scm/worktrees/queuedScan false\n{WAIT_DONE}"
    );
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    assert_eq!(wt(&st)["scans"], 2, "{}", wt(&st));
    assert_eq!(wt(&st)["queuedScan"], false);
    assert_eq!(wt(&st)["rows"].as_array().unwrap().len(), 3);
}

/// Every painted text of one paint (`dump-painted`) and the side bar's rectangle.
fn painted(e: &Env, folder: &Path, script: &str) -> (Vec<Value>, [f64; 4], Value) {
    let out = e.root.join("painted.json");
    let _ = std::fs::remove_file(&out);
    let script = format!("{script}\ndump-painted {}\n", out.display());
    let (code, err, st) = run(e, folder, &script);
    assert_eq!(code, 0, "{err}");
    let items: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(&out).expect("painted written")).unwrap();
    let r: Vec<f64> = st["layout"]["sidebar"].as_array().expect("layout/sidebar").iter().map(|v| v.as_f64().unwrap()).collect();
    (items, [r[0], r[1], r[2], r[3]], st)
}

fn inside(r: &Value, s: [f64; 4]) -> bool {
    let a: Vec<f64> = r.as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    a[0] >= s[0] && a[1] >= s[1] && a[0] + a[2] <= s[0] + s[2] + 0.5 && a[1] + a[3] <= s[1] + s[3] + 0.5
}

/// No Ember or Rust fill or border in the side bar's list (below `top`; the Commit button
/// above it is a text button and keeps its Rust fill).
fn assert_no_ember(items: &[Value], side: [f64; 4], top: f64) {
    for i in items.iter().filter(|i| i["kind"] == "rect" && inside(&i["rect"], side) && i["rect"][1].as_f64().unwrap() >= top - 1.0) {
        for k in ["fill", "border"] {
            let c = i[k].as_str().unwrap().to_uppercase();
            assert!(!c.starts_with("#C8551F") && !c.starts_with("#B7410E") && !c.starts_with("#A3380B"), "{k}: {i}");
        }
    }
}

fn header_y(items: &[Value]) -> f64 {
    items.iter().find(|i| i["kind"] == "text" && i["text"].as_str().is_some_and(|t| t.starts_with("Worktrees"))).expect("a painted Worktrees header")["y"].as_f64().unwrap()
}

/// The Source Control list's rows as the view dumps them: (kind, [x, y, w, h]).
fn list_rows(st: &Value) -> Vec<(String, [f64; 4])> {
    let v = st["sidebarViews"].as_array().unwrap().iter().find(|v| v["state"]["listRows"].is_array()).expect("the Source Control view");
    v["state"]["listRows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let a: Vec<f64> = r["rect"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
            (r["kind"].as_str().unwrap().to_string(), [a[0], a[1], a[2], a[3]])
        })
        .collect()
}

fn selected(st: &Value) -> Value {
    st["sidebarViews"].as_array().unwrap().iter().find(|v| v["state"]["listRows"].is_array()).unwrap()["state"]["selected"].clone()
}

/// A fixture with two agent worktrees, shown and sized; returns the env.
fn shown() -> Env {
    let fx = worktrees_fixture::repo();
    let merged = fx.merged("m");
    fx.with_target(&merged);
    fx.unmerged("u");
    let e = env(fx);
    record_trust(&e.cfg, &e.fx.main, false);
    e
}

const SHOW: &str = "cmd git.worktrees.show\nwait-state 30000 /scm/worktrees/busy false\nsettle\n";

#[test]
fn the_section_paints_rows_and_marks() {
    let e = shown();
    // A wide side bar, so that the size breakdown on line 2 is not cut.
    let (_, _, st0) = painted(&e, &e.fx.main, SHOW);
    let sash: Vec<f64> = st0["layout"]["sashes"]["sidebar"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    let (sx, sy) = (sash[0] + sash[2] / 2.0, sash[1] + 200.0);
    let wide = format!("{SHOW}drag {sx} {sy} {} {sy}\nsettle\n", sx + 400.0);
    let (items, side, st) = painted(&e, &e.fx.main, &wide);
    let texts: Vec<&str> = items.iter().filter(|i| i["kind"] == "text").filter_map(|i| i["text"].as_str()).collect();
    let all = texts.join("\n");
    for want in ["Worktrees", "Safe to delete", "Has work", "(code ", "target "] {
        assert!(all.contains(want), "no {want:?} in {all}");
    }
    let header = texts.iter().find(|t| t.starts_with("Worktrees")).unwrap();
    assert!(header.contains(" · "), "{header}");
    assert_no_ember(&items, side, header_y(&items));
    assert_eq!(wt(&st)["error"], Value::Null);
    // The same with a row selected and hovered, then with the Refresh button hovered.
    let (_, rows) = {
        let (_, _, st) = painted(&e, &e.fx.main, SHOW);
        ((), list_rows(&st))
    };
    let (_, r) = rows.iter().find(|(k, _)| k.starts_with("Wt(")).unwrap();
    let (_, h) = rows.iter().find(|(k, _)| k == "WtHeader").unwrap();
    let script = format!("{SHOW}click {} {}\nmove {} {}\n", r[0] + 40.0, r[1] + 10.0, h[0] + h[2] - 20.0, h[1] + h[3] / 2.0);
    let (items, side, _) = painted(&e, &e.fx.main, &script);
    assert_no_ember(&items, side, header_y(&items));
    let script = format!("{SHOW}move {} {}\n", r[0] + 40.0, r[1] + 10.0);
    let (items, side, _) = painted(&e, &e.fx.main, &script);
    assert_no_ember(&items, side, header_y(&items));
}

#[test]
fn a_collapsed_section_builds_no_texts() {
    let e = shown();
    let (_, _, st) = painted(&e, &e.fx.main, SHOW);
    let (_, h) = list_rows(&st).into_iter().find(|(k, _)| k == "WtHeader").unwrap();
    assert!(wt(&st)["textsBuilt"].as_u64().unwrap() > 0, "an expanded section builds texts");
    // Show, collapse with a click on the header, then paint again: nothing more is built.
    let mid = e.root.join("mid.json");
    let script = format!("{SHOW}click {} {}\nsettle\ndump-state {}\n", h[0] + 40.0, h[1] + h[3] / 2.0, mid.display());
    let (items, _, st) = painted(&e, &e.fx.main, &script);
    let before: Value = serde_json::from_str(&std::fs::read_to_string(&mid).unwrap()).unwrap();
    assert_eq!(wt(&before)["expanded"], false, "{}", wt(&before));
    assert_eq!(wt(&st)["textsBuilt"], wt(&before)["textsBuilt"], "painting a collapsed section built texts");
    assert!(header_y(&items) > 0.0, "the header is painted");
    let texts: Vec<&str> = items.iter().filter(|i| i["kind"] == "text").filter_map(|i| i["text"].as_str()).collect();
    assert!(!texts.iter().any(|t| t.contains("Safe to delete")), "{texts:?}");
    // Never shown: no texts, and the header is there.
    let (items, _, st) = painted(&e, &e.fx.main, "cmd workbench.view.scm\nwait-for 30000 /statusById/status.scm.branch != null\nsettle\n");
    assert_eq!(wt(&st)["textsBuilt"], 0, "{}", wt(&st));
    assert_eq!(wt(&st)["expanded"], false);
    header_y(&items);
}

#[test]
fn row_names_win_at_every_side_bar_width() {
    let e = shown();
    for want in [240.0, 170.0, 320.0] {
        // The width is remembered between runs: measure it, then drag the sash.
        let (_, side, st) = painted(&e, &e.fx.main, SHOW);
        let sash: Vec<f64> = st["layout"]["sashes"]["sidebar"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
        let (sx, sy) = (sash[0] + sash[2] / 2.0, sash[1] + 200.0);
        let script = format!("{SHOW}drag {sx} {sy} {} {sy}\nsettle\n", sx + want - side[2]);
        let (items, side2, st) = painted(&e, &e.fx.main, &script);
        assert!((side2[2] - want).abs() < 2.0, "the side bar is {} wide, wanted {want}", side2[2]);
        let names: Vec<String> = wt(&st)["rows"].as_array().unwrap().iter().map(|r| Path::new(r["path"].as_str().unwrap()).file_name().unwrap().to_string_lossy().into_owned()).collect();
        let mut checked = 0;
        for (k, r) in list_rows(&st) {
            let Some(i) = k.strip_prefix("Wt(").and_then(|s| s.strip_suffix(')')).and_then(|s| s.parse::<usize>().ok()) else { continue };
            // The painted texts of this row, left to right.
            let mut row: Vec<(f64, f64, &str, f64)> = items
                .iter()
                .filter(|t| t["kind"] == "text")
                .filter(|t| t["x"].as_f64().unwrap() >= r[0] && t["y"].as_f64().unwrap() >= r[1] - 0.5 && t["y"].as_f64().unwrap() < r[1] + r[3] - 0.5)
                .filter(|t| t["x"].as_f64().unwrap() >= r[0] + 20.0 && t["x"].as_f64().unwrap() < r[0] + r[2])
                .map(|t| (t["x"].as_f64().unwrap(), t["width"].as_f64().unwrap(), t["text"].as_str().unwrap(), t["y"].as_f64().unwrap()))
                .collect();
            row.sort_by(|a, b| a.0.total_cmp(&b.0));
            let name = &names[i];
            let first = row.iter().find(|t| t.3 < r[1] + r[3] / 2.0).unwrap_or_else(|| panic!("no text on line 1 of {name} at {want}: {row:?}"));
            let stem = first.2.strip_suffix('…').unwrap_or(first.2);
            assert!(name.starts_with(stem) && !stem.is_empty(), "the name of {name} at {want} is {:?}", first.2);
            if want >= 240.0 {
                assert_eq!(first.2, name, "the whole name fits at {want}");
            }
            for w in row.windows(2) {
                if (w[0].3 - w[1].3).abs() < 0.5 {
                    assert!(w[0].0 + w[0].1 <= w[1].0 + 0.5, "overlap at {want}: {:?} and {:?}", w[0], w[1]);
                }
            }
            // Nothing leaves the side bar.
            for t in &row {
                assert!(t.0 + t.1 <= side2[0] + side2[2] + 0.5, "{t:?} leaves the side bar at {want}");
            }
            checked += 1;
        }
        assert!(checked >= 3, "rows checked at {want}: {checked}");
        // The clean-up button and its label stay inside the side bar, above the first row.
        let b: Vec<f64> = st.pointer(&format!("{}/wtHits/freeUp", scm_ptr(&st))).unwrap().as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
        assert!(b[0] >= side2[0] && b[0] + b[2] <= side2[0] + side2[2], "{b:?} at {want}");
        let l = items.iter().find(|t| t["kind"] == "text" && t["text"].as_str().is_some_and(|t| t.starts_with("Free up"))).unwrap_or_else(|| panic!("no label at {want}"));
        assert!(l["x"].as_f64().unwrap() >= b[0] && l["x"].as_f64().unwrap() + l["width"].as_f64().unwrap() <= b[0] + b[2], "{l} at {want}");
        let first = list_rows(&st).into_iter().find(|(k, _)| k.starts_with("Wt(")).unwrap().1;
        assert!(b[1] + b[3] <= first[1], "{b:?} covers the first row {first:?}");
    }
}

#[test]
fn a_header_click_toggles_expanded() {
    let e = shown();
    let (_, _, st) = painted(&e, &e.fx.main, SHOW);
    let (_, h) = list_rows(&st).into_iter().find(|(k, _)| k == "WtHeader").unwrap();
    let c = format!("click {} {}\n", h[0] + 40.0, h[1] + h[3] / 2.0);
    let script = format!("{SHOW}{c}assert-state /scm/worktrees/expanded false\n{c}assert-state /scm/worktrees/expanded true\n");
    let (code, err, _) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn a_click_on_the_second_line_selects_that_worktree() {
    let e = shown();
    let (_, _, st) = painted(&e, &e.fx.main, SHOW);
    let rows = list_rows(&st);
    let (i, (_, r)) = rows.iter().enumerate().find(|(_, (k, _))| k.starts_with("Wt(")).unwrap();
    assert!(rows[i + 1].0.starts_with("Wt("), "a next row exists");
    assert_eq!(r[3], 52.0, "two lines");
    // The second line is the lower half of the row; the next row starts below it.
    let script = format!("{SHOW}click {} {}\n", r[0] + 40.0, r[1] + r[3] - 4.0);
    let (_, _, st) = painted(&e, &e.fx.main, &script);
    assert_eq!(selected(&st), serde_json::json!(i), "{:?}", list_rows(&st));
}

// ---- actions ----------------------------------------------------------------------

fn path_arg(p: &Path) -> String {
    serde_json::json!({ "path": p.display().to_string() }).to_string()
}

fn rows_of(st: &Value) -> Vec<PathBuf> {
    wt(st)["rows"].as_array().unwrap().iter().map(|r| ferrum_platform::paths::canonicalize(Path::new(r["path"].as_str().unwrap())).unwrap_or_else(|_| PathBuf::from(r["path"].as_str().unwrap()))).collect()
}

fn has_row(st: &Value, p: &Path) -> bool {
    let want = ferrum_platform::paths::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    rows_of(st).iter().any(|r| ferrum_platform::paths::eq(r, &want))
}

fn branch_exists(e: &Env, b: &str) -> bool {
    !e.fx.git(&e.fx.main, &["branch", "--list", b]).trim().is_empty()
}

#[cfg(unix)]
#[test]
fn clean_up_removes_only_safe_rows() {
    let mut fx = worktrees_fixture::repo();
    let a = fx.merged("a");
    let b = fx.merged("b");
    let unmerged = fx.unmerged("u");
    let (locked, _) = fx.live_locked("l");
    let e = env(fx);
    record_trust(&e.cfg, &e.fx.main, false);
    // Confirm with a deliberate focus move, then Prune right away: it waits behind.
    let script = format!(
        "{SHOW}cmd git.worktrees.cleanSafe\nassert-state /modal/message \"Clean up 2 worktrees?\"\nkey Tab\nkey Enter\n\
         cmd git.worktrees.prune\nassert-state /scm/worktrees/queuedActions 1\n\
         wait-for 30000 /notifications contains \"Removed 2 worktrees, freed \"\n\
         wait-for 30000 /notifications contains \"Nothing to prune.\"\n{WAIT_DONE}"
    );
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    assert_eq!(rows_of(&st).len(), 3, "{}", wt(&st));
    for p in [&e.fx.main, &unmerged, &locked] {
        assert!(has_row(&st, p), "{} kept: {}", p.display(), wt(&st));
    }
    assert!(!a.exists() && !b.exists());
    assert!(unmerged.exists() && locked.exists());
    assert!(!branch_exists(&e, "claude/a") && branch_exists(&e, "claude/u"));
}

#[test]
fn cancel_deletes_nothing() {
    let fx = worktrees_fixture::repo();
    let merged = fx.merged("m");
    let unmerged = fx.unmerged("u");
    let e = env(fx);
    record_trust(&e.cfg, &e.fx.main, false);
    // Enter on the focused Cancel; then Escape on the Delete dialog.
    let script = format!(
        "{SHOW}cmd git.worktrees.cleanSafe\nassert-state /modal/default \"Cancel\"\nkey Enter\nassert-state /modal null\n\
         cmd git.worktrees.delete {}\nkey Escape\nassert-state /modal null\nwait 500\nsettle\n",
        path_arg(&unmerged)
    );
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    assert!(merged.exists() && unmerged.exists());
    assert_eq!(wt(&st)["scans"], 1, "{}", wt(&st));
    assert_eq!(wt(&st)["busy"], false);
    assert!(wt(&st)["lastRequest"].as_str().unwrap().contains("\"op\":\"scan\""), "{}", wt(&st)["lastRequest"]);
    assert_eq!(rows_of(&st).len(), 3);
}

/// An unmerged worktree with an edited README.md and an ignored `.env`.
fn lossy() -> (Env, PathBuf) {
    let fx = worktrees_fixture::repo();
    let u = fx.unmerged("u");
    std::fs::write(u.join("README.md"), "# fixture\nedited\n").unwrap();
    std::fs::write(u.join(".env"), "SECRET=1\n").unwrap();
    let exclude = fx.main.join(".git").join("info").join("exclude");
    std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    std::fs::write(&exclude, ".env\n").unwrap();
    let e = env(fx);
    record_trust(&e.cfg, &e.fx.main, false);
    (e, u)
}

#[test]
fn the_delete_dialog_lists_what_is_lost() {
    let (e, u) = lossy();
    let script = format!("{SHOW}cmd git.worktrees.delete {}\n", path_arg(&u));
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    let m = &st["modal"];
    assert_eq!(m["message"], "Delete 'u' and its work?", "{m}");
    let text = m["summary"].to_string();
    for want in ["add parser", "README.md", ".env", "This cannot be undone.", "claude/u (deleted)"] {
        assert!(text.contains(want), "no {want:?} in {text}");
    }
    assert_eq!(m["buttons"], serde_json::json!(["Delete Worktree and Branch", "Cancel"]));
    assert_eq!(m["irreversible"], serde_json::json!(["Delete Worktree and Branch"]));
    assert_eq!(m["default"], "Cancel");
    assert_eq!(m["selected"], "Cancel");
    // The input guard: an Enter right away does not delete anything.
    let raw = format!("{SHOW}cmd git.worktrees.delete {}\nkey Enter\nwait 500\nsettle\n", path_arg(&u));
    let (code, err, st) = run_raw(&e, &e.fx.main, &raw);
    assert_eq!(code, 0, "{err}");
    assert!(u.join(".env").exists());
    assert!(wt(&st)["lastRequest"].as_str().unwrap().contains("\"op\":\"scan\""), "{}", wt(&st)["lastRequest"]);
    assert_eq!(wt(&st)["scans"], 1);
}

#[test]
fn delete_after_confirmation_removes_work() {
    let (e, u) = lossy();
    let script = format!(
        "{SHOW}cmd git.worktrees.delete {}\nkey Tab\nassert-state /modal/selected \"Delete Worktree and Branch\"\nkey Enter\n\
         wait-for 30000 /notifications contains \"Removed 1 worktree\"\n{WAIT_DONE}",
        path_arg(&u)
    );
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    assert!(!u.exists(), "the folder is gone");
    assert!(!branch_exists(&e, "claude/u"), "the branch is gone");
    assert!(!has_row(&st, &u));
    assert!(wt(&st)["lastRequest"].as_str().unwrap().contains("\"op\":\"scan\""), "a scan follows the action");
}

#[test]
fn delete_build_cache_keeps_the_code() {
    let fx = worktrees_fixture::repo();
    let merged = fx.merged("m");
    let target = fx.with_target(&merged);
    let e = env(fx);
    record_trust(&e.cfg, &e.fx.main, false);
    let script = format!(
        "{SHOW}cmd git.worktrees.deleteCache {}\nwait-for 30000 /notifications contains \"Deleted build caches of\"\n{WAIT_DONE}",
        path_arg(&merged)
    );
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    assert!(!target.exists(), "target/ is gone");
    assert!(merged.join("README.md").exists(), "the code is kept");
    assert!(e.fx.outside.join("keep.txt").exists(), "nothing behind a symlink");
    assert!(has_row(&st, &merged));
}

#[test]
fn delete_build_cache_of_main_is_refused() {
    let fx = worktrees_fixture::repo();
    let target = fx.with_target(&fx.main.clone());
    let e = env(fx);
    record_trust(&e.cfg, &e.fx.main, false);
    let script = format!(
        "{SHOW}cmd git.worktrees.deleteCache {}\nwait 300\nsettle\n",
        path_arg(&e.fx.main)
    );
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    assert!(st["notifications"].to_string().contains("is the main worktree or this window's folder and is never deleted."), "{}", st["notifications"]);
    assert!(wt(&st)["lastRequest"].as_str().unwrap().contains("\"op\":\"scan\""), "no request: {}", wt(&st)["lastRequest"]);
    assert_eq!(wt(&st)["scans"], 1);
    assert!(target.join("a").exists(), "target/ intact");
}

#[cfg(unix)]
#[test]
fn prune_and_unlock() {
    let fx = worktrees_fixture::repo();
    let gone = fx.merged("gone");
    std::fs::remove_dir_all(&gone).unwrap();
    let (locked, _) = fx.dead_locked("d");
    let e = env(fx);
    record_trust(&e.cfg, &e.fx.main, false);
    let (code, err, st) = run(&e, &e.fx.main, SHOW);
    assert_eq!(code, 0, "{err}");
    assert_eq!(row(&st, &locked)["badge"], "inUse", "{}", wt(&st));
    assert_eq!(rows_of(&st).len(), 3, "{}", wt(&st));
    let script = format!(
        "{SHOW}cmd git.worktrees.prune\nassert-state /modal/message \"Prune 1 stale entry?\"\nkey Tab\nkey Enter\n\
         wait-for 30000 /notifications contains \"Pruned 1 stale entry.\"\n{WAIT_DONE}\
         cmd git.worktrees.unlock {}\nassert-state /modal null\nwait-for 30000 /notifications contains \"Unlocked 'd'.\"\n{WAIT_DONE}",
        path_arg(&locked)
    );
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    assert_eq!(rows_of(&st).len(), 2, "{}", wt(&st));
    assert_eq!(row(&st, &locked)["badge"], "safe", "{}", wt(&st));
}

/// A missing folder whose detached HEAD holds a commit no branch has. Prune
/// is refused without a dialog or a request, and names the row; its record stays.
#[test]
fn prune_refuses_when_a_missing_worktree_would_lose_commits() {
    let fx = worktrees_fixture::repo();
    let gone = fx.merged("p");
    fx.git(&gone, &["checkout", "-q", "--detach"]);
    fx.commit(&gone, "src/detached.rs", "pub fn d() {}\n", "detached work");
    std::fs::remove_dir_all(&gone).unwrap();
    let e = env(fx);
    record_trust(&e.cfg, &e.fx.main, false);
    let script = format!(
        "{SHOW}cmd git.worktrees.prune\nassert-state /modal null\n\
         wait-for 30000 /notifications contains \"Prune Stale Entries was not run: 'p' has 1 commit not in its branch, the upstream or main.\"\n{WAIT_DONE}"
    );
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    assert!(wt(&st)["lastRequest"].as_str().unwrap().contains("\"op\":\"scan\""), "no prune request: {}", wt(&st)["lastRequest"]);
    assert_eq!(wt(&st)["scans"], 1);
    assert!(e.fx.main.join(".git/worktrees/p/logs/HEAD").exists(), "its record is kept");
}

#[test]
fn delete_of_main_is_not_offered() {
    let fx = worktrees_fixture::repo();
    fx.merged("m");
    let e = env(fx);
    record_trust(&e.cfg, &e.fx.main, false);
    let script = format!("{SHOW}cmd git.worktrees.delete {}\nwait 300\nsettle\n", path_arg(&e.fx.main));
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["modal"], Value::Null);
    assert!(st["notifications"].to_string().contains("'main' is the main worktree or this window's folder and is never deleted."), "{}", st["notifications"]);
    assert_eq!(wt(&st)["scans"], 1);
}

/// The JSON pointer of the Source Control view's state.
fn scm_ptr(st: &Value) -> String {
    let i = st["sidebarViews"].as_array().unwrap().iter().position(|v| v["state"]["listRows"].is_array()).expect("the Source Control view");
    format!("/sidebarViews/{i}/state")
}

/// The list row (its index in `listRows`) that shows the worktree at `path`.
fn list_row_of(st: &Value, path: &Path) -> usize {
    let want = ferrum_platform::paths::canonicalize(path).unwrap();
    let rows = wt(st)["rows"].as_array().unwrap();
    let wi = rows.iter().position(|r| ferrum_platform::paths::canonicalize(Path::new(r["path"].as_str().unwrap())).is_ok_and(|p| ferrum_platform::paths::eq(&p, &want))).unwrap();
    list_rows(st).iter().position(|(k, _)| *k == format!("Wt({wi})")).unwrap()
}

fn wt_hits(st: &Value) -> Vec<String> {
    let mut v: Vec<String> = st.pointer(&format!("{}/wtHits", scm_ptr(st))).and_then(Value::as_object).map(|o| o.keys().cloned().collect()).unwrap_or_default();
    v.sort();
    v
}

#[test]
fn rows_offer_their_actions_inline_and_in_the_context_menu() {
    let e = shown();
    let merged = e.fx.main.join(".claude/worktrees/m");
    let unmerged = e.fx.main.join(".claude/worktrees/u");
    let (_, _, st) = painted(&e, &e.fx.main, SHOW);
    let v = scm_ptr(&st);
    let (lm, lu, l0) = (list_row_of(&st, &merged), list_row_of(&st, &unmerged), list_row_of(&st, &e.fx.main));
    let wi = |l: usize| list_rows(&st)[l].0.trim_start_matches("Wt(").trim_end_matches(')').to_string();
    let hover = |l: usize| format!("{SHOW}move-to {v}/listRows/{l}/rect\nsettle\n");
    // Hover: the merged row offers Delete Build Cache, the unmerged one Delete…, main nothing.
    let (_, _, st) = painted(&e, &e.fx.main, &hover(lm));
    assert_eq!(wt_hits(&st), vec![format!("deleteCache:{}", wi(lm)), "freeUp".into()], "{}", st.pointer(&v).unwrap());
    let (_, _, st) = painted(&e, &e.fx.main, &hover(lu));
    assert_eq!(wt_hits(&st), vec![format!("delete:{}", wi(lu)), "freeUp".into()]);
    let (_, _, st) = painted(&e, &e.fx.main, &hover(l0));
    assert_eq!(wt_hits(&st), vec!["freeUp"], "only the section's own button");
    // A click on Delete… asks.
    let script = format!("{}click-at {v}/wtHits/delete:{}\n", hover(lu), wi(lu));
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["modal"]["message"], "Delete 'u' and its work?");
    // The context menus.
    for (l, want) in [
        (lm, vec!["Delete Build Cache", "Copy Path", "Reveal in File Manager"]),
        (lu, vec!["Delete Worktree…", "Copy Path", "Reveal in File Manager"]),
        (l0, vec!["Copy Path", "Reveal in File Manager"]),
    ] {
        let (code, err, st) = run(&e, &e.fx.main, &format!("{SHOW}rclick-at {v}/listRows/{l}/rect\n"));
        assert_eq!(code, 0, "{err}");
        assert_eq!(st["contextMenu"], serde_json::json!(want));
    }
}

#[test]
fn the_header_offers_clean_up_and_prune() {
    let e = shown();
    let (_, _, st) = painted(&e, &e.fx.main, SHOW);
    let v = scm_ptr(&st);
    let h = list_rows(&st).iter().position(|(k, _)| k == "WtHeader").unwrap();
    let hover = format!("{SHOW}move-to {v}/listRows/{h}/rect\nsettle\n");
    let (_, _, st) = painted(&e, &e.fx.main, &hover);
    assert_eq!(wt_hits(&st), vec!["freeUp", "more", "refresh"], "the button is there: no second one in the header");
    // Collapsed: the button is gone, and the header offers the clean-up instead.
    let collapsed = format!("{hover}click-at {v}/listRows/{h}/rect\nsettle\n");
    let (items, _, st) = painted(&e, &e.fx.main, &collapsed);
    assert_eq!(wt_hits(&st), vec!["cleanUp", "more", "refresh"]);
    assert!(button_text(&items).is_none(), "{:?}", button_text(&items));
    let (code, err, st) = run(&e, &e.fx.main, &format!("{collapsed}click-at {v}/wtHits/cleanUp\n"));
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["modal"]["message"], "Clean up 1 worktree?");
    assert_eq!(st["modal"]["default"], "Cancel");
    let (code, err, st) = run(&e, &e.fx.main, &format!("{hover}click-at {v}/wtHits/more\n"));
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["contextMenu"], serde_json::json!(["Prune Stale Entries"]));
    // Nothing safe: no Clean Up, expanded or collapsed.
    let fx = worktrees_fixture::repo();
    fx.unmerged("u");
    let e = env(fx);
    record_trust(&e.cfg, &e.fx.main, false);
    let (_, _, st) = painted(&e, &e.fx.main, SHOW);
    let h = list_rows(&st).iter().position(|(k, _)| k == "WtHeader").unwrap();
    let hover = format!("{SHOW}move-to {v}/listRows/{h}/rect\nsettle\n");
    let (items, _, st) = painted(&e, &e.fx.main, &hover);
    assert_eq!(wt_hits(&st), vec!["more", "refresh"]);
    assert!(!list_rows(&st).iter().any(|(k, _)| k == "WtFree"), "{:?}", list_rows(&st));
    assert!(button_text(&items).is_none(), "{:?}", button_text(&items));
    let (_, _, st) = painted(&e, &e.fx.main, &format!("{hover}click-at {v}/listRows/{h}/rect\nsettle\n"));
    assert_eq!(wt_hits(&st), vec!["more", "refresh"]);
}

/// The painted text of the clean-up button.
fn button_text(items: &[Value]) -> Option<String> {
    items.iter().filter(|i| i["kind"] == "text").filter_map(|i| i["text"].as_str()).find(|t| t.starts_with("Free up") || t.starts_with("Clean up")).map(str::to_string)
}

/// The button is there without hovering, gives the amount of the confirmation it opens, and
/// Cancel deletes nothing. The same with the keyboard: Down from the header, Enter.
#[test]
fn the_clean_up_button_only_opens_the_confirmation() {
    let e = shown();
    let merged = e.fx.main.join(".claude/worktrees/m");
    let (items, side, st) = painted(&e, &e.fx.main, SHOW);
    let v = scm_ptr(&st);
    assert_eq!(wt_hits(&st), vec!["freeUp"], "nothing is hovered");
    let r = row(&st, &merged);
    let bytes = r["code"].as_u64().unwrap() + r["caches"].as_object().unwrap().values().map(|b| b.as_u64().unwrap()).sum::<u64>();
    let amount = ferrum_workspace::disk_usage::human_bytes(bytes);
    assert_eq!(button_text(&items).as_deref(), Some(format!("Free up {amount}").as_str()), "the safe row only");
    assert_no_ember(&items, side, header_y(&items));
    let rows = list_rows(&st);
    let h = rows.iter().position(|(k, _)| k == "WtHeader").unwrap();
    assert_eq!(rows[h + 1].0, "WtFree", "{rows:?}");
    let click = format!("click-at {v}/wtHits/freeUp\n");
    // Collapse and expand with the header, then Down to the button.
    let keys = format!("click-at {v}/listRows/{h}/rect\nclick-at {v}/listRows/{h}/rect\n{WAIT_DONE}key Down\nassert-state {v}/selected {}\nkey Enter\n", h + 1);
    for open in [click, keys] {
        let (code, err, st) = run(&e, &e.fx.main, &format!("{SHOW}{open}"));
        assert_eq!(code, 0, "{err}");
        assert_eq!(st["modal"]["message"], "Clean up 1 worktree?", "{open}");
        assert!(st["modal"]["summary"]["footer"].as_str().unwrap().starts_with(&format!("Frees about {amount}.")), "{}", st["modal"]);
        let scans = wt(&st)["scans"].clone();
        let script = format!("{SHOW}{open}assert-state /modal/selected \"Cancel\"\nkey Enter\nassert-state /modal null\nwait 500\nsettle\n");
        let (code, err, st) = run(&e, &e.fx.main, &script);
        assert_eq!(code, 0, "{err}");
        assert!(merged.join("target").exists() && branch_exists(&e, "claude/m"));
        assert_eq!(wt(&st)["scans"], scans, "no scan either");
        assert!(wt(&st)["lastRequest"].as_str().unwrap().contains("\"op\":\"scan\""), "{}", wt(&st)["lastRequest"]);
    }
    // Its tooltip says what it does.
    let (code, err, st) = run(&e, &e.fx.main, &format!("{SHOW}move-to {v}/wtHits/freeUp\nwait 900\n"));
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["tooltip"]["shown"], "Delete the worktrees that are safe to delete (asks first)", "{}", st["tooltip"]);
}

/// The chat's "···" menu leads to the list while a repository is open, and not elsewhere.
#[test]
fn the_chat_menu_opens_the_worktrees() {
    const ENTRY: &str = "Free Up Space from Agent Copies...";
    let fx = worktrees_fixture::repo();
    let merged = fx.merged("m");
    let e = env(fx);
    record_trust(&e.cfg, &e.fx.main, true);
    agent_settings(&e, json!([]), 0.0);
    let menu = format!("{}settle\nclick-at /chat/header/more\nsettle\n", agent_env::OPEN);
    let (code, err, st) = run(&e, &e.fx.main, &menu);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["contextMenu"], json!(["Follow Agent", "Review Changes", ENTRY, "Hide Chat"]));
    let pick = format!("{menu}key Down\nkey Down\nkey Down\nkey Enter\nwait-state 30000 /scm/worktrees/scans 1\n{WAIT_DONE}settle\n");
    let (code, err, st) = run(&e, &e.fx.main, &pick);
    assert_eq!(code, 0, "{err}");
    assert_eq!(wt(&st)["expanded"], true, "{}", wt(&st));
    assert!(st["layout"]["sidebar"].is_array(), "the side bar shows: {}", st["layout"]);
    assert_eq!(st["modal"], Value::Null);
    assert!(wt(&st)["lastRequest"].as_str().unwrap().contains("\"op\":\"scan\""), "{}", wt(&st)["lastRequest"]);
    assert!(merged.exists());
    // A folder that is no repository.
    let plain = e.root.join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    record_trust(&e.cfg, &plain, true);
    let (code, err, st) = run(&e, &plain, &menu);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["contextMenu"], json!(["Follow Agent", "Review Changes", "Hide Chat"]));
    // Agent Mode, on the repository: its header menu has no such entry.
    record_trust(&e.cfg, &e.fx.main, true);
    let script = "cmd ferrum.mode.agent\nsettle\nclick-at /chat/agentHeader/more\nsettle\n";
    let (code, err, st) = run(&e, &e.fx.main, script);
    assert_eq!(code, 0, "{err}");
    let menu = st["contextMenu"].to_string();
    assert!(menu.contains("Show All Chats of This Project...") && !menu.contains(ENTRY), "{menu}");
}

#[cfg(unix)]
#[test]
fn ineligible_rows_are_refused_without_a_dialog_or_a_request() {
    let mut fx = worktrees_fixture::repo();
    let unmerged = fx.unmerged("u");
    let (locked, _) = fx.live_locked("l");
    let e = env(fx);
    record_trust(&e.cfg, &e.fx.main, false);
    let script = format!(
        "{SHOW}cmd git.worktrees.delete {}\ncmd git.worktrees.deleteCache {}\nwait 300\nsettle\n",
        path_arg(&locked),
        path_arg(&unmerged)
    );
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["modal"], Value::Null);
    let notes = st["notifications"].to_string();
    assert!(notes.contains("'l' is in use."), "{notes}");
    assert!(notes.contains("'u' has no build caches to delete."), "{notes}");
    assert!(wt(&st)["lastRequest"].as_str().unwrap().contains("\"op\":\"scan\""), "no request: {}", wt(&st)["lastRequest"]);
    assert_eq!(wt(&st)["scans"], 1);
}

// ------------------------------------------------------------------------- the size reminder

fn reminder_env(setting: f64) -> (Env, PathBuf) {
    let fx = worktrees_fixture::repo();
    let merged = fx.merged("m");
    fx.with_target(&merged);
    let e = env(fx);
    record_trust(&e.cfg, &e.fx.main, false);
    settings(&e, json!({ "git.agentWorktrees.sizeReminder": setting }));
    (e, merged)
}

const REMINDER: &str = "scm.worktrees.reminder";

#[test]
fn the_reminder_appears_over_the_setting() {
    let (e, _) = reminder_env(0.001);
    let script = format!("wait-state 30000 /scm/worktrees/scans 1\n{WAIT_DONE}");
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    let total = wt(&st)["agentTotal"].as_u64().unwrap();
    assert!(total > 1_000_000, "{}", wt(&st));
    let want = format!("Agent worktrees {}", ferrum_workspace::disk_usage::human_bytes(total));
    assert_eq!(st["statusById"][REMINDER], want.as_str(), "{}", st["statusById"]);
    assert_eq!(wt(&st)["reminder"]["total"], total);
    let tip = st["statusTooltips"][REMINDER].as_str().unwrap();
    assert_eq!(tip, format!("Agent copies of this project (worktrees) use {}, more than 0.001 GB. Click to free up space.", ferrum_workspace::disk_usage::human_bytes(total)));
}

#[test]
fn the_reminder_stays_away_under_it() {
    let (e, _) = reminder_env(20.0);
    let script = format!("wait-state 30000 /scm/worktrees/scans 1\n{WAIT_DONE}wait 300\n");
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    assert!(st["statusById"].get(REMINDER).is_none(), "{}", st["statusById"]);
    assert_eq!(wt(&st)["scans"], 1, "the repository-open scan only");
    let (e, _) = reminder_env(0.0);
    let (code, err, st) = run(&e, &e.fx.main, "wait 800\n");
    assert_eq!(code, 0, "{err}");
    assert_eq!(wt(&st)["scans"], 0, "{}", wt(&st));
    assert!(st["statusById"].get(REMINDER).is_none());
}

#[test]
fn clicking_it_shows_the_section() {
    let (e, _) = reminder_env(0.001);
    let script = format!("wait-state 30000 /scm/worktrees/scans 1\n{WAIT_DONE}hover-status {REMINDER}\nclick-status {REMINDER}\n{WAIT_DONE}");
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    assert_eq!(wt(&st)["expanded"], true, "{}", wt(&st));
}

#[test]
fn idle_after_the_scan_costs_no_wakes() {
    let (e, _) = reminder_env(0.001);
    let a = e.root.join("idle-a.json");
    let script = format!("wait-state 30000 /scm/worktrees/scans 1\n{WAIT_DONE}settle\ndump-state {}\nwait 2000\n", a.display());
    let (code, err, after) = run_raw(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    let before: Value = serde_json::from_str(&std::fs::read_to_string(&a).unwrap()).unwrap();
    assert!(before["statusById"].get(REMINDER).is_some(), "the reminder is up: {}", before["statusById"]);
    assert_eq!(before["wakes"], after["wakes"], "idle wakes");
    assert_eq!(before["redraws"], after["redraws"], "idle frames");
}

// The notification when the total passes the limit (once per crossing).

/// Warning notices sent so far (`/scm/worktrees/reminder/notices`).
fn notices(st: &Value) -> u64 {
    wt(st)["reminder"]["notices"].as_u64().unwrap_or_else(|| panic!("no reminder.notices: {}", wt(st)["reminder"]))
}

fn limit_toasts(st: &Value) -> Vec<&Value> {
    st["toasts"].as_array().unwrap().iter().filter(|t| t["message"].as_str().is_some_and(|m| m.starts_with("Agent copies of this project (worktrees) use "))).collect()
}

/// One window on a fixture whose limit sits 400 kB above the worktrees' size at the start. The
/// fake agent runs one turn per entry of `grow`: each writes a file of that many bytes into an
/// agent worktree (and a reflog line, which marks the worktree as changed) and ends the turn,
/// which starts a scan. Returns the state after every scan (the repository-open one first).
fn crossing_run(grow: &[usize]) -> Vec<Value> {
    let fx = worktrees_fixture::repo();
    let merged = fx.merged("m");
    fx.with_target(&merged);
    let one = fx.unmerged("one");
    fx.with_target(&one);
    let e = env(fx);
    record_trust(&e.cfg, &e.fx.main, true);
    settings(&e, json!({ "git.agentWorktrees.sizeReminder": 0.001 }));
    let (code, err, st) = run(&e, &e.fx.main, &format!("wait-state 30000 /scm/worktrees/scans 1\n{WAIT_DONE}"));
    assert_eq!(code, 0, "{err}");
    let start = wt(&st)["agentTotal"].as_u64().unwrap();
    let limit_gb = (start + 400_000) as f64 / 1e9;
    let log = e.fx.main.join(".git/worktrees/one/logs/HEAD");
    let mut content = std::fs::read_to_string(&log).unwrap();
    let oid = e.fx.git(&one, &["rev-parse", "HEAD"]).trim().to_string();
    let big = one.join("grow.bin");
    let mut turns = Vec::new();
    for (i, n) in grow.iter().enumerate() {
        content.push_str(&format!("{oid} {oid} Agent <agent@example.com> {} +0000\tcommit: turn {i}\n", 1_700_000_000 + i));
        turns.push(json!([
            {"write_disk": {"path": big.to_string_lossy(), "content": "x".repeat(*n)}},
            {"write_disk": {"path": log.to_string_lossy(), "content": content.clone()}},
            {"text": "Done."}
        ]));
    }
    agent_settings(&e, Value::Array(turns), limit_gb);
    let mut script = format!("wait-state 30000 /scm/worktrees/scans 1\n{WAIT_DONE}{}", agent_env::OPEN);
    let dump = |k: usize| e.root.join(format!("after-{k}.json"));
    script.push_str(&format!("dump-state {}\n", dump(1).display()));
    for i in 0..grow.len() {
        script.push_str(&format!("type go\nkey enter\n{}wait-state 30000 /scm/worktrees/scans {}\n{WAIT_DONE}dump-state {}\n", agent_env::turn_done(i), i + 2, dump(i + 2).display()));
    }
    let (code, err, _) = run_raw(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    (1..=grow.len() + 1).map(|k| serde_json::from_str(&std::fs::read_to_string(dump(k)).unwrap()).unwrap()).collect()
}

#[test]
fn it_notifies_once_when_the_folder_opens_over_the_limit() {
    let (e, _) = reminder_env(0.001);
    let a = e.root.join("one.json");
    let script = format!("wait-state 30000 /scm/worktrees/scans 1\n{WAIT_DONE}dump-state {}\ncmd git.worktrees.show\nwait-state 30000 /scm/worktrees/scans 2\n{WAIT_DONE}", a.display());
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    let first: Value = serde_json::from_str(&std::fs::read_to_string(&a).unwrap()).unwrap();
    assert_eq!(notices(&first), 1, "{}", wt(&first)["reminder"]);
    let t = limit_toasts(&first);
    assert_eq!(t.len(), 1, "{}", first["toasts"]);
    let total = wt(&first)["agentTotal"].as_u64().unwrap();
    let want = format!("Agent copies of this project (worktrees) use {}. Free up space?", ferrum_workspace::disk_usage::human_bytes(total));
    assert_eq!(t[0]["message"], want.as_str());
    assert_eq!(t[0]["level"], "Warning");
    assert_eq!(t[0]["buttons"], json!(["Free Up Space"]));
    // A second scan that still finds it over does not notify again.
    assert_eq!(wt(&st)["scans"], 2);
    assert_eq!(notices(&st), 1, "{}", wt(&st)["reminder"]);
    assert_eq!(limit_toasts(&st).len(), 1, "{}", st["toasts"]);
}

#[test]
fn the_notification_button_shows_the_worktrees() {
    let (e, merged) = reminder_env(0.001);
    let script = format!("wait-state 30000 /scm/worktrees/scans 1\n{WAIT_DONE}click-toast Free Up Space\n{WAIT_DONE}");
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    assert_eq!(wt(&st)["expanded"], true, "{}", wt(&st));
    // It opens the list and deletes nothing, not even after a question.
    assert_eq!(st["modal"], Value::Null);
    assert!(wt(&st)["lastRequest"].as_str().unwrap().contains("\"op\":\"scan\""), "{}", wt(&st)["lastRequest"]);
    assert!(merged.exists());
}

#[test]
fn no_notification_under_the_limit_or_with_the_reminder_off() {
    let (e, _) = reminder_env(20.0);
    let (code, err, st) = run(&e, &e.fx.main, &format!("wait-state 30000 /scm/worktrees/scans 1\n{WAIT_DONE}wait 300\n"));
    assert_eq!(code, 0, "{err}");
    assert_eq!(notices(&st), 0);
    assert!(limit_toasts(&st).is_empty(), "{}", st["toasts"]);
    let (e, _) = reminder_env(0.0);
    let (code, err, st) = run(&e, &e.fx.main, "wait 800\n");
    assert_eq!(code, 0, "{err}");
    assert_eq!(notices(&st), 0);
    assert!(limit_toasts(&st).is_empty(), "{}", st["toasts"]);
    assert!(st["statusById"].get(REMINDER).is_none());
}

#[test]
fn growing_over_the_limit_notifies_once() {
    let s = crossing_run(&[1_000_000, 1_000_100]);
    assert_eq!(notices(&s[0]), 0, "under the limit at open: {}", wt(&s[0])["reminder"]);
    assert!(s[0]["statusById"].get(REMINDER).is_none());
    assert_eq!(notices(&s[1]), 1, "crossed: {}", wt(&s[1])["reminder"]);
    assert_eq!(limit_toasts(&s[1]).len(), 1, "{}", s[1]["toasts"]);
    assert!(s[1]["statusById"].get(REMINDER).is_some());
    assert_eq!(notices(&s[2]), 1, "still over: no second notice: {}", wt(&s[2])["reminder"]);
}

#[test]
fn dropping_under_and_crossing_again_notifies_again() {
    let s = crossing_run(&[1_000_000, 10, 1_000_000]);
    assert_eq!(notices(&s[1]), 1, "{}", wt(&s[1])["reminder"]);
    assert_eq!(notices(&s[2]), 1, "under again: {}", wt(&s[2])["reminder"]);
    assert!(s[2]["statusById"].get(REMINDER).is_none());
    assert_eq!(notices(&s[3]), 2, "crossed again: {}", wt(&s[3])["reminder"]);
}

/// Settings for a window whose fake agent runs `turns` (as the agent_env ones).
fn agent_settings(e: &Env, turns: Value, reminder: f64) {
    let script = e.root.join("fake.json");
    std::fs::write(&script, json!({ "profile": "claude", "turns": turns }).to_string()).unwrap();
    settings(
        e,
        json!({
            "git.agentWorktrees.sizeReminder": reminder,
            "ferrum.agent.defaultAgent": "fake",
            "ferrum.agent.customAgents": [{ "id": "fake", "name": "Fake Agent", "command": agent_env::FAKE, "args": [script.to_string_lossy()],
                "preferredMode": "default", "usesClientFs": false, "usesClientTerminal": false }],
        }),
    );
}

#[test]
fn a_turn_end_resizes_only_changed_worktrees() {
    let fx = worktrees_fixture::repo();
    let one = fx.unmerged("one");
    let two = fx.unmerged("two");
    fx.with_target(&one);
    fx.with_target(&two);
    let e = env(fx);
    record_trust(&e.cfg, &e.fx.main, true); // agents need a trusted folder
    // The fake agent writes one more (valid) reflog line of worktree `one`, as its commit
    // would (the stamp of a row is the mtime of its index and reflog), and ends its turn.
    let log = e.fx.main.join(".git/worktrees/one/logs/HEAD");
    let old = std::fs::read_to_string(&log).unwrap();
    let oid = e.fx.git(&one, &["rev-parse", "HEAD"]).trim().to_string();
    let content = format!("{old}{oid} {oid} Agent <agent@example.com> 1700000000 +0000\tcommit: agent turn\n");
    let turns = json!([[{"write_disk": {"path": log.to_string_lossy(), "content": content}}, {"text": "Done."}]]);
    agent_settings(&e, turns, 0.001);
    let script = format!(
        "wait-state 30000 /scm/worktrees/scans 1\n{WAIT_DONE}{}type go\nkey enter\n{}wait-state 30000 /scm/worktrees/scans 2\n{WAIT_DONE}",
        agent_env::OPEN,
        agent_env::turn_done(0),
    );
    let (code, err, st) = run_raw(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    let w = wt(&st);
    assert_eq!(w["scans"], 2, "{w}");
    assert!(w["lastRequest"].as_str().unwrap().contains("\"kind\":\"changed\""), "{}", w["lastRequest"]);
    let sized: Vec<&str> = w["lastSized"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert_eq!(sized.len(), 1, "only the worktree that changed is measured: {sized:?}");
    assert!(ferrum_platform::paths::eq(Path::new(sized[0]), &ferrum_platform::paths::canonicalize(&one).unwrap()), "{sized:?}");
    // The section is collapsed, so the turn end's scan is light: it judges
    // no row (no cherry, rev-list, status or process sweep) and the rows say so.
    assert!(w["lastRequest"].as_str().unwrap().contains("\"light\":true"), "{}", w["lastRequest"]);
    assert_eq!(w["lastJudged"], 0, "{w}");
    assert_eq!(row(&st, &one)["badge"], "notChecked", "{}", row(&st, &one));
    assert_eq!(row(&st, &one)["note"], "not checked yet");
}

/// The repository-open scan of a collapsed section is light; Show then runs
/// the full scan and judges every row; a later light scan keeps those judgements.
#[test]
fn a_collapsed_section_scans_light_and_show_judges() {
    let (e, merged) = reminder_env(0.001);
    let a = e.root.join("light.json");
    let script = format!(
        "wait-state 30000 /scm/worktrees/scans 1\n{WAIT_DONE}dump-state {}\ncmd git.worktrees.show\nwait-state 30000 /scm/worktrees/scans 2\n{WAIT_DONE}",
        a.display()
    );
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    let light: Value = serde_json::from_str(&std::fs::read_to_string(&a).unwrap()).unwrap();
    assert!(wt(&light)["lastRequest"].as_str().unwrap().contains("\"light\":true"), "{}", wt(&light)["lastRequest"]);
    assert_eq!(wt(&light)["lastJudged"], 0, "{}", wt(&light));
    assert_eq!(row(&light, &merged)["badge"], "notChecked");
    assert!(row(&light, &merged)["code"].as_u64().is_some(), "the agent row is sized: {}", row(&light, &merged));
    assert!(wt(&st)["lastRequest"].as_str().unwrap().contains("\"light\":false"), "{}", wt(&st)["lastRequest"]);
    assert_eq!(wt(&st)["lastJudged"], 2, "{}", wt(&st));
    assert_eq!(row(&st, &merged)["badge"], "safe", "{}", row(&st, &merged));
}

#[test]
fn expanding_after_a_light_scan_judges_the_rows() {
    let (e, merged) = reminder_env(0.001);
    let open = format!("wait-state 30000 /scm/worktrees/scans 1\n{WAIT_DONE}cmd workbench.view.scm\nsettle\n");
    let (_, _, st) = painted(&e, &e.fx.main, &open);
    assert_eq!(wt(&st)["expanded"], false, "{}", wt(&st));
    let (_, h) = list_rows(&st).into_iter().find(|(k, _)| k == "WtHeader").expect("a Worktrees header");
    let script = format!("{open}click {} {}\nwait-state 30000 /scm/worktrees/scans 2\n{WAIT_DONE}", h[0] + 40.0, h[1] + h[3] / 2.0);
    let (code, err, st) = run(&e, &e.fx.main, &script);
    assert_eq!(code, 0, "{err}");
    assert_eq!(wt(&st)["expanded"], true);
    assert_eq!(wt(&st)["lastJudged"], 2, "{}", wt(&st));
    assert_eq!(row(&st, &merged)["badge"], "safe");
}

// ------------------------------------------------------------------------------ measurement

/// Measurement for (run by hand):
/// `cargo test -p ferrum --test scm_worktrees measure_twenty_worktrees -- --ignored --nocapture`.
/// 20 agent worktrees, each with a 50 MiB `target/`, in a temporary fixture with an isolated
/// configuration; prints the wall time of a whole scripted window (start, Show, scan with
/// sizes, dump) next to the wall time of a window that does nothing, and the rows and total.
#[test]
#[ignore]
fn measure_twenty_worktrees() {
    let fx = worktrees_fixture::repo();
    let chunk = vec![b't'; 1 << 20];
    for i in 0..20 {
        let w = if i % 2 == 0 { fx.merged(&format!("m{i}")) } else { fx.unmerged(&format!("u{i}")) };
        let t = w.join("target");
        std::fs::create_dir_all(&t).unwrap();
        for n in 0..50 {
            std::fs::write(t.join(format!("f{n}")), &chunk).unwrap();
        }
    }
    let e = env(fx);
    record_trust(&e.cfg, &e.fx.main, false);
    let t0 = std::time::Instant::now();
    let (code, err, _) = run(&e, &e.fx.main, "settle\n");
    let idle = t0.elapsed();
    assert_eq!(code, 0, "{err}");
    let t1 = std::time::Instant::now();
    let (code, err, st) = run(&e, &e.fx.main, &format!("cmd git.worktrees.show\n{WAIT_DONE}settle\n"));
    let shown = t1.elapsed();
    assert_eq!(code, 0, "{err}");
    let rows = wt(&st)["rows"].as_array().unwrap().len();
    println!("MEASURE rows={rows} agentTotal={} empty_window={idle:?} show_window={shown:?} show_minus_empty={:?}", wt(&st)["agentTotal"], shown.saturating_sub(idle));
}

/// Screenshots for the review (run by hand; inspect the PNGs):
/// `FERRUM_SHOTS=/some/dir cargo test -p ferrum --test scm_worktrees worktrees_screenshots -- --ignored`.
/// A software-rendered window on a fixture with an isolated configuration.
#[cfg(unix)]
#[test]
#[ignore]
fn worktrees_screenshots() {
    let dir = PathBuf::from(std::env::var("FERRUM_SHOTS").unwrap_or_else(|_| "/tmp/ferrum-worktrees-shots".into()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut fx = worktrees_fixture::repo();
    let m = fx.merged("tidy-parser");
    fx.with_target(&m);
    let u = fx.unmerged("lexer-rewrite");
    std::fs::write(u.join("README.md"), "# fixture\nedited\n").unwrap();
    std::fs::write(u.join(".env"), "SECRET=1\n").unwrap();
    let exclude = fx.main.join(".git").join("info").join("exclude");
    std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    std::fs::write(&exclude, ".env\n").unwrap();
    fx.squashed("squashed-one");
    fx.dirty("dirty-one");
    let (locked, _pid) = fx.live_locked("busy-one");
    let _ = locked;
    let e = env(fx);
    record_trust(&e.cfg, &e.fx.main, false);
    settings(&e, json!({ "git.agentWorktrees.sizeReminder": 0.000001, "workbench.colorTheme": "Default Dark Modern" }));
    let script_path = e.root.join("shots.txt");
    let s = format!(
        "wait-state 30000 /scm/worktrees/scans 1\n{WAIT_DONE}cmd git.worktrees.show\n{WAIT_DONE}settle\nshot {a}\nadvance 600\ncmd git.worktrees.delete {p}\nsettle\nshot {b}\n",
        a = dir.join("section.png").display(),
        b = dir.join("delete-dialog.png").display(),
        p = path_arg(&u)
    );
    std::fs::write(&script_path, s).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .arg("--size")
        .arg("1400x860")
        .arg("--script")
        .arg(&script_path)
        .arg(&e.fx.main)
        .envs(e.fx.git_env())
        .env("FERRUM_RENDERER", "software")
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("XDG_DATA_HOME", &e.xdg)
        .env("FERRUM_LOG", "warn")
        .output()
        .unwrap();
    println!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success());
}
