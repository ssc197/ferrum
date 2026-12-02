//! End-to-end tests of the Source Control view's Worktrees section (scripted headless mode,
//! real temporary repositories from the agent-worktrees fixture, isolated git configuration).

mod common;

#[path = "../../ferrum-workspace/tests/worktrees_fixture/mod.rs"]
mod worktrees_fixture;

use serde_json::Value;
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
