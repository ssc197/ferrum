//! The Forge chrome layout: floating panels
//! 8 px apart on the frame, the 38 px title bar with the command centre, the 44 px activity
//! column, the 30 px status bar, the layout rects in dump-state and the `click-at` step,
//! on the real `ferrum` binary in scripted headless mode.
//!
//! `FERRUM_SHOTS=<dir> cargo test -p ferrum --test forge_layout -- --ignored screenshots`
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

fn env(settings: Option<Value>) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("proj");
    let cfg = root.join("cfg");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(ws.join("src/main.rs"), "fn main() {\n    println!(\"forge\");\n}\n").unwrap();
    std::fs::write(ws.join("Cargo.toml"), "[package]\nname = \"proj\"\n").unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, true).unwrap();
    if let Some(s) = settings {
        std::fs::write(cfg.join("settings.json"), s.to_string()).unwrap();
    }
    Env { _dir: dir, root, ws, cfg }
}

/// Runs `script` at `size` with `src/main.rs` open; returns (exit code, output, final state).
fn run_sized(e: &Env, size: &str, script: &str, shot: Option<&Path>) -> (i32, String, Value) {
    let sp = e.root.join("script.txt");
    let state = e.root.join("state.json");
    let _ = std::fs::remove_file(&state);
    std::fs::write(&sp, format!("{script}\ndump-state {}\n", state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    match shot {
        Some(p) => cmd.arg("--screenshot").arg(p),
        None => cmd.arg("--no-render"),
    };
    cmd.arg("--size").arg(size).arg("--script").arg(&sp).arg(&e.ws).arg(e.ws.join("src/main.rs"));
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("HOME", e.root.join("home"))
        .env("FERRUM_LOG", "warn");
    let out = common::output(&mut cmd);
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let st = std::fs::read_to_string(&state).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), text, st)
}

fn run(e: &Env, script: &str) -> Value {
    let (code, out, st) = run_sized(e, "1440x900", script, None);
    assert_eq!(code, 0, "ferrum failed: {out}");
    st
}

fn rect(v: &Value) -> Vec<f64> {
    v.as_array().unwrap_or_else(|| panic!("not a rect: {v}")).iter().map(|x| x.as_f64().unwrap()).collect()
}

#[test]
fn regions_float_eight_pixels_apart_at_1440_by_900() {
    let e = env(None);
    let st = run(&e, "settle");
    let l = &st["layout"];
    assert_eq!(l["gap"], 8.0, "{l}");
    assert_eq!(rect(&l["title"]), [0.0, 0.0, 1440.0, 38.0], "{l}");
    assert_eq!(rect(&l["activity"]), [8.0, 38.0, 44.0, 832.0], "{l}");
    assert_eq!(rect(&l["sidebar"]), [60.0, 38.0, 248.0, 832.0], "{l}");
    assert_eq!(rect(&l["editor"]), [316.0, 38.0, 1116.0, 832.0], "{l}");
    assert_eq!(rect(&l["status"]), [0.0, 870.0, 1440.0, 30.0], "{l}");
    assert_eq!(rect(&l["groups"][0]), [316.0, 38.0, 1116.0, 832.0], "{l}");
    assert_eq!(rect(&l["aux"])[2], 0.0, "the chat is hidden: {l}");
    assert_eq!(rect(&l["panel"])[3], 0.0, "{l}");
}

#[test]
fn the_chat_and_the_panel_take_their_place_with_a_gap() {
    let e = env(None);
    let st = run(&e, "settle\ncmd workbench.action.chat.open\nsettle");
    let l = &st["layout"];
    assert_eq!(rect(&l["editor"]), [316.0, 38.0, 668.0, 832.0], "{l}");
    assert_eq!(rect(&l["aux"]), [992.0, 38.0, 440.0, 832.0], "{l}");
    let st = run(&e, "settle\ncmd workbench.action.chat.close\ncmd workbench.action.togglePanel\nsettle");
    let l = &st["layout"];
    let (ed, p) = (rect(&l["editor"]), rect(&l["panel"]));
    assert!(p[3] > 0.0, "{l}");
    assert_eq!(p[0], ed[0], "under the editor area only: {l}");
    assert_eq!(p[2], ed[2], "{l}");
    assert_eq!(p[1], ed[1] + ed[3] + 8.0, "an 8 px gap above the panel: {l}");
    assert_eq!(p[1] + p[3], 870.0, "the panel ends at the status bar: {l}");
}

#[test]
fn two_groups_are_separate_panels() {
    let e = env(None);
    let st = run(&e, "settle\ncmd workbench.action.splitEditor\nsettle");
    let g = st["layout"]["groups"].as_array().unwrap().iter().map(rect).collect::<Vec<_>>();
    assert_eq!(g.len(), 2);
    assert_eq!(g[0][0] + g[0][2] + 8.0, g[1][0], "{g:?}");
    assert_eq!(g[1][0] + g[1][2], 1432.0, "{g:?}");
}

#[test]
fn density_sets_the_bar_heights() {
    for (density, title, status) in [("compact", 34.0, 26.0), ("comfortable", 38.0, 30.0), ("spacious", 38.0, 30.0)] {
        let e = env(Some(json!({ "ferrum.density": density })));
        let st = run(&e, "settle");
        let l = &st["layout"];
        assert_eq!(l["density"], density);
        assert_eq!(rect(&l["title"])[3], title, "{density}: {l}");
        assert_eq!(rect(&l["status"]), [0.0, 900.0 - status, 1440.0, status], "{density}: {l}");
        assert_eq!(rect(&l["sidebar"])[1], title, "{density}: {l}");
    }
    // compact activity buttons are 32 px, 4 apart
    let e = env(Some(json!({ "ferrum.density": "compact" })));
    let st = run(&e, "settle");
    let b = st["activityBar"]["buttons"].as_array().unwrap().iter().map(|b| rect(&b["rect"])).collect::<Vec<_>>();
    assert_eq!(b[0][2], 32.0, "{b:?}");
    assert_eq!(b[1][1] - b[0][1], 36.0, "{b:?}");
}

#[test]
fn activity_buttons_are_36_px_six_apart_centred_in_the_column() {
    let e = env(None);
    let st = run(&e, "settle");
    let a = &st["activityBar"];
    let b = a["buttons"].as_array().unwrap().iter().map(|b| rect(&b["rect"])).collect::<Vec<_>>();
    assert!(b.len() >= 3, "{a}");
    assert_eq!(b[0], [12.0, 44.0, 36.0, 36.0], "{a}");
    assert_eq!(b[1][1], 86.0, "{a}");
    assert_eq!(a["buttons"][0]["active"], true, "{a}");
    let gear = rect(&a["manage"]);
    assert_eq!(gear, [12.0, 870.0 - 6.0 - 36.0, 36.0, 36.0], "{a}");
}

#[test]
fn dragging_in_the_gap_resizes_the_side_bar() {
    let e = env(None);
    // the sash is the whole gap between the side bar (60..308) and the editor (316..)
    let st = run(&e, "settle\ndrag 312 400 352 400\nsettle");
    assert_eq!(rect(&st["layout"]["sidebar"])[2], 288.0, "{}", st["layout"]);
    assert_eq!(rect(&st["layout"]["editor"])[0], 356.0, "{}", st["layout"]);
    let st = run(&e, "settle\ncmd workbench.action.togglePanel\nsettle\ndump-state /dev/null");
    let p = rect(&st["layout"]["panel"]);
    let y = p[1] - 4.0;
    // (the panel stays shown: the layout is remembered for the folder)
    let st = run(&e, &format!("settle\nassert-state /panelVisible true\ndrag 800 {y} 800 {}\nsettle", y - 50.0));
    assert_eq!(rect(&st["layout"]["panel"])[3], p[3] + 50.0, "{}", st["layout"]);
}

#[test]
fn the_command_centre_opens_quick_open() {
    let e = env(None);
    let st = run(&e, "settle");
    let c = &st["titleBar"]["commandCenter"];
    assert_eq!(c["visible"], true, "{c}");
    assert_eq!(rect(&c["rect"]), [510.0, 6.0, 420.0, 26.0], "centred, 420 x 26: {c}");
    assert_eq!(c["text"], "proj — Search files, commands, symbols", "{c}");
    let st = run(&e, "settle\nclick-at /titleBar/commandCenter/rect\nsettle");
    assert_eq!(st["quickInput"]["mode"], "files", "{}", st["quickInput"]);
    // Tooltip names both pickers.
    let st = run(&e, "settle\nmove 720 19\nwait 700");
    assert_eq!(st["tooltip"]["shown"], "Search files (Ctrl P) · Commands (Ctrl Shift P)", "{}", st["tooltip"]);
}

#[test]
fn without_the_command_centre_the_title_text_is_shown() {
    let e = env(Some(json!({ "window.commandCenter": false })));
    let st = run(&e, "settle");
    assert_eq!(st["titleBar"]["commandCenter"]["visible"], false);
    assert_eq!(st["titleBar"]["titleText"], true);
    // a narrow window: under 220 px free between the menus and the controls
    let e = env(None);
    let (code, out, st) = run_sized(&e, "640x600", "settle", None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(st["titleBar"]["commandCenter"]["visible"], false, "{}", st["titleBar"]);
    // between 220 and 420 free it shrinks (Back / Forward keep their 54 px left of it)
    let (code, out, st) = run_sized(&e, "900x600", "settle", None);
    assert_eq!(code, 0, "{out}");
    let c = &st["titleBar"]["commandCenter"];
    assert_eq!(c["visible"], true, "{c}");
    let w = rect(&c["rect"])[2];
    assert!((166.0..420.0).contains(&w), "{c}");
}

/// Back / Forward (VS Code's `workbench.action.navigateBack` / `navigateForward` buttons):
/// two 22 px buttons immediately left of the command centre, disabled while the history
/// is empty in their direction.
#[test]
fn back_and_forward_sit_left_of_the_command_centre() {
    let e = env(None);
    let st = run(&e, "settle");
    let tb = &st["titleBar"];
    let (b, f, c) = (&tb["back"], &tb["forward"], &tb["commandCenter"]);
    assert_eq!(b["visible"], true, "{tb}");
    assert_eq!(f["visible"], true, "{tb}");
    let (br, fr, cr) = (rect(&b["rect"]), rect(&f["rect"]), rect(&c["rect"]));
    assert_eq!(cr, [510.0, 6.0, 420.0, 26.0], "the command centre stays centred: {tb}");
    assert_eq!((br[2], br[3], fr[2], fr[3]), (22.0, 22.0, 22.0, 22.0), "{tb}");
    assert_eq!(fr[0] + fr[2] + 6.0, cr[0], "forward ends 6 px left of the centre: {tb}");
    assert_eq!(br[0] + br[2] + 4.0, fr[0], "back is 4 px left of forward: {tb}");
    assert_eq!(br[1] + br[3] * 0.5, 19.0, "vertically centred: {tb}");
    // a fresh window has no history: both disabled, and a click does nothing
    assert_eq!(b["enabled"], false, "{tb}");
    assert_eq!(f["enabled"], false, "{tb}");
    assert_eq!(b["label"], "Go Back", "{tb}");
    assert_eq!(f["label"], "Go Forward", "{tb}");
    let st = run(&e, "settle\nclick-at /titleBar/back/rect\nsettle");
    assert_eq!(st["active"]["cursors"][0]["line"], 1, "{}", st["active"]);
}

/// Go to line far away records history: Back is enabled, a click on it returns, then
/// Forward is enabled and Back disabled.
#[test]
fn back_and_forward_clicks_walk_the_history() {
    let e = env(None);
    let body: String = (1..=60).map(|i| format!("// line {i}\n")).collect();
    std::fs::write(e.ws.join("src/main.rs"), body).unwrap();
    let st = run(&e, "settle\ncmd workbench.action.gotoLine\ntype 40\nkey enter\nsettle");
    assert_eq!(st["active"]["cursors"][0]["line"], 40, "{}", st["active"]);
    assert_eq!(st["titleBar"]["back"]["enabled"], true, "{}", st["titleBar"]);
    assert_eq!(st["titleBar"]["forward"]["enabled"], false, "{}", st["titleBar"]);
    let st = run(&e, "settle\ncmd workbench.action.gotoLine\ntype 40\nkey enter\nsettle\nclick-at /titleBar/back/rect\nsettle");
    assert_eq!(st["active"]["cursors"][0]["line"], 1, "{}", st["active"]);
    assert_eq!(st["titleBar"]["back"]["enabled"], false, "{}", st["titleBar"]);
    assert_eq!(st["titleBar"]["forward"]["enabled"], true, "{}", st["titleBar"]);
    let st = run(&e, "settle\ncmd workbench.action.gotoLine\ntype 40\nkey enter\nsettle\nclick-at /titleBar/back/rect\nsettle\nclick-at /titleBar/forward/rect\nsettle");
    assert_eq!(st["active"]["cursors"][0]["line"], 40, "{}", st["active"]);
    assert_eq!(st["titleBar"]["back"]["enabled"], true, "{}", st["titleBar"]);
    assert_eq!(st["titleBar"]["forward"]["enabled"], false, "{}", st["titleBar"]);
}

/// Narrow windows: the arrows stay while the command centre is shown and there is room
/// for both; where the command centre gives way to the title text they go too.
#[test]
fn back_and_forward_follow_the_command_centre_in_narrow_windows() {
    let e = env(None);
    let (code, out, st) = run_sized(&e, "900x600", "settle", None);
    assert_eq!(code, 0, "{out}");
    let tb = &st["titleBar"];
    assert_eq!(tb["commandCenter"]["visible"], true, "{tb}");
    assert_eq!(tb["back"]["visible"], true, "{tb}");
    let (fr, cr) = (rect(&tb["forward"]["rect"]), rect(&tb["commandCenter"]["rect"]));
    assert!(cr[2] < 420.0, "the centre shrinks: {tb}");
    assert_eq!(fr[0] + fr[2] + 6.0, cr[0], "{tb}");
    let (code, out, st) = run_sized(&e, "640x600", "settle", None);
    assert_eq!(code, 0, "{out}");
    let tb = &st["titleBar"];
    assert_eq!(tb["commandCenter"]["visible"], false, "{tb}");
    assert_eq!(tb["back"]["visible"], false, "{tb}");
    assert_eq!(tb["forward"]["visible"], false, "{tb}");
    // with `window.commandCenter` off there are no arrows either (VS Code)
    let e = env(Some(json!({ "window.commandCenter": false })));
    let st = run(&e, "settle");
    assert_eq!(st["titleBar"]["back"]["visible"], false, "{}", st["titleBar"]);
}

#[test]
fn narrow_windows_use_four_pixel_gaps() {
    let e = env(None);
    let (code, out, st) = run_sized(&e, "580x500", "settle", None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(st["layout"]["gap"], 4.0, "{}", st["layout"]);
    assert_eq!(rect(&st["layout"]["activity"])[0], 4.0, "{}", st["layout"]);
}

#[test]
fn click_at_reports_a_missing_rect() {
    let e = env(None);
    let (code, out, _) = run_sized(&e, "1440x900", "settle\nclick-at /layout/nothing", None);
    assert_ne!(code, 0);
    assert!(out.contains("click-at"), "{out}");
}

/// Corners: the pixel at a panel's outer corner is the frame, 4 px in diagonally the fill.
#[test]
fn panel_corners_are_masked_with_the_frame() {
    let e = env(None);
    let shot = e.root.join("s.png");
    // Forge: frame #0F0D0B, side bar #171411, editor #141210.
    let script = "settle\nassert-pixel 60 38 #0F0D0B\nassert-pixel 64 42 #171411\nassert-pixel 307 869 #0F0D0B\nassert-pixel 303 865 #171411\n\
                  assert-pixel 1431 38 #0F0D0B\nassert-pixel 1427 42 #141210\nassert-pixel 312 400 #0F0D0B\nassert-pixel 4 400 #0F0D0B";
    let (code, out, _) = run_sized(&e, "1440x900", script, Some(&shot));
    assert_eq!(code, 0, "{out}");
}

/// `FERRUM_SHOTS=<dir> cargo test -p ferrum --test forge_layout -- --ignored nav_arrow_screenshots`:
/// the title bar's Back / Forward buttons disabled, enabled, hovered, keyboard-focused and
/// in narrow windows.
#[test]
#[ignore]
fn nav_arrow_screenshots() {
    let Some(dir) = std::env::var_os("FERRUM_SHOTS").map(PathBuf::from) else { return };
    std::fs::create_dir_all(&dir).unwrap();
    let e = env(None);
    let body: String = (1..=60).map(|i| format!("// line {i}\n")).collect();
    std::fs::write(e.ws.join("src/main.rs"), body).unwrap();
    let jump = "settle\ncmd workbench.action.gotoLine\ntype 40\nkey enter\nsettle";
    for (name, size, script) in [
        ("disabled", "1440x900", "settle".to_string()),
        ("back-enabled", "1440x900", jump.to_string()),
        ("back-hover", "1440x900", format!("{jump}\nmove-to /titleBar/back/rect\nwait 700")),
        ("both-enabled", "1440x900", format!("{jump}\ncmd workbench.action.gotoLine\ntype 10\nkey enter\nsettle\nclick-at /titleBar/back/rect\nsettle\nmove 700 400")),
        ("keyboard-focus", "1440x900", format!("{jump}\nkey f6\nkey f6\nkey left\nkey left\nsettle")),
        ("narrow-900", "900x600", jump.to_string()),
        ("narrow-640", "640x600", jump.to_string()),
    ] {
        let p = dir.join(format!("{name}.png"));
        let (code, out, _) = run_sized(&e, size, &script, Some(&p));
        assert_eq!(code, 0, "{name}: {out}");
    }
}
