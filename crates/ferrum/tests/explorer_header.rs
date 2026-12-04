//! The Explorer's header icons (Collapse, Refresh, New Folder, New File): a click must work
//! whether or not the Explorer had the focus, with or without a selected folder.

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

fn env() -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("proj");
    let cfg = root.join("cfg");
    std::fs::create_dir_all(ws.join("sub/deep")).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(ws.join("a.txt"), "a\n").unwrap();
    std::fs::write(ws.join("sub/s.txt"), "s\n").unwrap();
    std::fs::write(cfg.join("settings.json"), r#"{"ferrum.features.agents": false, "ferrum.features.vault": false}"#).unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, true).unwrap();
    Env { _dir: dir, root, ws, cfg }
}

fn run(e: &Env, script: &str) -> Value {
    let sp = e.root.join("script.txt");
    let state = e.root.join("state.json");
    let _ = std::fs::remove_file(&state);
    std::fs::write(&sp, format!("{script}\ndump-state {}\n", state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--size").arg("1440x900").arg("--script").arg(&sp).arg(&e.ws);
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", e.cfg.join("state")).env("HOME", e.root.join("home")).env("FERRUM_LOG", "warn");
    let out = common::output(&mut cmd);
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{text}");
    std::fs::read_to_string(&state).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null)
}

const EX: &str = "/sidebarViews/0/state";
const COLLAPSE: usize = 0;
const REFRESH: usize = 1;
const NEW_FOLDER: usize = 2;
const NEW_FILE: usize = 3;

fn icon(i: usize) -> String {
    format!("click-at {EX}/headerActions/{i}/rect\n")
}

const UNFOCUSED: &str = "cmd workbench.action.focusActiveEditorGroup\nsettle\n";
const FOCUSED: &str = "cmd workbench.view.explorer\nsettle\n";

/// A click on the row named `name` (the script needs its index, so it is looked up in a prior run).
fn row(e: &Env, name: &str) -> String {
    let st = run(e, "settle");
    let i = st["sidebarViews"][0]["state"]["rows"].as_array().unwrap().iter().position(|r| r["name"] == name).unwrap_or_else(|| panic!("no row {name}"));
    format!("click-at {EX}/rows/{i}/rect\nsettle\n")
}

fn editing(st: &Value) -> &Value {
    &st["sidebarViews"][0]["state"]["editing"]
}

/// The new-name row lines its box up with the siblings' names (it was 4 px left of them) and
/// shows the generic file or folder icon where a sibling shows its mark.
#[test]
fn the_name_row_lines_up_with_its_siblings_and_shows_an_icon() {
    for (what, idx, folder) in [("file", NEW_FILE, false), ("folder", NEW_FOLDER, true)] {
        let e = env();
        let st = run(&e, &format!("settle\n{FOCUSED}{}settle", icon(idx)));
        let v = &st["sidebarViews"][0]["state"];
        let row = &v["editRow"];
        assert!(row.is_object(), "new {what}: no name row geometry: {v}");
        assert_eq!(row["folder"], folder, "new {what}");
        let x = |r: &Value| r[0].as_f64().unwrap();
        let sibling = v["rows"].as_array().unwrap().first().unwrap_or_else(|| panic!("no sibling: {v}"));
        assert!((x(&row["box"]) - x(&sibling["label"])).abs() < 0.5, "new {what}: box {} vs sibling label {}", row["box"], sibling["label"]);
        let (ic, bx) = (&row["icon"], &row["box"]);
        assert!(ic[2].as_f64().unwrap() > 0.0 && x(ic) + ic[2].as_f64().unwrap() <= x(bx), "new {what}: an icon left of the box: {ic} {bx}");
    }
}

#[test]
fn new_file_and_new_folder_show_the_name_row_and_focus_the_explorer() {
    for (what, idx) in [("file", NEW_FILE), ("folder", NEW_FOLDER)] {
        for (mode, pre) in [("unfocused", UNFOCUSED), ("focused", FOCUSED)] {
            let e = env();
            let st = run(&e, &format!("settle\n{pre}{}settle", icon(idx)));
            assert!(!editing(&st).is_null(), "new {what} ({mode}): no inline name row; focus {}: {}", st["focus"], st["sidebarViews"][0]["state"]);
            assert_eq!(st["focus"], "sidebar", "new {what} ({mode}): the Explorer takes the focus");
        }
    }
}

#[test]
fn typing_and_enter_create_in_the_selected_folder_or_the_parent_of_a_file_else_the_root() {
    let e = env();
    run(&e, "settle");
    // nothing selected: the root
    run(&e, &format!("settle\n{UNFOCUSED}{}type root.txt\nkey enter\nsettle", icon(NEW_FILE)));
    assert!(e.ws.join("root.txt").is_file(), "created at the root");
    // a selected folder
    let sel = row(&e, "sub");
    run(&e, &format!("settle\n{UNFOCUSED}{sel}{UNFOCUSED}{}type in_sub.txt\nkey enter\nsettle", icon(NEW_FILE)));
    assert!(e.ws.join("sub/in_sub.txt").is_file(), "created in the selected folder");
    // a selected file: its parent; a folder this time
    run(&e, "settle\ncmd workbench.view.explorer\nsettle");
    let st = run(&e, "settle\ncmd workbench.view.explorer\nsettle");
    let i = st["sidebarViews"][0]["state"]["rows"].as_array().unwrap().iter().position(|r| r["name"] == "s.txt").expect("s.txt is shown");
    run(&e, &format!("settle\nclick-at {EX}/rows/{i}/rect\nsettle\n{UNFOCUSED}{}type fromfile\nkey enter\nsettle", icon(NEW_FOLDER)));
    assert!(e.ws.join("sub/fromfile").is_dir(), "a file's parent");
}

#[test]
fn escape_cancels_the_name_row() {
    let e = env();
    let st = run(&e, &format!("settle\n{UNFOCUSED}{}type zz\nsettle", icon(NEW_FILE)));
    assert_eq!(editing(&st), "zz", "the name row is there to cancel");
    let st = run(&e, &format!("settle\n{UNFOCUSED}{}type zz\nkey escape\nsettle", icon(NEW_FILE)));
    assert!(editing(&st).is_null(), "{}", st["sidebarViews"][0]["state"]);
    assert!(!e.ws.join("zz").exists());
}

#[test]
fn refresh_shows_a_file_created_behind_ferrums_back_and_collapse_collapses() {
    let e = env();
    let path = e.ws.join("late.txt");
    let st = run(&e, &format!("settle\n{UNFOCUSED}write-file {} x\n{}settle", path.display(), icon(REFRESH)));
    let names: Vec<&str> = st["sidebarViews"][0]["state"]["rows"].as_array().unwrap().iter().filter_map(|r| r["name"].as_str()).collect();
    assert!(names.contains(&"late.txt"), "{names:?}");
    // expand sub, then Collapse hides its children
    let sel = row(&e, "sub");
    let st = run(&e, &format!("settle\n{sel}key right\nsettle\n{UNFOCUSED}{}settle", icon(COLLAPSE)));
    let names: Vec<&str> = st["sidebarViews"][0]["state"]["rows"].as_array().unwrap().iter().filter(|r| r["shown"] == true).filter_map(|r| r["name"].as_str()).collect();
    assert!(!names.contains(&"s.txt"), "{names:?}");
}

/// The Explorer takes the focus (the first row, the folder `sub`, is auto-selected); `keys`
/// are what the user does next; then the New File icon (or the palette command) creates
/// `made.txt`. Returns where it was created.
fn created_in(keys: &str, by_command: bool) -> &'static str {
    let e = env();
    let act = if by_command { "cmd explorer.newFile\nsettle\n".to_string() } else { icon(NEW_FILE) };
    run(&e, &format!("settle\n{FOCUSED}{keys}{act}type made.txt\nkey enter\nsettle"));
    if e.ws.join("sub/made.txt").is_file() {
        "sub"
    } else if e.ws.join("made.txt").is_file() {
        "root"
    } else {
        "nowhere"
    }
}

#[test]
fn an_untouched_auto_selection_creates_at_the_root_by_icon_and_by_command() {
    assert_eq!(created_in("", false), "root");
    assert_eq!(created_in("", true), "root", "the palette command picks the icon's target");
}

#[test]
fn moving_the_selection_with_the_keys_ends_the_auto_state() {
    // Down then Up lands on the same folder again: the user chose it
    assert_eq!(created_in("key down\nkey up\nsettle\n", false), "sub");
    assert_eq!(created_in("key down\nkey up\nsettle\n", true), "sub");
}

#[test]
fn expanding_the_auto_selected_folder_with_right_ends_the_auto_state() {
    assert_eq!(created_in("key right\nsettle\n", false), "sub");
    assert_eq!(created_in("key right\nsettle\n", true), "sub");
}

#[test]
fn new_file_on_a_collapsed_root_expands_it_and_shows_the_name_row() {
    let e = env();
    let st = run(&e, "settle\ncmd workbench.view.explorer\nsettle");
    let a = &st["sidebarViews"][0]["state"]["headerActions"][0]["rect"];
    let side = &st["layout"]["sidebar"];
    let (x, y) = (side[0].as_f64().unwrap() + 90.0, a[1].as_f64().unwrap() + a[3].as_f64().unwrap() / 2.0);
    let c = run(&e, &format!("settle\n{FOCUSED}click {x} {y}\nsettle"));
    assert_eq!(c["sidebarViews"][0]["state"]["collapsed"], true, "the click collapsed the section");
    let st = run(&e, &format!("settle\n{FOCUSED}click {x} {y}\nsettle\n{}settle", icon(NEW_FILE)));
    assert!(!editing(&st).is_null(), "{}", st["sidebarViews"][0]["state"]);
    assert_eq!(st["sidebarViews"][0]["state"]["collapsed"], false, "the section is expanded");
}
