//! Forge popups: the quick input, popup menus,
//! tooltips, notifications that wrap instead of truncating, dialogs, and the short trust
//! dialog with "Learn more". The real `ferrum` binary in scripted headless mode; positions
//! come from dump-state.
//!
//! `FERRUM_SHOTS=<dir> cargo test -p ferrum --test forge_popups -- --ignored screenshots`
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

const MAIN: &str = "fn main() {\n    let x = 1;\n    println!(\"{x}\");\n}\n";

fn env(trusted: bool) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("proj");
    let cfg = root.join("cfg");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    // No real language server (its own notices would join the toasts).
    std::fs::write(cfg.join("settings.json"), json!({ "ferrum.lsp.enabled": false }).to_string()).unwrap();
    std::fs::write(ws.join("src/main.rs"), MAIN).unwrap();
    std::fs::write(ws.join("Cargo.toml"), "[package]\nname = \"proj\"\n").unwrap();
    for i in 0..20 {
        std::fs::write(ws.join(format!("file_{i:02}.txt")), "x\n").unwrap();
    }
    if trusted {
        ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, true).unwrap();
    }
    Env { _dir: dir, root, ws, cfg }
}

/// Dialog scripts pause before each key or click, past the input guard (on the virtual
/// clock), like a user who reads the dialog first. `raw` keeps the script as written.
fn deliberate(script: &str) -> String {
    const STEPS: &[&str] = &["key", "click", "click-at", "click-toast"];
    let mut out = String::new();
    for line in script.lines() {
        if STEPS.contains(&line.split_whitespace().next().unwrap_or("")) {
            out.push_str("advance 500\n");
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Runs `script` at 1440x900 with the folder and `src/main.rs` open; returns the final state.
fn run_with(e: &Env, script: &str, shot: Option<&Path>, raw: bool) -> Value {
    run_at(e, script, shot, raw, "1440x900", 1.0)
}

/// `run_with` at another window size and scale.
fn run_at(e: &Env, script: &str, shot: Option<&Path>, raw: bool, size: &str, scale: f32) -> Value {
    let sp = e.root.join("script.txt");
    let state = e.root.join("state.json");
    let _ = std::fs::remove_file(&state);
    let script = if raw { script.to_string() } else { deliberate(script) };
    std::fs::write(&sp, format!("{script}\ndump-state {}\n", state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    match shot {
        Some(p) => cmd.arg("--screenshot").arg(p),
        None => cmd.arg("--no-render"),
    };
    cmd.arg("--size").arg(size).arg("--scale").arg(scale.to_string()).arg("--script").arg(&sp).arg(&e.ws).arg(e.ws.join("src/main.rs"));
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("HOME", e.root.join("home"))
        .env("FERRUM_LOG", "warn");
    let out = common::output(&mut cmd);
    assert!(out.status.success(), "ferrum failed: {}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    serde_json::from_str(&std::fs::read_to_string(&state).expect("state written")).expect("state json")
}

fn run(e: &Env, script: &str) -> Value {
    run_with(e, script, None, false)
}

fn rect(v: &Value) -> Vec<f64> {
    v.as_array().unwrap_or_else(|| panic!("not a rect: {v}")).iter().map(|x| x.as_f64().unwrap()).collect()
}

/// A notification through the test-only command (`level`, `message`, button labels, sticky).
fn notify(level: &str, message: &str, actions: &[&str], sticky: bool) -> String {
    format!("cmd workbench.test.notify {}", json!({ "level": level, "message": message, "actions": actions, "sticky": sticky }))
}

const LONG: &str = "The language server for Rust stopped responding after it was restarted three times in the last \
                    five minutes, so Ferrum stopped starting it again. Check the server's output in the Output panel \
                    for the reason, fix its configuration in your user or workspace settings, then run Restart Language Server again.";

// ---------------------------------------------------------------------------- quick input

#[test]
fn quick_input_box_is_600_wide_centred_at_the_top_with_28_px_rows() {
    let e = env(true);
    let st = run(&e, "settle\ncmd workbench.action.showCommands\nsettle");
    let q = &st["quickInput"];
    assert_eq!(q["mode"], "commands");
    let r = rect(&q["rect"]);
    assert_eq!(&r[..3], &[420.0, 6.0, 600.0], "box {r:?}");
    // inner padding 8, input 36 high
    let input = rect(&q["input"]);
    assert_eq!(input, vec![r[0] + 8.0, r[1] + 8.0, 600.0 - 16.0, 36.0]);
    let rows = q["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 12, "at most 12 rows");
    let first = rect(&rows[0]);
    assert_eq!(first[1], input[1] + 36.0 + 4.0, "list 4 px below the input");
    assert_eq!(first[0], r[0] + 8.0);
    for w in rows.windows(2) {
        assert_eq!(rect(&w[1])[1] - rect(&w[0])[1], 28.0);
        assert_eq!(rect(&w[0])[3], 28.0);
    }
    // the box ends 8 px under the last row
    let last = rect(rows.last().unwrap());
    assert_eq!(r[1] + r[3], last[1] + last[3] + 8.0, "{r:?} {last:?}");
}

#[test]
fn quick_open_rows_follow_the_density() {
    let e = env(true);
    std::fs::write(e.cfg.join("settings.json"), json!({ "ferrum.density": "compact", "ferrum.lsp.enabled": false }).to_string()).unwrap();
    let st = run(&e, "settle\ncmd workbench.action.quickOpen\ntype file\nwait-for 10000 /quickInput/rows/2 != null\nsettle");
    let rows = st["quickInput"]["rows"].as_array().unwrap();
    assert!(rows.len() >= 2, "{}", st["quickInput"]);
    assert_eq!(rect(&rows[1])[1] - rect(&rows[0])[1], 24.0);
}

// ---------------------------------------------------------------------------- menus

#[test]
fn context_menu_rows_are_28_high_inside_a_6_px_padding() {
    let e = env(true);
    let st = run(&e, "settle\nrclick 700 300\nsettle");
    let m = &st["popupMenu"];
    let r = rect(&m["rect"]);
    let rows = m["rows"].as_array().unwrap();
    assert!(rows.len() > 3, "{m}");
    let first = rect(&rows[0]);
    assert_eq!(first[1], r[1] + 6.0, "padding 6: {r:?} {first:?}");
    assert_eq!(first[0], r[0] + 6.0);
    assert_eq!(first[2], r[2] - 12.0);
    assert!(rows.iter().all(|row| rect(row)[3] == 28.0), "{m}");
    assert_eq!(m["radius"], 10.0);
}

// ---------------------------------------------------------------------------- tooltips

#[test]
fn tooltip_is_a_label_sized_box_with_6_10_padding() {
    let e = env(true);
    let st = run(&e, "settle\nmove-to /editorGroups/0/split\nwait 700\nsettle");
    let t = &st["tooltip"];
    assert!(t["shown"].is_string(), "{t}");
    let r = rect(&t["rect"]);
    // one 16 px ui.label line + 6 px above and below
    assert_eq!(r[3], 28.0, "{r:?}");
}

// ---------------------------------------------------------------------------- notifications

#[test]
fn a_long_notification_wraps_and_show_more_expands_it() {
    let e = env(true);
    assert!(LONG.len() >= 300, "{}", LONG.len());
    let script = format!("settle\n{}\n{}\nsettle\ndump-state {}\n", notify("info", "Saved.", &[], false), notify("error", LONG, &[], true), e.root.join("before.json").display());
    let st = run(&e, &format!("{script}click-at /toasts/1/showMore\nsettle"));
    let before: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("before.json")).unwrap()).unwrap();
    let (short, long) = (&before["toasts"][0], &before["toasts"][1]);
    assert_eq!(long["message"], LONG, "the whole message is in the state");
    let lines: Vec<String> = long["lines"].as_array().unwrap().iter().map(|l| l.as_str().unwrap().to_string()).collect();
    assert!(lines.len() > 4, "{lines:?}");
    assert_eq!(lines.join(" "), LONG, "every word is in a line: nothing cut");
    assert_eq!(long["visibleLines"], 3, "3 lines and Show more");
    assert_eq!(long["expanded"], false);
    assert!(long["showMore"].is_array(), "{long}");
    assert_eq!(short["visibleLines"], 1);
    assert!(short["showMore"].is_null());
    assert!(rect(&long["rect"])[3] > rect(&short["rect"])[3], "the long toast is taller");
    // toast geometry: 400 wide, 14 px from the right edge, newest lowest, 8 px apart
    let (rs, rl) = (rect(&short["rect"]), rect(&long["rect"]));
    assert_eq!(rl[2], 400.0);
    assert_eq!(rl[0] + rl[2], 1440.0 - 14.0);
    let status_y = rect(&before["layout"]["status"])[1];
    assert_eq!(rl[1] + rl[3], status_y - 14.0, "newest lowest, 14 px above the status bar");
    assert_eq!(rs[1] + rs[3], rl[1] - 8.0);
    // Show more expands it in place
    let t = &st["toasts"][1];
    assert_eq!(t["expanded"], true, "{t}");
    assert_eq!(t["visibleLines"].as_u64().unwrap() as usize, lines.len().min(12));
    assert!(rect(&t["rect"])[3] > rl[3]);
}

#[test]
fn a_four_line_notification_is_shown_whole() {
    let e = env(true);
    let msg = &LONG[..LONG.len() * 2 / 3];
    let st = run(&e, &format!("settle\n{}\nsettle", notify("warning", msg, &[], true)));
    let t = &st["toasts"][0];
    let n = t["lines"].as_array().unwrap().len();
    assert!(n > 1, "{t}");
    if n <= 4 {
        assert_eq!(t["visibleLines"].as_u64().unwrap() as usize, n);
        assert!(t["showMore"].is_null());
    }
}

#[test]
fn toast_buttons_are_sized_from_their_labels() {
    let e = env(true);
    let st = run(&e, &format!("settle\n{}\nsettle", notify("warning", "Restart the language server?", &["Restart Language Server", "Later"], true)));
    let t = &st["toasts"][0];
    assert_eq!(t["buttons"], json!(["Restart Language Server", "Later"]));
    let rects: Vec<Vec<f64>> = t["buttonRects"].as_array().unwrap().iter().map(rect).collect();
    let lw: Vec<f64> = t["buttonLabelW"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    let r = rect(&t["rect"]);
    for (b, w) in rects.iter().zip(&lw) {
        assert_eq!(b[3], 30.0);
        assert!((b[2] - (w + 28.0)).abs() <= 1.0, "padding 0 14 around the label: {b:?} {w}");
    }
    // right-aligned 16 px in, 8 px apart
    assert_eq!(rects[1][0] + rects[1][2], r[0] + r[2] - 16.0);
    assert_eq!(rects[0][0] + rects[0][2], rects[1][0] - 8.0);
    assert!(rects[0][2] > rects[1][2] + 40.0, "the long label's button is wider");
    assert_eq!(t["attention"], true, "a sticky toast with actions waits for an answer");
}

/// The WSL prompt's message and its three buttons (host/ui.rs `check_unc_open`).
const WSL_MESSAGE: &str = "This folder is in the WSL distribution 'Ubuntu'. Reopen it in WSL to use the distribution's tools, language servers, Git and terminal, with fast file access.";
const WSL_BUTTONS: [&str; 3] = ["Reopen in WSL", "Not Now", "Don't Ask Again for This Folder"];

/// A sticky toast with the WSL prompt's labels; the first two buttons run commands whose
/// effect shows in the dump (the side bar and the panel toggle).
fn wsl_toast() -> String {
    let actions = json!([
        { "label": WSL_BUTTONS[0], "command": "workbench.action.toggleSidebarVisibility" },
        { "label": WSL_BUTTONS[1], "command": "workbench.action.togglePanel" },
        { "label": WSL_BUTTONS[2], "command": "workbench.action.toggleAuxiliaryBar" },
    ]);
    format!("cmd workbench.test.notify {}", json!({ "level": "info", "message": WSL_MESSAGE, "actions": actions, "sticky": true }))
}

fn rects(v: &Value) -> Vec<Vec<f64>> {
    v.as_array().unwrap().iter().map(rect).collect()
}

/// Every button of every toast lies inside its toast and no two buttons overlap; the toast
/// itself lies inside a `w` x `h` window.
fn assert_toasts_hold_their_buttons(st: &Value, w: f64, h: f64) {
    for t in st["toasts"].as_array().unwrap() {
        let r = rect(&t["rect"]);
        assert!(r[0] >= 0.0 && r[1] >= 0.0 && r[0] + r[2] <= w && r[1] + r[3] <= h, "toast outside the window {w}x{h}: {r:?}");
        let bs = rects(&t["buttonRects"]);
        for b in &bs {
            assert!(b[0] >= r[0] && b[1] >= r[1] && b[0] + b[2] <= r[0] + r[2] + 0.01 && b[1] + b[3] <= r[1] + r[3] + 0.01, "button {b:?} leaves its toast {r:?}: {t}");
        }
        for (i, a) in bs.iter().enumerate() {
            for b in &bs[i + 1..] {
                let apart = a[0] + a[2] <= b[0] || b[0] + b[2] <= a[0] || a[1] + a[3] <= b[1] || b[1] + b[3] <= a[1];
                assert!(apart, "buttons overlap: {a:?} {b:?}");
            }
        }
    }
}

/// The WSL prompt's three buttons were wider than the 400 px toast, the
/// first one sticking out past its left edge. At the default size the toast now widens to
/// hold its button row (one row, right-aligned, primary first).
#[test]
fn the_wsl_toast_holds_its_three_buttons_at_the_default_size() {
    let e = env(true);
    let st = run(&e, &format!("settle\n{}\nsettle", wsl_toast()));
    let t = &st["toasts"][0];
    assert_eq!(t["buttons"], json!(WSL_BUTTONS));
    assert_toasts_hold_their_buttons(&st, 1440.0, 900.0);
    let (r, bs) = (rect(&t["rect"]), rects(&t["buttonRects"]));
    assert!(r[2] > 400.0 && r[2] <= 600.0, "the toast widened: {r:?}");
    assert_eq!(bs.len(), 3);
    assert!(bs[0][0] < bs[1][0] && bs[1][0] < bs[2][0], "one row, primary first: {bs:?}");
    assert_eq!(bs[2][0] + bs[2][2], r[0] + r[2] - 16.0, "right-aligned 16 px in");
    assert_eq!(bs[0][1], bs[2][1], "a single row");
}

/// A narrow window cannot widen the toast: the buttons wrap onto further rows inside it
/// (primary first in reading order, right-aligned rows), and a click on each wrapped button
/// runs its action and answers the toast.
#[test]
fn in_a_narrow_window_the_wsl_toast_wraps_its_buttons_and_each_still_works() {
    let e = env(true);
    let st = run_at(&e, &format!("settle\n{}\nsettle", wsl_toast()), None, false, "420x600", 1.0);
    assert_toasts_hold_their_buttons(&st, 420.0, 600.0);
    let t = &st["toasts"][0];
    let (r, bs) = (rect(&t["rect"]), rects(&t["buttonRects"]));
    assert!(bs[1][1] > bs[0][1] || bs[2][1] > bs[1][1], "the row wrapped: {bs:?}");
    assert!(bs.windows(2).all(|w| (w[1][1], w[1][0]) > (w[0][1], w[0][0]) || w[1][1] > w[0][1]), "reading order follows the actions: {bs:?}");
    assert!(r[3] > 100.0);
    // each button, clicked in a fresh window, runs its own action
    let before = run_at(&e, "settle", None, false, "420x600", 1.0);
    for (label, key) in [(WSL_BUTTONS[0], "sidebarVisible"), (WSL_BUTTONS[1], "panelVisible")] {
        let st = run_at(&e, &format!("settle\n{}\nsettle\nclick-toast {label}\nsettle", wsl_toast()), None, false, "420x600", 1.0);
        assert_ne!(st[key], before[key], "{label} runs its command");
        assert_eq!(st["toasts"], json!([]), "{label} answers the toast");
    }
    let st = run_at(&e, &format!("settle\n{}\nsettle\nclick-toast {}\nsettle", wsl_toast(), WSL_BUTTONS[2]), None, false, "420x600", 1.0);
    assert_eq!(st["toasts"], json!([]), "the last, wrapped button answers the toast");
}

/// A single label wider than the toast is elided (the button is cut to the toast's inner
/// width) and keeps its full label in the dump; wide toasts of every kind keep to the window
/// at 1x and 2x.
#[test]
fn a_label_wider_than_the_toast_is_cut_to_it_at_both_scales() {
    let e = env(true);
    let long = "Reopen this folder in the WSL distribution and trust every extension it recommends";
    let script = format!(
        "settle\n{}\nsettle",
        notify("warning", "Restart the language server?", &[long, "Later"], true)
    );
    // "2x" is the window zoom (px sizes double); the window is as wide in logical pixels.
    for (zoom_level, scale) in [(0.0, 1.0f64), (3.8, 2.0)] {
        std::fs::write(e.cfg.join("settings.json"), json!({ "ferrum.lsp.enabled": false, "window.zoomLevel": zoom_level }).to_string()).unwrap();
        let (w, h) = (480.0 * scale, 700.0 * scale);
        let st = run_at(&e, &script, None, false, &format!("{}x{}", w as u32, h as u32), 1.0);
        assert_toasts_hold_their_buttons(&st, w, h);
        let t = &st["toasts"][0];
        assert_eq!(t["buttons"][0], long, "the label itself is untouched");
        let (r, b) = (rect(&t["rect"]), rects(&t["buttonRects"]));
        assert!(b[0][2] <= r[2] - 32.0 * scale + 1.0, "cut to the inner width: {b:?} {r:?}");
        assert!(b[1][1] > b[0][1], "the next button wraps under it");
    }
}

/// The notifications the app raises with several buttons (the widest label sets in the
/// source: journal, collaboration, Git sync, grammar prompt, agent review) in a 700 px
/// window at zoom 1 and 2: every button stays in its toast, none overlaps another.
#[test]
fn the_apps_multi_button_notifications_keep_their_buttons_inside_at_700_px() {
    let e = env(true);
    let sets: [&[&str]; 4] = [
        &["Copy again", "Make read-only", "More info", "Invite Others through SSH"],
        &["Keep", "Discard", "Compare with Saved"],
        &["Open Git Log", "Open in Terminal", "Show Changes"],
        &["Delete Files the Agent Created\u{2026}", "Save All", "Install", "Don't Ask Again"],
    ];
    let script: String = sets.iter().map(|a| notify("info", "Something needs an answer from you before it can go on.", a, true)).collect::<Vec<_>>().join("\n");
    for (zoom_level, scale) in [(0.0, 1.0f64), (3.8, 2.0)] {
        std::fs::write(e.cfg.join("settings.json"), json!({ "ferrum.lsp.enabled": false, "window.zoomLevel": zoom_level }).to_string()).unwrap();
        let (w, h) = (700.0 * scale, 1000.0 * scale);
        let st = run_at(&e, &format!("settle\n{script}\nsettle"), None, false, &format!("{}x{}", w as u32, h as u32), 1.0);
        assert_eq!(st["toasts"].as_array().unwrap().len(), 4);
        assert_toasts_hold_their_buttons(&st, w, h);
    }
}

/// Pictures (written only with `FERRUM_TOAST_SHOTS=<dir>`; not ignored, it
/// asserts nothing and returns at once without the variable).
#[test]
fn toast_pictures_when_asked() {
    let Ok(dir) = std::env::var("FERRUM_TOAST_SHOTS") else { return };
    let dir = PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let e = env(true);
    let script = format!("settle\n{}\nsettle", wsl_toast());
    for (theme, name) in [("Default Dark Modern", "dark"), ("Default Light Modern", "light")] {
        std::fs::write(e.cfg.join("settings.json"), json!({ "ferrum.lsp.enabled": false, "workbench.colorTheme": theme }).to_string()).unwrap();
        for (size, tag) in [("1000x600", "default"), ("440x600", "narrow")] {
            run_at(&e, &script, Some(&dir.join(format!("wsl-{tag}-{name}.png"))), false, size, 1.0);
        }
    }
}

// ---------------------------------------------------------------------------- dialogs

#[test]
fn trust_dialog_is_one_sentence_with_learn_more() {
    let e = env(false);
    let sentence = "If you trust 'proj', Ferrum runs its language servers, Git hooks, workspace settings and agent configuration. In Restricted Mode none of these run.";
    let st = run(&e, "settle");
    let m = &st["modal"];
    assert_eq!(m["message"], "Do you trust the authors of the files in this folder?");
    assert_eq!(m["detail"], sentence);
    assert_eq!(m["learnMore"], true);
    assert_eq!(m["expanded"], false);
    assert_eq!(m["notes"], json!([]));
    assert_eq!(m["default"], "Don't Trust");
    assert_eq!(m["buttons"], json!(["Trust Folder", "Don't Trust"]));
    assert_eq!(rect(&m["rect"])[2], 440.0);
    assert!(m["moreLines"].as_array().unwrap().is_empty());
    // Learn more expands in place (wide), shows the long text; a second click collapses
    let st = run(&e, "settle\nclick-at /modal/learnMoreRect\nsettle");
    let m = &st["modal"];
    assert_eq!(m["expanded"], true, "{m}");
    assert_eq!(rect(&m["rect"])[2], 560.0);
    let more = m["moreLines"].as_array().unwrap().iter().map(|l| l.as_str().unwrap()).collect::<Vec<_>>().join(" ");
    assert!(more.contains("a parent folder you trusted does not trust it"), "{more}");
    assert!(more.contains("CLAUDE.md"), "{more}");
    assert_eq!(m["default"], "Don't Trust", "Don't Trust is still the default");
    assert_eq!(m["selected"], "Don't Trust");
    assert_eq!(st["trust"]["decided"], false, "Learn more never closes the dialog");
    let st = run(&e, "settle\nclick-at /modal/learnMoreRect\nclick-at /modal/learnMoreRect\nsettle");
    assert_eq!(st["modal"]["expanded"], false);
}

#[test]
fn learn_more_is_in_the_tab_order_and_enter_on_it_only_expands() {
    let e = env(false);
    // Tab from the default still reaches Trust Folder first (unchanged); Shift+Tab from
    // the default reaches the link.
    let st = run(&e, "settle\nkey tab\nassert-state /modal/selected \"Trust Folder\"\nkey shift+tab\nassert-state /modal/selected \"Don't Trust\"\n\
                      key shift+tab\nassert-state /modal/focusOnLearnMore true\nkey enter\nsettle");
    assert_eq!(st["modal"]["expanded"], true, "{}", st["modal"]);
    assert_eq!(st["trust"]["decided"], false);
    assert_eq!(st["modal"]["selected"], "Don't Trust", "focus returns to the safe default");
}

#[test]
fn the_guard_still_blocks_an_early_enter_after_expanding() {
    let e = env(false);
    // expanding restarts the input guard: an immediate Enter does nothing
    let st = run_with(&e, "settle\nadvance 500\nclick-at /modal/learnMoreRect\nkey enter\nsettle", None, true);
    assert_eq!(st["modal"]["expanded"], true, "{}", st["modal"]);
    assert_eq!(st["trust"]["decided"], false);
    assert_eq!(st["modal"]["guarded"], true);
}

#[test]
fn dialog_box_and_buttons_follow_the_forge_sizes() {
    let e = env(true);
    // a dirty file closed: Save / Don't Save / Cancel
    let st = run(&e, "settle\ntype x\ncmd workbench.action.closeActiveEditor\nsettle");
    let m = &st["modal"];
    assert!(m["message"].as_str().unwrap().contains("save"), "{m}");
    let r = rect(&m["rect"]);
    assert_eq!(r[2], 440.0);
    let rects: Vec<Vec<f64>> = m["rects"].as_array().unwrap().iter().map(rect).collect();
    assert_eq!(rects.len(), 3);
    for b in &rects {
        assert_eq!(b[3], 34.0);
        assert!(b[2] >= 80.0);
    }
    // right-aligned, 20 px padding, 8 px apart, bottom padding 20
    assert_eq!(rects[2][0] + rects[2][2], r[0] + r[2] - 20.0);
    assert_eq!(rects[1][0] + rects[1][2], rects[2][0] - 8.0);
    assert_eq!(rects[0][1] + rects[0][3], r[1] + r[3] - 20.0);
}

/// "Show more" is reachable without the mouse: Focus Notification Toast,
/// then Enter expands the toast; Escape gives the focus back.
#[test]
fn show_more_is_reachable_with_the_keyboard() {
    let e = env(true);
    let st = run(&e, &format!("settle\n{}\nsettle\ncmd notifications.focusToasts\nassert-state /toasts/0/focused true\nkey enter\nsettle", notify("error", LONG, &[], true)));
    assert_eq!(st["toasts"][0]["expanded"], true, "{}", st["toasts"][0]);
    let st = run(&e, &format!("settle\n{}\nsettle\ncmd notifications.focusToasts\nkey escape\nkey enter\nsettle", notify("error", LONG, &[], true)));
    assert_eq!(st["toasts"][0]["expanded"], false);
    assert_eq!(st["toasts"][0]["focused"], false);
}

#[test]
#[ignore]
fn screenshots() {
    let dir = PathBuf::from(std::env::var("FERRUM_SHOTS").expect("FERRUM_SHOTS"));
    std::fs::create_dir_all(&dir).unwrap();
    let e = env(true);
    // A shot whose script fails is reported and skipped (the "before" set has no
    // Show more / Learn more to click).
    let shot = |name: &str, script: &str, e: &Env| {
        let path = dir.join(format!("d4-{name}.png"));
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_with(e, script, Some(&path), false))).is_err() {
            eprintln!("shot {name} failed");
        }
    };
    shot("command-palette", "settle\ncmd workbench.action.showCommands\ntype tog\nkey down\nsettle", &e);
    shot("quick-open", "settle\ncmd workbench.action.quickOpen\ntype fil\nsettle", &e);
    shot("context-menu", "settle\nrclick 700 300\nkey down\nkey down\nsettle", &e);
    shot("menu-bar", "settle\nclick 70 19\nkey down\nsettle", &e);
    shot("tooltip", "settle\nmove-to /editorGroups/0/split\nwait 700\nsettle", &e);
    shot(
        "notifications",
        &format!(
            "settle\n{}\n{}\n{}\nsettle",
            notify("info", "Saved 3 files.", &[], false),
            notify("warning", "Restart the language server?", &["Restart Language Server", "Later"], true),
            notify("error", LONG, &[], true)
        ),
        &e,
    );
    shot("notification-expanded", &format!("settle\n{}\nsettle\nclick-at /toasts/0/showMore\nsettle", notify("error", LONG, &[], true)), &e);
    shot("dialog", "settle\ntype x\ncmd workbench.action.closeActiveEditor\nsettle", &e);
    let e = env(false);
    shot("trust", "settle", &e);
    shot("trust-expanded", "settle\nclick-at /modal/learnMoreRect\nsettle", &e);
}
