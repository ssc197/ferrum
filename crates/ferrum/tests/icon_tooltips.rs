//! Icon-only buttons name themselves on hover (VS Code's wording, with the key where the
//! action has one): the real `ferrum` binary in scripted headless mode. Each test hovers
//! the button where the view painted it (rects from dump-state, never literal coordinates),
//! fires the tooltip timer by waiting past `workbench.hover.delay` (500 ms by default) and
//! asserts the tooltip is SHOWN with the text, not only that a lookup returns it.
//!
//! The chat's own buttons (copy, queue, gauge...) are in `icon_tooltips_chat.rs`; the title
//! bar, activity bar, tabs and status bar already have theirs in `tooltips.rs` and
//! `layout_controls.rs`.

mod common;

use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
}

fn env() -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(ws.join("src/main.rs"), "fn main() {}\nfn other() {}\n").unwrap();
    std::fs::write(ws.join("notes.txt"), "hello\n").unwrap();
    // A deterministic shell for the terminal test (Unix); user settings apply either way.
    std::fs::write(cfg.join("settings.json"), r#"{ "terminal.integrated.shell.linux": "/bin/bash", "terminal.integrated.shellArgs.linux": ["--norc", "--noprofile"] }"#).unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, false).unwrap();
    Env { _dir: dir, root, ws, cfg }
}

fn n() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::SeqCst)
}

struct Run {
    code: i32,
    err: String,
    states: HashMap<String, Value>,
}

/// Runs `script` in a 1280x800 window of the workspace (and `files`); `dump <name>` lines
/// write the state, returned by name.
fn run(e: &Env, script: &str, files: &[PathBuf]) -> Run {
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
    cmd.arg("--no-render").arg("--size").arg("1280x800").arg("--script").arg(&sp).arg(&e.ws);
    for f in files {
        cmd.arg(f);
    }
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", e.cfg.join("state")).env("HOME", e.root.join("home")).env("FERRUM_LOG", "warn");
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

fn shown(r: &Run, name: &str) -> Option<String> {
    r.states[name]["tooltip"]["shown"].as_str().map(str::to_string)
}

/// Every `{tip, rect}` of the array at `ptr` (a dump-state pointer), in order.
fn tips(st: &Value, ptr: &str) -> Vec<String> {
    st.pointer(ptr).and_then(Value::as_array).unwrap_or_else(|| panic!("no tips at {ptr}: {}", st.pointer(ptr).unwrap_or(&Value::Null))).iter().map(|t| t["tip"].as_str().unwrap().to_string()).collect()
}

/// For each `(tip in the dump, text shown)`: after `setup`, the pointer arrives from
/// elsewhere on the window, rests on that button for 700 ms, and the tooltip is SHOWN with
/// the text, below the button (and gone again once the pointer leaves).
fn hover_each(e: &Env, setup: &str, ptr: &str, files: &[PathBuf], expect: &[(&str, &str)]) {
    let r = run(e, &format!("{setup}dump base"), files);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let found = tips(&r.states["base"], ptr);
    for (dump_tip, want) in expect {
        let i = found.iter().position(|t| t == dump_tip).unwrap_or_else(|| panic!("no button \"{dump_tip}\" at {ptr}: {found:?}"));
        let script = format!("{setup}move 1000 600\nwait 50\nmove-to {ptr}/{i}/rect\nwait 700\ndump on\nmove 1000 600\nwait 50\ndump off");
        let r = run(e, &script, files);
        assert_eq!(r.code, 0, "{dump_tip}: {}", tail(&r.err));
        assert_eq!(shown(&r, "on").as_deref(), Some(*want), "{dump_tip}: {}", r.states["on"]["tooltip"]);
        assert!(r.states["on"]["tooltip"]["armed"] == false, "{dump_tip}: the timer fired");
        let (tip, btn) = (rect_of(&r.states["on"]["tooltip"]["rect"]), rect_at(&r.states["on"], ptr, i));
        assert!(tip[1] >= btn[1] + btn[3] - 1.0 || tip[1] + tip[3] <= btn[1] + 1.0, "{dump_tip}: beside, not over, the button: {tip:?} {btn:?}");
        assert!(shown(&r, "off").is_none(), "{dump_tip}: still shown after the pointer left");
        assert!(!r.states["off"]["timers"].as_array().unwrap().iter().any(|t| t == 10), "{dump_tip}: a tooltip timer is left");
    }
}

fn rect_of(v: &Value) -> Vec<f64> {
    v.as_array().unwrap_or_else(|| panic!("not a rect: {v}")).iter().map(|x| x.as_f64().unwrap()).collect()
}

fn rect_at(st: &Value, ptr: &str, i: usize) -> Vec<f64> {
    rect_of(&st.pointer(&format!("{ptr}/{i}/rect")).cloned().unwrap_or(Value::Null))
}

// ------------------------------------------------------------------ the Explorer header

/// No tooltip showed on the Explorer header's buttons (new file, new folder, refresh,
/// collapse): the pointer arrives from elsewhere in the window, the header shows its
/// buttons, and after 500 ms the tooltip is shown with VS Code's text.
#[test]
fn the_explorer_headers_buttons_show_their_tooltips_after_the_delay() {
    let e = env();
    let names = ["Collapse Folders in Explorer", "Refresh Explorer", "New Folder...", "New File..."];
    for (i, want) in names.iter().enumerate() {
        // focus away from the Explorer (the editor), pointer from the middle of the window
        let script = format!("settle\ncmd workbench.action.focusActiveEditorGroup\nsettle\nmove 900 500\nwait 50\nmove-to /sidebarViews/0/state/headerActions/{i}/rect\nwait 700\ndump on\nmove 900 500\nwait 50\ndump off");
        let r = run(&e, &script, &[]);
        assert_eq!(r.code, 0, "{}", tail(&r.err));
        assert_eq!(shown(&r, "on").as_deref(), Some(*want), "{}", r.states["on"]["tooltip"]);
        assert!(shown(&r, "off").is_none());
        assert!(!r.states["off"]["timers"].as_array().unwrap().iter().any(|t| t == 10));
    }
    // arriving at the button with no earlier pointer move at all (the first event is on it)
    let r = run(&e, "settle\nmove-to /sidebarViews/0/state/headerActions/3/rect\nwait 700\ndump on", &[]);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(shown(&r, "on").as_deref(), Some("New File..."), "{}", r.states["on"]["tooltip"]);
}

/// The buttons are painted while the pointer is on the header (the tooltip does not name
/// buttons the user cannot see): a screenshot-free check through the dumped state: the
/// header's actions exist, and the tooltip's target is one of them.
#[test]
fn the_explorers_tooltip_names_a_button_that_is_on_the_header() {
    let e = env();
    let r = run(&e, "settle\nmove-to /sidebarViews/0/state/headerActions/0/rect\nwait 700\ndump on", &[]);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let acts = r.states["on"]["sidebarViews"][0]["state"]["headerActions"].as_array().unwrap().clone();
    assert_eq!(acts.len(), 4, "{acts:?}");
    let tip = rect_of(&r.states["on"]["tooltip"]["rect"]);
    let hdr = rect_of(&acts[0]["rect"]);
    assert!(tip[1] >= hdr[1] + hdr[3] - 1.0, "below the header button: {tip:?} {hdr:?}");
}

// ------------------------------------------------------------------ Source Control

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").args(args).current_dir(dir).env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_TERMINAL_PROMPT", "0").output().expect("git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn scm_env() -> Env {
    let e = env();
    git(&e.ws, &["init", "-q", "-b", "master"]);
    git(&e.ws, &["config", "user.name", "Test"]);
    git(&e.ws, &["config", "user.email", "test@example.com"]);
    git(&e.ws, &["config", "commit.gpgsign", "false"]);
    git(&e.ws, &["add", "-A"]);
    git(&e.ws, &["commit", "-q", "-m", "init"]);
    std::fs::write(e.ws.join("notes.txt"), "changed\n").unwrap();
    e
}

const SCM: &str = "/sidebarViews/2/state";
const SCM_READY: &str = "settle\ncmd workbench.view.scm\nwait-for 20000 /sidebarViews/2/state/repo == true\nwait-for 20000 /sidebarViews/2/state/changes/0/status == \"M\"\nsettle\n";

#[test]
fn the_source_control_headers_buttons_show_their_tooltips() {
    let e = scm_env();
    hover_each(&e, SCM_READY, &format!("{SCM}/tips"), &[], &[("Refresh", "Refresh"), ("More Actions...", "More Actions...")]);
}

#[test]
fn a_changed_files_buttons_and_the_sections_buttons_show_their_tooltips() {
    let e = scm_env();
    // the buttons show while the pointer is on the row: rest on the file's row first
    let r = run(&e, &format!("{SCM_READY}dump rows"), &[]);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let rows = r.states["rows"].pointer(&format!("{SCM}/listRows")).and_then(Value::as_array).unwrap().clone();
    let file = rows.iter().position(|x| x["kind"].as_str().is_some_and(|k| k.starts_with("File("))).expect("a file row");
    let head = rows.iter().position(|x| x["kind"].as_str().is_some_and(|k| k.starts_with("Header("))).expect("a section header");
    let on_row = format!("{SCM_READY}move-to {SCM}/listRows/{file}/rect\nwait 50\nsettle\n");
    hover_each_after(&e, &on_row, &format!("{SCM}/tips"), &[("Open File", "Open File"), ("Discard Changes", "Discard Changes"), ("Stage Changes", "Stage Changes")]);
    let on_head = format!("{SCM_READY}move-to {SCM}/listRows/{head}/rect\nwait 50\nsettle\n");
    hover_each_after(&e, &on_head, &format!("{SCM}/tips"), &[("Stage All Changes", "Stage All Changes"), ("Discard All Changes", "Discard All Changes")]);
}

/// Like `hover_each`, but the buttons exist only while the pointer rests on a row: `setup`
/// ends with the pointer on it, and it goes from there to the button.
fn hover_each_after(e: &Env, setup: &str, ptr: &str, expect: &[(&str, &str)]) {
    let r = run(e, &format!("{setup}dump base"), &[]);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let found = tips(&r.states["base"], ptr);
    for (dump_tip, want) in expect {
        let i = found.iter().position(|t| t == dump_tip).unwrap_or_else(|| panic!("no button \"{dump_tip}\" at {ptr}: {found:?}"));
        let r = run(e, &format!("{setup}move-to {ptr}/{i}/rect\nwait 700\ndump on"), &[]);
        assert_eq!(r.code, 0, "{dump_tip}: {}", tail(&r.err));
        assert_eq!(shown(&r, "on").as_deref(), Some(*want), "{dump_tip}: {}", r.states["on"]["tooltip"]);
    }
}

// ------------------------------------------------------------------ Search

const SEARCH: &str = "/sidebarViews/1/state";

#[test]
fn the_search_views_buttons_and_toggles_show_their_tooltips() {
    let e = env();
    hover_each(
        &e,
        "settle\ncmd workbench.view.search\nsettle\n",
        &format!("{SEARCH}/tips"),
        &[],
        &[
            ("Toggle Search Details", "Toggle Search Details (Ctrl+Shift+J)"),
            ("Refresh", "Refresh"),
            ("Clear Search Results", "Clear Search Results"),
            ("Collapse All", "Collapse All"),
            ("Toggle Replace", "Toggle Replace"),
            ("Match Case", "Match Case (Alt+C)"),
            ("Match Whole Word", "Match Whole Word (Alt+W)"),
            ("Use Regular Expression", "Use Regular Expression (Alt+R)"),
        ],
    );
}

// ------------------------------------------------------------------ the find widget

#[test]
fn the_find_widgets_buttons_show_their_tooltips() {
    let e = env();
    let file = e.ws.join("src/main.rs");
    hover_each(
        &e,
        "settle\ncmd actions.find\nsettle\n",
        "/active/find/tips",
        std::slice::from_ref(&file),
        &[
            ("Toggle Replace", "Toggle Replace"),
            ("Match Case (Alt+C)", "Match Case (Alt+C)"),
            ("Match Whole Word (Alt+W)", "Match Whole Word (Alt+W)"),
            ("Use Regular Expression (Alt+R)", "Use Regular Expression (Alt+R)"),
            ("Previous Match (Shift+Enter)", "Previous Match (Shift+Enter)"),
            ("Next Match (Enter)", "Next Match (Enter)"),
            ("Close (Escape)", "Close (Escape)"),
        ],
    );
}

/// The find widget's key text is the keymap's: after a rebind the
/// tooltip names the new key.
#[test]
fn the_find_widgets_tooltip_follows_a_rebind() {
    let e = env();
    std::fs::write(e.cfg.join("keybindings.json"), r#"[{"key": "ctrl+alt+m", "command": "toggleFindCaseSensitive"}]"#).unwrap();
    let file = e.ws.join("src/main.rs");
    hover_each(&e, "settle\ncmd actions.find\nsettle\n", "/active/find/tips", std::slice::from_ref(&file), &[("Match Case (Ctrl+Alt+M)", "Match Case (Ctrl+Alt+M)"), ("Match Whole Word (Alt+W)", "Match Whole Word (Alt+W)")]);
}

/// The find widget keeps its last painted rect when the group is not
/// painted (Agent Mode): the old spot of "Match Case" shows no tooltip there.
#[test]
fn a_stale_find_widget_gives_no_tooltip_in_agent_mode() {
    let e = env();
    let file = e.ws.join("src/main.rs");
    let setup = "settle\ncmd actions.find\nsettle\n";
    let r = run(&e, &format!("{setup}dump base"), std::slice::from_ref(&file));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let found = tips(&r.states["base"], "/active/find/tips");
    let i = found.iter().position(|t| t.starts_with("Match Case")).expect("Match Case");
    let script = format!("{setup}cmd ferrum.mode.agent\nsettle\nmove 900 600\nwait 50\nmove-to /active/find/tips/{i}/rect\nwait 700\ndump on");
    let r = run(&e, &script, std::slice::from_ref(&file));
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(r.states["on"]["mode"], "agent");
    assert!(shown(&r, "on").is_none(), "a tooltip over a find widget that is not on screen: {}", r.states["on"]["tooltip"]);
}

/// The Explorer's header keeps its rects too: Agent Mode paints the nav where the side bar
/// was, and no Explorer tooltip shows there.
#[test]
fn a_stale_explorer_header_gives_no_tooltip_in_agent_mode() {
    let e = env();
    let setup = "settle\ncmd workbench.view.explorer\nsettle\n";
    let r = run(&e, &format!("{setup}dump base"), &[]);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let script = format!("{setup}cmd ferrum.mode.agent\nsettle\nmove 900 600\nwait 50\nmove-to /sidebarViews/0/state/headerActions/0/rect\nwait 700\ndump on");
    let r = run(&e, &script, &[]);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert!(shown(&r, "on").is_none(), "{}", r.states["on"]["tooltip"]);
}

/// The Replace and Replace All buttons of the find widget (shown once Replace is open).
#[test]
fn the_find_widgets_replace_buttons_show_their_tooltips() {
    let e = env();
    let file = e.ws.join("src/main.rs");
    hover_each(&e, "settle\ncmd editor.action.startFindReplaceAction\nsettle\n", "/active/find/tips", std::slice::from_ref(&file), &[("Replace (Enter)", "Replace (Enter)"), ("Replace All (Ctrl+Alt+Enter)", "Replace All (Ctrl+Alt+Enter)")]);
}

/// A search result's Replace and Replace All (shown on the selected row while Replace is
/// open) and a Customize button and a Routines button.
#[test]
fn the_search_rows_buttons_show_their_tooltips() {
    let e = env();
    let go = |downs: usize| format!("settle\nkey ctrl+shift+h\ntype fn\nwait-for 15000 {SEARCH}/results >= 2\nkey tab\ntype x\n{}settle\n", "key down\n".repeat(downs));
    // the first row is the file's (Replace All), the next its matches' (Replace)
    hover_each_after(&e, &go(1), &format!("{SEARCH}/tips"), &[("Replace All", "Replace All (Ctrl+Alt+Enter)"), ("Dismiss", "Dismiss")]);
    hover_each_after(&e, &go(2), &format!("{SEARCH}/tips"), &[("Replace", "Replace")]);
}

/// The index of the sidebar view `id` in the dump.
fn view_ptr(e: &Env, setup: &str, id: &str) -> String {
    let r = run(e, &format!("{setup}dump base"), &[]);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let i = r.states["base"]["sidebarViews"].as_array().unwrap().iter().position(|v| v["id"] == id).unwrap_or_else(|| panic!("no view {id}"));
    format!("/sidebarViews/{i}/state")
}

#[test]
fn a_customize_button_and_a_routines_button_show_their_tooltips() {
    let e = env();
    let setup = "settle\ncmd workbench.view.agentCustomizations\nsettle\nwait 300\n";
    let ptr = view_ptr(&e, setup, "workbench.view.agentCustomizations");
    hover_each(&e, setup, &format!("{ptr}/tips"), &[], &[("More Actions...", "More Actions...")]);
    // the Routines header's buttons show while the pointer rests on the header
    let r = run(&e, &format!("{setup}dump base"), &[]);
    let hits = r.states["base"].pointer(&format!("{ptr}/routineHits")).and_then(Value::as_array).cloned().unwrap();
    let h = hits.iter().position(|x| x["hit"] == "Header(Routines)").expect("the Routines header");
    let on = format!("{setup}move 900 600\nwait 50\nmove-to {ptr}/routineHits/{h}/rect\nwait 100\nsettle\n");
    hover_each_after(&e, &on, &format!("{ptr}/tips"), &[("New Routine...", "New Routine...")]);
}

// ------------------------------------------------------------------ notifications

#[test]
fn a_toasts_close_button_says_clear_notification() {
    let e = env();
    let note = r#"cmd workbench.test.notify {"level":"info","message":"Saved","actions":[],"sticky":true}"#;
    let r = run(&e, &format!("settle\n{note}\nsettle\nmove 900 500\nwait 50\nmove-to /toasts/0/close\nwait 700\ndump on"), &[]);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(shown(&r, "on").as_deref(), Some("Clear Notification"), "{}", r.states["on"]["tooltip"]);
}

// ------------------------------------------------------------------ Settings

#[test]
fn the_settings_editors_gear_says_more_actions() {
    let e = env();
    let script = "settle\ncmd workbench.action.openSettings\nsettle\nmove 1000 600\nwait 50\nmove-to /settingsEditor/rows/0/rect\nwait 50\nsettle\nmove-to /settingsEditor/gear\nwait 700\ndump on";
    let r = run(&e, script, &[]);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    assert_eq!(shown(&r, "on").as_deref(), Some("More Actions..."), "{} {}", r.states["on"]["tooltip"], r.states["on"]["settingsEditor"]["gear"]);
}

// ------------------------------------------------------------------ the terminal

#[cfg(unix)]
#[test]
fn the_terminals_new_and_kill_buttons_show_their_tooltips() {
    let e = env();
    let setup = "settle\nkey ctrl+`\nwait-term 20000 $\ncmd workbench.action.terminal.new\nwait-term 20000 $\nsettle\n";
    let r = run(&e, &format!("{setup}dump base"), &[]);
    assert_eq!(r.code, 0, "{}", tail(&r.err));
    let views = r.states["base"]["panelViews"].as_array().unwrap().clone();
    let pi = views.iter().position(|v| v["id"] == "terminal").unwrap_or_else(|| panic!("no terminal panel view: {views:?}"));
    let ptr = format!("/panelViews/{pi}/state/tips");
    let found = tips(&r.states["base"], &ptr);
    assert!(found.iter().any(|t| t == "New Terminal") && found.iter().any(|t| t == "Kill Terminal"), "{found:?}");
    hover_each(&e, setup, &ptr, &[], &[("New Terminal", "New Terminal (Ctrl+Shift+`)"), ("Kill Terminal", "Kill Terminal")]);
}
