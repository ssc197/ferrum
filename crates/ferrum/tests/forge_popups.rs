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
    cmd.arg("--size").arg("1440x900").arg("--script").arg(&sp).arg(&e.ws).arg(e.ws.join("src/main.rs"));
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

// ---------------------------------------------------------------------------- dialogs

#[test]
fn trust_dialog_is_one_sentence_with_learn_more() {
    let e = env(false);
    let sentence = "Trusting 'proj' lets Ferrum run its language servers, Git hooks, workspace settings and agent configuration; in Restricted Mode none of these run.";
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
