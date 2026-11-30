//! Forge components: the explorer with
//! file-type marks, tabs, breadcrumbs, the editor body, the quieter minimap and the status
//! bar, on the real `ferrum` binary in scripted headless mode. Positions come from
//! dump-state.
//!
//! `FERRUM_SHOTS=<dir> cargo test -p ferrum --test forge_components -- --ignored screenshots`
//! writes the screenshots.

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

const MAIN: &str = "fn main() {\n    let x = 1;\n    println!(\"{x}\");\n}\n\nfn other() {}\n";

fn env(settings: Option<Value>, trusted: bool) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("proj");
    let cfg = root.join("cfg");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(ws.join("src/main.rs"), MAIN).unwrap();
    std::fs::write(ws.join("src/app.js"), "console.log(1);\n").unwrap();
    std::fs::write(ws.join("Cargo.toml"), "[package]\nname = \"proj\"\n").unwrap();
    std::fs::write(ws.join("README.md"), "# proj\n").unwrap();
    std::fs::write(ws.join("notes"), "x\n").unwrap();
    if trusted {
        ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, true).unwrap();
    }
    if let Some(s) = settings {
        std::fs::write(cfg.join("settings.json"), s.to_string()).unwrap();
    }
    Env { _dir: dir, root, ws, cfg }
}

/// Runs `script` at 1440x900 with `src/main.rs` open; returns the final state.
fn run(e: &Env, script: &str, shot: Option<&Path>) -> Value {
    let sp = e.root.join("script.txt");
    let state = e.root.join("state.json");
    let _ = std::fs::remove_file(&state);
    std::fs::write(&sp, format!("{script}\ndump-state {}\n", state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    match shot {
        Some(p) => cmd.arg("--screenshot").arg(p),
        None => cmd.arg("--no-render"),
    };
    cmd.arg("--size").arg("1440x900").arg("--script").arg(&sp).arg(&e.ws).arg(e.ws.join("src/main.rs"));
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("HOME", e.root.join("home"))
        .env("FERRUM_LOG", "warn");
    let out = common::output(&mut cmd);
    assert!(out.status.success(), "ferrum failed: {}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    serde_json::from_str(&std::fs::read_to_string(&state).expect("state written")).expect("state json")
}

fn rect(v: &Value) -> Vec<f64> {
    v.as_array().unwrap_or_else(|| panic!("not a rect: {v}")).iter().map(|x| x.as_f64().unwrap()).collect()
}

fn explorer(st: &Value) -> &Value {
    &st["sidebarViews"][0]
}

#[test]
fn explorer_rows_are_26_px_apart_with_file_marks() {
    let e = env(None, true);
    let st = run(&e, "settle\ncmd workbench.view.explorer\nsettle", None);
    let ex = explorer(&st);
    assert_eq!(ex["title"], "Explorer", "sentence case");
    let rows = ex["state"]["rows"].as_array().unwrap();
    let by_name = |n: &str| rows.iter().find(|r| r["name"] == n).unwrap_or_else(|| panic!("no row {n}: {rows:?}"));
    for w in rows.windows(2) {
        assert_eq!(rect(&w[1]["rect"])[1] - rect(&w[0]["rect"])[1], 26.0, "{w:?}");
    }
    let side = rect(&st["layout"]["sidebar"]);
    let r = rect(&by_name("src")["rect"]);
    assert_eq!(r[0], side[0] + 8.0, "highlight inset 8 px: {r:?}");
    assert_eq!(r[2], side[2] - 16.0, "{r:?}");
    assert_eq!(r[3], 26.0);
    assert_eq!(by_name("src")["mark"], Value::Null, "folders have a chevron");
    assert_eq!(by_name("main.rs")["mark"], "rust");
    assert_eq!(by_name("app.js")["mark"], "script");
    assert_eq!(by_name("Cargo.toml")["mark"], "config");
    assert_eq!(by_name("README.md")["mark"], "docs");
    assert_eq!(by_name("notes")["mark"], "other");
    // a file's name aligns with a sibling folder's (the mark sits in the chevron column)
    assert_eq!(rect(&by_name("Cargo.toml")["label"])[0], rect(&by_name("src")["label"])[0]);
    // one level deeper: 14 px
    assert_eq!(rect(&by_name("main.rs")["label"])[0] - rect(&by_name("src")["label"])[0], 14.0);
}

#[test]
fn selecting_an_explorer_row_selects_its_file() {
    let e = env(None, true);
    let st = run(&e, "settle", None);
    let rows = explorer(&st)["state"]["rows"].as_array().unwrap().clone();
    let i = rows.iter().position(|r| r["name"] == "Cargo.toml").unwrap();
    let st = run(&e, &format!("settle\nclick-at /sidebarViews/0/state/rows/{i}/rect\nsettle"), None);
    let sel = explorer(&st)["state"]["selected"].as_str().unwrap_or("").to_string();
    assert!(sel.ends_with("Cargo.toml"), "{sel}");
}

#[test]
fn tabs_sit_on_the_strip_bottom_8_px_in() {
    let e = env(None, true);
    let st = run(&e, "settle\ncmd workbench.action.splitEditor\nsettle", None);
    let groups = st["editorGroups"].as_array().unwrap();
    assert_eq!(groups.len(), 2);
    for g in groups {
        let (gr, strip) = (rect(&g["rect"]), rect(&g["strip"]));
        assert_eq!(strip[3], 40.0, "{g}");
        let t = rect(&g["tabs"][0]["rect"]);
        assert_eq!(t[0], gr[0] + 8.0, "{g}");
        assert_eq!(t[3], 32.0, "{g}");
        assert_eq!(t[1] + t[3], strip[1] + strip[3], "on the bottom line: {g}");
        assert!(t[2] >= 72.0, "{g}");
        assert_eq!(g["tabs"][0]["active"], true);
    }
}

#[test]
fn the_active_underline_is_ember_only_in_the_focused_group() {
    let e = env(None, true);
    // dump once to find the tabs, then check the pixels of both underlines
    let st = run(&e, "settle\ncmd workbench.action.splitEditor\nsettle", None);
    let g = st["editorGroups"].as_array().unwrap().clone();
    let at = |gi: usize| {
        let t = rect(&g[gi]["tabs"][0]["rect"]);
        let s = rect(&g[gi]["strip"]);
        (t[0] + t[2] / 2.0, s[1] + s[3] - 1.0)
    };
    assert_eq!(st["activeGroup"], 1);
    let ((x0, y0), (x1, y1)) = (at(0), at(1));
    let shot = e.root.join("u.png");
    // Forge: tab.activeBorder #C8551F, tab.unfocusedActiveBorder #6E665D.
    let script = format!("settle\ncmd workbench.action.splitEditor\nsettle\nassert-pixel {x1} {y1} #C8551F\nassert-pixel {x0} {y0} #6E665D");
    let st = run(&e, &script, Some(&shot));
    assert_eq!(st["activeGroup"], 1);
}

#[test]
fn breadcrumbs_show_the_path_and_can_be_turned_off() {
    let e = env(None, true);
    let st = run(&e, "settle", None);
    assert_eq!(st["breadcrumbs"], json!(["src", "main.rs"]));
    let g = &st["editorGroups"][0];
    let (strip, body) = (rect(&g["strip"]), rect(&g["body"]));
    assert_eq!(body[1], strip[1] + strip[3] + 28.0, "a 28 px row: {g}");
    // a click on the folder segment opens Quick Open on that folder
    let st = run(&e, "settle\nclick-at /breadcrumbSegments/0/rect\nsettle", None);
    assert_eq!(st["quickInput"]["mode"], "files", "{}", st["quickInput"]);
    assert_eq!(st["quickInput"]["text"], "src/");
    let e = env(Some(json!({ "breadcrumbs.enabled": false })), true);
    let st = run(&e, "settle", None);
    assert!(st["breadcrumbs"].is_null());
    let g = &st["editorGroups"][0];
    assert_eq!(rect(&g["body"])[1], rect(&g["strip"])[1] + 40.0);
}

#[test]
fn the_editor_body_has_its_forge_geometry() {
    let e = env(None, true);
    let st = run(&e, "settle", None);
    let d = &st["active"]["display"];
    let body = rect(&st["editorGroups"][0]["body"]);
    let text = rect(&d["text"]);
    assert_eq!(text[1], body[1] + 4.0, "4 px above the first line: {d}");
    assert!(text[0] - body[0] >= 56.0, "a 56 px line-number column: {d}");
    let mm = rect(&d["minimap"]);
    assert!(mm[2] > 0.0 && mm[2] <= 72.0, "the minimap is at most 72 px: {d}");
}

#[test]
fn status_bar_items_keep_their_ids_and_order() {
    let e = env(None, false);
    let st = run(&e, "settle", None);
    let rects = st["statusRects"].as_object().unwrap();
    let x = |id: &str| rect(&rects[id])[0];
    // Restricted Mode is a pill on the left, then the editor items on the right in VS Code's order
    assert!(rects.contains_key("status.workspace.trust"), "{rects:?}");
    assert!(x("status.editor.selection") < x("status.editor.indentation"));
    assert!(x("status.editor.indentation") < x("status.editor.encoding"));
    assert!(x("status.editor.encoding") < x("status.editor.eol"));
    assert_eq!(st["statusById"]["status.editor.indentation"], "Spaces 4");
    // the left group starts at the side bar's left edge + 2 (the hit rect has 6 px padding)
    let side = rect(&st["layout"]["sidebar"]);
    let first = rects.values().map(|r| rect(r)[0]).fold(f64::MAX, f64::min);
    assert_eq!(first, side[0] + 2.0 - 6.0, "{rects:?}");
    // the right group ends 16 px from the right edge
    let last = rects.values().map(|r| { let r = rect(r); r[0] + r[2] }).fold(0.0, f64::max);
    assert_eq!(last, 1440.0 - 16.0 + 6.0, "{rects:?}");
}

/// Evidence for review: the explorer, two groups, the status bar.
#[test]
#[ignore]
fn screenshots() {
    let dir = PathBuf::from(std::env::var("FERRUM_SHOTS").expect("FERRUM_SHOTS"));
    std::fs::create_dir_all(&dir).unwrap();
    let e = env(None, true);
    run(&e, "settle\ncmd workbench.action.splitEditor\nsettle\nmove 150 200\nsettle", Some(&dir.join("d3-two-groups.png")));
    let e = env(None, false);
    run(&e, "settle\nmove 700 400\nsettle", Some(&dir.join("d3-restricted.png")));
}
