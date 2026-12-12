//! Hover tooltips (VS Code's workbench hover) and the Explorer's long-name handling, on the
//! real `ferrum` binary in scripted headless mode (1280x800, sidebar 260 px wide).
//!
//! Layout used by the scripted pointer: title bar 30 px, tab strip 35 px (centre y = 47),
//! activity bar 48 px wide with 48 px cells, status bar 22 px high at the bottom, Explorer
//! rows 22 px high starting at y = 87.

mod common;

use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
}

const LONG: &str = "a-really-very-long-file-name-that-does-not-fit-in-the-narrow-explorer-sidebar-at-all-1234567890.config.json";

fn env() -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("work").join("proj");
    let cfg = root.join("cfg");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(ws.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(ws.join(LONG), "{}\n").unwrap();
    std::fs::write(ws.join("notes.txt"), "hello\n").unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, false).unwrap();
    Env { _dir: dir, root, ws, cfg }
}

fn n() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::SeqCst)
}

/// Runs `script`; `dump <name>` lines in it write `/tmp/.../<name>.json` states, returned by name.
struct Run {
    code: i32,
    err: String,
    states: std::collections::HashMap<String, Value>,
}

fn run(e: &Env, script: &str, files: &[PathBuf], shot: Option<&std::path::Path>, size: &str) -> Run {
    let sp = e.root.join(format!("script-{}.txt", n()));
    let mut text = String::new();
    let mut names = Vec::new();
    for line in script.lines() {
        if let Some(name) = line.strip_prefix("dump ") {
            text.push_str(&format!("dump-state {}\n", e.root.join(format!("{name}.json")).display()));
            names.push(name.to_string());
        } else {
            text.push_str(line);
            text.push('\n');
        }
    }
    std::fs::write(&sp, text).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    match shot {
        Some(p) => cmd.arg("--screenshot").arg(p),
        None => cmd.arg("--no-render"),
    };
    cmd.arg("--size").arg(size).arg("--script").arg(&sp).arg(&e.ws);
    for f in files {
        cmd.arg(f);
    }
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("HOME", e.root.join("home"))
        .env("FERRUM_LOG", "warn");
    let out = common::output(&mut cmd);
    let states = names
        .into_iter()
        .map(|nm| {
            let v = std::fs::read_to_string(e.root.join(format!("{nm}.json"))).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
            (nm, v)
        })
        .collect();
    Run { code: out.status.code().unwrap_or(-1), err: String::from_utf8_lossy(&out.stderr).into_owned(), states }
}

fn tail(s: &str) -> String {
    s.lines().rev().take(30).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n")
}

impl Run {
    fn tip(&self, name: &str) -> &Value {
        &self.states[name]["tooltip"]
    }
}

#[test]
fn tab_tooltip_shows_the_full_path_after_the_delay_and_leaves_no_timer() {
    let e = env();
    let file = e.ws.join("src/main.rs");
    let r = run(
        &e,
        "settle\nmove 330 47\ndump resting\nwait 700\ndump shown\nmove 700 400\ndump away\nmove 330 47\nwait 700\nkey ctrl+a\ndump key\nwait 700\ndump after_key\nmove 900 300\nmove 330 47\nwait 700\ndump again\nmove 900 300\nwait 50\ndump end",
        std::slice::from_ref(&file),
        None,
        "1280x800",
    );
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let path = file.display().to_string();
    // Resting on the tab: the timer is armed, nothing shown yet.
    assert_eq!(r.tip("resting")["armed"], true);
    assert!(r.tip("resting")["shown"].is_null());
    assert_eq!(r.tip("resting")["target"], path.as_str());
    // After the delay the tooltip shows exactly the full path (no `~`).
    // (A long path is wrapped onto several lines: the text without its line breaks.)
    assert_eq!(r.tip("shown")["shown"].as_str().map(|t| t.replace('\n', "")).as_deref(), Some(path.as_str()), "{}", r.tip("shown"));
    assert_eq!(r.tip("shown")["armed"], false);
    // Moving away hides it and no timer is left.
    assert!(r.tip("away")["shown"].is_null() && r.tip("away")["armed"] == false && r.tip("away")["target"].is_null());
    assert!(!r.states["away"]["timers"].as_array().unwrap().iter().any(|t| t == 10));
    // A key press hides it; the same item does not bring it back until the pointer left.
    assert!(r.tip("key")["shown"].is_null() && r.tip("key")["armed"] == false);
    assert!(r.tip("after_key")["shown"].is_null() && r.tip("after_key")["armed"] == false);
    // Leaving and coming back shows it again.
    assert_eq!(r.tip("again")["shown"].as_str().map(|t| t.replace('\n', "")).as_deref(), Some(path.as_str()));
    // At the end: no tooltip timer, nothing shown.
    assert!(r.tip("end")["shown"].is_null() && !r.states["end"]["timers"].as_array().unwrap().iter().any(|t| t == 10));
}

#[test]
fn untitled_tab_and_activity_status_bar_tooltips() {
    let e = env();
    let r = run(
        &e,
        "settle\ncmd workbench.action.files.newUntitledFile\nsettle\nmove 380 47\nwait 700\ndump tab\nmove 24 54\nwait 700\ndump explorer\nmove 24 102\nwait 700\ndump agents\nmove 24 150\nwait 700\ndump search\nmove 24 198\nwait 700\ndump scm\nmove 24 754\nwait 700\ndump manage\nhover-status status.editor.selection\nwait 700\ndump goto\nhover-status status.editor.mode\nwait 700\ndump mode\nmove 1100 400\nwait 50\ndump end",
        &[],
        None,
        "1280x800",
    );
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.tip("tab")["shown"], "Untitled-1");
    assert_eq!(r.tip("explorer")["shown"], "Explorer (Ctrl+Shift+E)");
    // Agent Customizations is second
    assert_eq!(r.tip("agents")["shown"], "Agent Customizations \u{2014} skills, MCP, plugins, hooks, routines");
    assert_eq!(r.tip("search")["shown"], "Search (Ctrl+Shift+F)");
    assert_eq!(r.tip("scm")["shown"], "Source Control (Ctrl+Shift+G)");
    assert_eq!(r.tip("manage")["shown"], "Manage");
    assert_eq!(r.tip("goto")["shown"], "Go to Line/Column (Ctrl+G)");
    assert_eq!(r.tip("mode")["shown"], "Select Language Mode");
    assert!(r.tip("end")["shown"].is_null());
    assert!(!r.states["end"]["timers"].as_array().unwrap().iter().any(|t| t == 10));
}

/// The title bar's Back / Forward buttons: "Go Back (key)" with the key from the keymap
/// (VS Code's Linux default is Ctrl+Alt+-, Windows' Alt+Left), shown below the button,
/// also while the button is disabled.
#[test]
fn back_and_forward_tooltips_name_their_keys() {
    let e = env();
    let r = run(&e, "settle\nmove-to /titleBar/back/rect\nwait 700\ndump back\nmove-to /titleBar/forward/rect\nwait 700\ndump forward", &[], None, "1280x800");
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.tip("back")["shown"], "Go Back (Ctrl+Alt+-)");
    assert_eq!(r.tip("forward")["shown"], "Go Forward (Ctrl+Shift+-)");
    // a user binding replaces the key in the tooltip
    std::fs::write(e.cfg.join("keybindings.json"), r#"[{ "key": "alt+left", "command": "workbench.action.navigateBack" }]"#).unwrap();
    let r = run(&e, "settle\nmove-to /titleBar/back/rect\nwait 700\ndump back", &[], None, "1280x800");
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.tip("back")["shown"], "Go Back (Alt+LeftArrow)");
    let tip = rect_of(&r.tip("back")["rect"]);
    let b = rect_of(&r.states["back"]["titleBar"]["back"]["rect"]);
    assert!(tip[1] >= b[1] + b[3], "below the button: {tip:?} {b:?}");
}

fn rect_of(v: &Value) -> Vec<f64> {
    v.as_array().unwrap_or_else(|| panic!("not a rect: {v}")).iter().map(|x| x.as_f64().unwrap()).collect()
}

#[test]
fn tab_close_split_and_explorer_buttons_and_rows() {
    let e = env();
    let file = e.ws.join("src/main.rs");
    // The long file's explorer row (src is expanded around the open file): from dump-state.
    let r = run(&e, "settle\ndump rows", std::slice::from_ref(&file), None, "1280x800");
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let rows = r.states["rows"]["sidebarViews"][0]["state"]["rows"].as_array().unwrap().clone();
    let i = rows.iter().position(|row| row["name"] == LONG).expect("long row");
    let r = run(
        &e,
        &format!("settle\nmove-to /sidebarViews/0/state/rows/{i}/rect\nwait 700\ndump row\nmove 560 47\nwait 50\nmove-to /editorGroups/0/split\nwait 700\ndump split\nmove 1100 500\nwait 50\ndump end"),
        &[file],
        None,
        "1280x800",
    );
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.tip("row")["shown"].as_str().unwrap().replace('\n', ""), e.ws.join(LONG).display().to_string());
    assert_eq!(r.tip("split")["shown"], "Split Editor Right (Ctrl+\\)");
    assert!(r.tip("end")["shown"].is_null());
}

#[test]
fn explorer_long_name_is_ellipsized_and_icons_and_twisties_render_at_every_width() {
    let e = env();
    let shots = std::env::var_os("FERRUM_TEST_SHOTS").map(PathBuf::from);
    // Side bar widths: 200, the default 248, 400. The sash is the 8 px gap right of the side
    // bar (x 60..308 by default): a drag from its middle sets the width.
    for (w, sash_to) in [(200, 60.0 + 200.0 + 4.0), (248, 0.0), (400, 60.0 + 400.0 + 4.0)] {
        // The side bar width is remembered per folder: every width starts from a clean state.
        let _ = std::fs::remove_file(e.cfg.join("ui-state.json"));
        let out = shots.clone().unwrap_or_else(|| e.root.join("shots")).join(format!("explorer-{w}.png"));
        let drag = if sash_to > 0.0 { format!("drag 312 400 {sash_to} 400\n") } else { String::new() };
        let script = format!("advance 500\nsettle\n{drag}move-to /sidebarViews/0/state/rows/1/rect\nwait 700\nshot {}\ndump s", out.display());
        let r = run(&e, &script, &[], Some(&out), "900x500");
        assert_eq!(r.code, 0, "width {w}: {}", tail(&r.err));
        assert!(out.is_file(), "no screenshot at width {w}");
        let img = std::fs::read(&out).unwrap();
        assert!(img.len() > 1000);
        // Every row has its mark / twistie inside the side bar, at's indent
        // (the row is inset 8 px, its content 8 px more), and the long name ends with an
        // ellipsis inside the side bar.
        let side = r.states["s"]["layout"]["sidebar"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
        assert_eq!(side[2], w as f64, "{side:?}");
        let (side_left, side_right) = (side[0], side[0] + side[2]);
        let rows = r.states["s"]["sidebarViews"][0]["state"]["rows"].as_array().expect("explorer rows");
        assert!(rows.len() >= 3, "width {w}: {rows:?}");
        for row in rows {
            let ic: Vec<f64> = row["icon"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
            assert!(ic[0] >= side_left + 16.0 && ic[0] + ic[2] <= side_right, "width {w}: icon {ic:?}");
            let lb: Vec<f64> = row["label"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
            assert!(lb[0] + lb[2] <= side_right - 8.0, "width {w}: label {lb:?} runs past the side bar");
            if let Some(t) = row["twistie"].as_array() {
                assert_eq!(t[0].as_f64().unwrap(), side_left + 16.0, "width {w}: twistie x");
                assert_eq!(t[2].as_f64().unwrap(), 12.0);
            }
        }
        let long = rows.iter().find(|r| r["name"] == LONG).expect("long row");
        let shown = long["shown"].as_str().unwrap();
        assert!(shown.ends_with('\u{2026}') && shown.len() < LONG.len(), "width {w}: {shown}");
        let short = rows.iter().find(|r| r["name"] == "notes.txt").unwrap();
        assert_eq!(short["shown"], "notes.txt");
        // The tooltip of the long row is on screen with the full path.
        assert_eq!(r.tip("s")["shown"].as_str().unwrap().replace('\n', ""), e.ws.join(LONG).display().to_string(), "width {w}");
    }
}

#[test]
fn tab_and_status_bar_tooltips_render_in_a_frame() {
    let e = env();
    let file = e.ws.join("src/main.rs");
    let dir = std::env::var_os("FERRUM_TEST_SHOTS").map(PathBuf::from).unwrap_or_else(|| e.root.join("shots"));
    for (name, hover) in [("tab-hover", "move 330 47"), ("status-hover", "hover-status status.editor.mode"), ("activity-hover", "move 24 102")] {
        let out = dir.join(format!("{name}.png"));
        let r = run(&e, &format!("advance 500\nsettle\n{hover}\nwait 700\nshot {}\ndump s", out.display()), std::slice::from_ref(&file), Some(&out), "900x500");
        assert_eq!(r.code, 0, "{}", tail(&r.err));
        assert!(r.tip("s")["shown"].is_string(), "{name}: {}", r.tip("s"));
        assert!(out.is_file());
    }
}
