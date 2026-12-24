//! The Forge welcome page: the full page of an empty
//! window (greeting, Start actions whose commands exist, recent folders with their remote
//! tags, the agent card, "Show this page on startup"), the compact page of an empty group
//! in an open folder, keyboard activation and the narrow layout, on the real `ferrum`
//! binary in scripted headless mode.
//!
//! `FERRUM_SHOTS=<dir> cargo test -p ferrum --test forge_welcome -- --ignored screenshots`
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
    std::fs::write(ws.join("src/main.rs"), "fn main() {}\n").unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, true).unwrap();
    if let Some(s) = settings {
        std::fs::write(cfg.join("settings.json"), s.to_string()).unwrap();
    }
    // The recent folders the page lists (the data the Open Recent picker uses).
    let state = json!({
        "recent_folders": ["/work/alpha", "/work/nested/beta"],
        "recent_remote_folders": ["wsl+Ubuntu:/home/u/gamma", "ssh-remote+devbox:/srv/delta"],
    });
    std::fs::write(cfg.join("state.json"), state.to_string()).unwrap();
    Env { _dir: dir, root, ws, cfg }
}

/// Runs `script` in a window opened on `args`; returns (exit code, output, final state).
fn run_args(e: &Env, size: &str, args: &[&Path], script: &str, shot: Option<&Path>) -> (i32, String, Value) {
    let sp = e.root.join("script.txt");
    let state = e.root.join("state-dump.json");
    let _ = std::fs::remove_file(&state);
    std::fs::write(&sp, format!("{script}\ndump-state {}\n", state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    match shot {
        Some(p) => cmd.arg("--screenshot").arg(p),
        None => cmd.arg("--no-render"),
    };
    cmd.arg("--size").arg(size).arg("--script").arg(&sp);
    for a in args {
        cmd.arg(a);
    }
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("HOME", e.root.join("home"))
        .env("FERRUM_LOG", "warn");
    let out = common::output(&mut cmd);
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let st = std::fs::read_to_string(&state).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), text, st)
}

/// An empty window (no folder, no file).
fn run_empty(e: &Env, script: &str) -> Value {
    let (code, out, st) = run_args(e, "1440x900", &[], script, None);
    assert_eq!(code, 0, "ferrum failed: {out}");
    st
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array().unwrap_or_else(|| panic!("not an array: {v}")).iter().map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string())).collect()
}

fn rect(v: &Value) -> Vec<f64> {
    v.as_array().unwrap_or_else(|| panic!("not a rect: {v}")).iter().map(|x| x.as_f64().unwrap()).collect()
}

#[test]
fn an_empty_window_shows_the_full_page_with_start_rows_and_recent_folders() {
    let e = env(None);
    let st = run_empty(&e, "settle");
    let w = &st["welcome"];
    assert_eq!(w["mode"], "full", "{w}");
    // Scripted runs always say "Good evening" (no clock is read for the test).
    assert_eq!(w["greeting"], "Good evening", "{w}");
    let labels: Vec<String> = w["start"].as_array().unwrap().iter().map(|r| r["label"].as_str().unwrap().to_string()).collect();
    let cmds: Vec<String> = w["start"].as_array().unwrap().iter().map(|r| r["command"].as_str().unwrap().to_string()).collect();
    // "Clone a repository…" is hidden: `git.clone` is not a command.
    assert_eq!(
        labels,
        ["Open folder\u{2026}", "Switch to Agent Mode", "New file", "Connect to WSL, SSH or a container\u{2026}", "Join a collaboration session\u{2026}"],
        "{w}"
    );
    assert_eq!(
        cmds,
        ["workbench.action.files.openFolder", "ferrum.mode.agent", "workbench.action.files.newUntitledFile", "workbench.action.remote.showMenu", "ferrum.collab.join"],
        "{w}"
    );
    let rec = w["recent"].as_array().unwrap();
    let names: Vec<&str> = rec.iter().map(|r| r["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["alpha", "beta", "gamma", "delta"], "{w}");
    let tags: Vec<Value> = rec.iter().map(|r| r["tag"].clone()).collect();
    assert_eq!(tags, [Value::Null, Value::Null, json!("WSL"), json!("SSH")], "{w}");
    assert_eq!(rec[1]["parent"], "/work/nested", "{w}");
    // Every row was painted somewhere on screen.
    for r in w["start"].as_array().unwrap().iter().chain(rec) {
        let rr = rect(&r["rect"]);
        assert!(rr[2] > 100.0 && rr[3] >= 22.0, "{r}");
    }
    assert!(!w["agents"].as_array().unwrap().is_empty(), "{w}");
    assert_eq!(w["showOnStartup"], true, "{w}");
}

#[test]
fn enter_on_a_start_row_runs_its_command() {
    let e = env(None);
    // Tab enters the page on the first Start row; Down twice moves to "New file".
    let st = run_empty(&e, "settle\nkey tab\nkey down\nkey down\nsettle\nassert-state /welcome/focused \"New file\"\nkey enter\nsettle");
    let tabs = st["tabs"].as_array().unwrap();
    assert_eq!(tabs.len(), 1, "{st}");
    assert_eq!(tabs[0]["title"], "Untitled-1", "{}", tabs[0]);
}

#[test]
fn clicking_a_start_row_runs_its_command() {
    let e = env(None);
    let st = run_empty(&e, "settle\nclick-at /welcome/start/2/rect\nsettle");
    assert_eq!(st["tabs"].as_array().unwrap().len(), 1, "{st}");
}

#[test]
fn the_checkbox_writes_the_startup_editor_setting() {
    let e = env(Some(json!({ "editor.fontSize": 14 })));
    let st = run_empty(&e, "settle\nclick-at /welcome/checkbox\nsettle");
    let user: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    assert_eq!(user["workbench.startupEditor"], "none", "{user}");
    assert_eq!(user["editor.fontSize"], 14, "{user}");
    // "none": the empty group shows the compact page.
    assert_eq!(st["welcome"]["showOnStartup"], false, "{}", st["welcome"]);
    assert_eq!(st["welcome"]["mode"], "compact", "{}", st["welcome"]);
}

#[test]
fn a_folder_with_no_tabs_shows_the_compact_page() {
    let e = env(None);
    let (code, out, st) = run_args(&e, "1440x900", &[&e.ws], "settle", None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(st["welcome"]["mode"], "compact", "{}", st["welcome"]);
    assert_eq!(strs(&st["welcome"]["actions"]).len(), 6, "{}", st["welcome"]);
}

#[test]
fn an_open_editor_shows_no_welcome_page() {
    let e = env(None);
    let (code, out, st) = run_args(&e, "1440x900", &[&e.ws, &e.ws.join("src/main.rs")], "settle", None);
    assert_eq!(code, 0, "{out}");
    assert!(st["welcome"].is_null(), "{}", st["welcome"]);
}

#[test]
fn a_narrow_window_puts_recent_under_start() {
    let e = env(None);
    let (code, out, st) = run_args(&e, "760x900", &[], "settle", None);
    assert_eq!(code, 0, "{out}");
    let w = &st["welcome"];
    let start = rect(&w["startColumn"]);
    let recent = rect(&w["recentColumn"]);
    assert!(recent[1] >= start[1] + start[3], "recent {recent:?} under start {start:?}");
    assert_eq!(recent[0], start[0], "same left edge");
    // A wide window keeps them side by side.
    let st = run_empty(&e, "settle");
    let start = rect(&st["welcome"]["startColumn"]);
    let recent = rect(&st["welcome"]["recentColumn"]);
    assert_eq!(recent[1], start[1]);
    assert!(recent[0] >= start[0] + start[2] + 72.0 - 0.5, "{recent:?} {start:?}");
}

#[test]
fn the_agent_card_opens_the_chat() {
    let e = env(None);
    let st = run_empty(&e, "settle\nclick-at /welcome/agentCard\nsettle");
    assert_eq!(st["auxVisible"], true, "{}", st["welcome"]);
}

#[test]
fn more_opens_the_recent_picker() {
    let e = env(None);
    let st = run_empty(&e, "settle\nclick-at /welcome/more\nsettle");
    assert!(!st["quickInput"]["mode"].is_null(), "{st}");
    assert!(strs(&st["quickInput"]["items"]).contains(&"alpha".to_string()), "{}", st["quickInput"]);
}

#[test]
fn the_page_is_idle_when_shown() {
    let e = env(None);
    let a = e.root.join("a.json");
    let st = run_empty(&e, &format!("blur\nsettle\ndump-state {}\nwait 4000", a.display()));
    let a: Value = serde_json::from_str(&std::fs::read_to_string(&a).unwrap()).unwrap();
    assert_eq!(st["timers"], json!([]), "{}", st["timers"]);
    assert_eq!(a["redraws"], st["redraws"], "the idle page repainted");
    assert_eq!(a["wakes"], st["wakes"], "the idle page woke the UI");
}

#[test]
#[ignore]
fn screenshots() {
    let dir = PathBuf::from(std::env::var("FERRUM_SHOTS").expect("FERRUM_SHOTS"));
    std::fs::create_dir_all(&dir).unwrap();
    let e = env(None);
    let shot = |name: &str, size: &str, args: &[&Path], script: &str| {
        let path = dir.join(format!("d6-{name}.png"));
        let (code, out, _) = run_args(&e, size, args, script, Some(&path));
        if code != 0 {
            eprintln!("shot {name} failed: {out}");
        }
    };
    shot("welcome-full", "1440x900", &[], "settle");
    shot("welcome-focus", "1440x900", &[], "settle\nkey tab\nkey down\nsettle");
    shot("welcome-narrow", "760x900", &[], "settle");
    shot("welcome-compact", "1440x900", &[&e.ws], "settle");
}

/// The row that starts a connection runs the remote menu command, which stays registered with Remote
/// off (it is the way out of a connected window): the row is listed only with Remote on.
#[test]
fn the_connect_row_is_listed_only_with_remote_on() {
    let labels = |settings: Option<Value>| -> Vec<String> {
        let e = env(settings);
        let st = run_empty(&e, "settle");
        st["welcome"]["start"].as_array().unwrap().iter().map(|r| r["label"].as_str().unwrap().to_string()).collect()
    };
    let on = labels(None);
    assert!(on.iter().any(|l| l.starts_with("Connect to WSL")), "{on:?}");
    let off = labels(Some(json!({"ferrum.features.remote": false})));
    assert!(!off.iter().any(|l| l.starts_with("Connect to WSL")), "{off:?}");
    assert!(off.iter().any(|l| l.starts_with("Open folder")), "{off:?}");
}

// ---- hover: the rows of the page look and act clickable ----

/// `list.hoverBackground` of the default theme (Ferrum Forge): what a hovered list row is painted with
/// everywhere.
const LIST_HOVER: &str = "#251F1AFF";

/// The point of a row where a click and the hover are tried: inside the row, off its text.
fn spot(r: &[f64]) -> (f64, f64) {
    (r[0] + r[2] - 5.0, r[1] + r[3] * 0.5)
}

/// The rects of the Start rows, the Recent rows and More as the page lays them out.
fn layout(e: &Env) -> (Vec<Vec<f64>>, Vec<Vec<f64>>, Vec<f64>) {
    let st = run_empty(e, "settle");
    let w = &st["welcome"];
    let start = w["start"].as_array().unwrap().iter().map(|r| rect(&r["rect"])).collect();
    let recent = w["recent"].as_array().unwrap().iter().map(|r| rect(&r["rect"])).collect();
    (start, recent, rect(&w["more"]))
}

/// Runs `script` (pointer steps) and reads, after it, the state and every filled rect the window paints
/// as (x, y, w, h, fill).
fn hovered(e: &Env, script: &str) -> (Value, Vec<(Vec<f64>, String)>) {
    let painted = e.root.join("painted.json");
    let _ = std::fs::remove_file(&painted);
    let st = run_empty(e, &format!("settle\n{script}\nsettle\ndump-painted {}", painted.display()));
    let p: Value = serde_json::from_str(&std::fs::read_to_string(&painted).unwrap()).unwrap();
    let items = p.as_array().cloned().or_else(|| p["items"].as_array().cloned()).unwrap_or_else(|| panic!("dump-painted: {p}"));
    let fills = items.iter().filter(|i| i["kind"] == "rect").map(|i| (rect(&i["rect"]), i["fill"].as_str().unwrap().to_string())).collect();
    (st, fills)
}

/// How many rects of exactly `r` are painted in the hover colour.
fn hover_fills(fills: &[(Vec<f64>, String)], r: &[f64]) -> usize {
    fills.iter().filter(|(fr, c)| c == LIST_HOVER && fr.iter().zip(r).all(|(a, b)| (a - b).abs() < 0.01)).count()
}

fn all_hover_fills(fills: &[(Vec<f64>, String)]) -> usize {
    fills.iter().filter(|(_, c)| c == LIST_HOVER).count()
}

fn move_to(r: &[f64]) -> String {
    let (x, y) = spot(r);
    format!("move {x} {y}")
}

/// The compact page: a hovered row keeps its label and its keys readable, so the hover colour is painted
/// before them (`dump-painted` lists what is painted in paint order).
#[test]
fn a_hovered_row_of_the_compact_page_keeps_its_text_over_the_hover_colour() {
    let e = env(None);
    let (code, out, st) = run_args(&e, "1440x900", &[&e.ws], "settle", None);
    assert_eq!(code, 0, "{out}");
    let rows: Vec<Vec<f64>> = st["welcome"]["rows"].as_array().unwrap().iter().map(rect).collect();
    let labels = strs(&st["welcome"]["actions"]);
    assert_eq!(rows.len(), labels.len());
    let dump = |i: usize| e.root.join(format!("painted-{i}.json"));
    let script: String = rows.iter().enumerate().map(|(i, r)| format!("{}\nsettle\nassert-state /welcome/hover \"{}\"\ndump-painted {}\n", move_to(r), labels[i], dump(i).display())).collect();
    let (code, out, _) = run_args(&e, "1440x900", &[&e.ws], &format!("settle\n{script}"), None);
    assert_eq!(code, 0, "{out}");
    for (i, r) in rows.iter().enumerate() {
        let p: Value = serde_json::from_str(&std::fs::read_to_string(dump(i)).unwrap()).unwrap();
        let items = p.as_array().cloned().or_else(|| p["items"].as_array().cloned()).unwrap_or_else(|| panic!("dump-painted: {p}"));
        let fill = items
            .iter()
            .position(|it| it["kind"] == "rect" && it["fill"] == LIST_HOVER && rect(&it["rect"]).iter().zip(r).all(|(a, b)| (a - b).abs() < 0.01))
            .unwrap_or_else(|| panic!("{}: no hover colour in the row", labels[i]));
        let texts: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, it)| it["kind"] == "text")
            .filter(|(_, it)| {
                let (x, y) = (it["x"].as_f64().unwrap(), it["y"].as_f64().unwrap());
                x >= r[0] && x < r[0] + r[2] && y >= r[1] && y <= r[1] + r[3]
            })
            .map(|(n, _)| n)
            .collect();
        assert!(texts.iter().any(|n| items[*n]["text"] == labels[i].as_str()), "{}: its label is not painted in the row", labels[i]);
        assert!(texts.iter().all(|n| *n > fill), "{}: the hover colour is painted over the row's text", labels[i]);
    }
}

#[test]
fn hovering_a_start_row_paints_the_list_hover_background_in_that_row_only() {
    let e = env(None);
    let (start, _, _) = layout(&e);
    let (st, fills) = hovered(&e, &move_to(&start[2]));
    assert_eq!(st["welcome"]["hover"], "New file", "{}", st["welcome"]);
    assert_eq!(hover_fills(&fills, &start[2]), 1, "the hovered row is not painted in the hover colour");
    assert_eq!(all_hover_fills(&fills), 1, "another rect has the hover colour");
    // Nothing hovered: no row has it.
    let (st, fills) = hovered(&e, "move 5 5");
    assert!(st["welcome"]["hover"].is_null(), "{}", st["welcome"]);
    assert_eq!(all_hover_fills(&fills), 0);
}

#[test]
fn moving_to_another_start_row_moves_the_hover_and_leaving_clears_it() {
    let e = env(None);
    let (start, _, _) = layout(&e);
    let (st, fills) = hovered(&e, &format!("{}\n{}", move_to(&start[2]), move_to(&start[1])));
    assert_eq!(st["welcome"]["hover"], "Switch to Agent Mode", "{}", st["welcome"]);
    assert_eq!(hover_fills(&fills, &start[1]), 1);
    assert_eq!(hover_fills(&fills, &start[2]), 0, "the first row kept its hover");
    // The pointer leaves the window.
    let (st, fills) = hovered(&e, &format!("{}\nmouseleave", move_to(&start[2])));
    assert!(st["welcome"]["hover"].is_null(), "{}", st["welcome"]);
    assert_eq!(all_hover_fills(&fills), 0, "a hover stayed after the pointer left");
}

#[test]
fn the_first_start_row_also_shows_the_hover_colour_when_hovered() {
    let e = env(None);
    let (start, _, _) = layout(&e);
    let (_, fills) = hovered(&e, &move_to(&start[0]));
    assert_eq!(hover_fills(&fills, &start[0]), 1);
}

#[test]
fn hovering_a_recent_row_paints_the_list_hover_background_in_that_row_only() {
    let e = env(None);
    let (_, recent, _) = layout(&e);
    let (st, fills) = hovered(&e, &move_to(&recent[1]));
    assert_eq!(st["welcome"]["hover"], "beta", "{}", st["welcome"]);
    assert_eq!(hover_fills(&fills, &recent[1]), 1);
    assert_eq!(all_hover_fills(&fills), 1);
    let (st, fills) = hovered(&e, &format!("{}\n{}", move_to(&recent[1]), move_to(&recent[3])));
    assert_eq!(st["welcome"]["hover"], "delta", "{}", st["welcome"]);
    assert_eq!(hover_fills(&fills, &recent[3]), 1);
    assert_eq!(hover_fills(&fills, &recent[1]), 0);
    let (st, fills) = hovered(&e, &format!("{}\nmouseleave", move_to(&recent[1])));
    assert!(st["welcome"]["hover"].is_null());
    assert_eq!(all_hover_fills(&fills), 0);
}

#[test]
fn hovering_more_underlines_it_in_the_link_hover_colour() {
    let e = env(None);
    let (_, _, more) = layout(&e);
    let painted = |script: &str| -> Vec<Value> {
        let path = e.root.join("painted.json");
        let _ = std::fs::remove_file(&path);
        run_empty(&e, &format!("settle\n{script}\nsettle\ndump-painted {}", path.display()));
        let p: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        p.as_array().cloned().or_else(|| p["items"].as_array().cloned()).unwrap()
    };
    let inside = |i: &Value| {
        let x = i["x"].as_f64().or_else(|| i["rect"][0].as_f64()).unwrap();
        let y = i["y"].as_f64().or_else(|| i["rect"][1].as_f64()).unwrap();
        x >= more[0] && x <= more[0] + more[2] && y >= more[1] - 1.0 && y <= more[1] + more[3]
    };
    let still = painted("move 5 5");
    let on = painted(&move_to(&more));
    let rects = |v: &[Value]| v.iter().filter(|i| i["kind"] == "rect" && inside(i)).count();
    assert_eq!(rects(&on), rects(&still) + 1, "More has no underline while hovered");
    let color = |v: &[Value]| v.iter().find(|i| i["kind"] == "text" && i["text"].as_str().is_some_and(|t| t.starts_with("More"))).map(|i| i["color"].clone());
    assert!(color(&on).is_some(), "More was not painted");
    let (st, _) = hovered(&e, &move_to(&more));
    assert_eq!(st["welcome"]["hover"], "More", "{}", st["welcome"]);
}

#[test]
fn the_hover_rectangle_is_the_click_rectangle() {
    let e = env(None);
    let (start, _, _) = layout(&e);
    // The hover is on "New file" at this point; a click at the same point runs that row.
    let (x, y) = spot(&start[2]);
    let st = run_empty(&e, &format!("settle\nmove {x} {y}\nsettle\nassert-state /welcome/hover \"New file\"\nmousedown {x} {y}\nmouseup {x} {y}\nsettle"));
    assert_eq!(st["tabs"].as_array().unwrap().len(), 1, "{st}");
    assert_eq!(st["tabs"][0]["title"], "Untitled-1", "{}", st["tabs"][0]);
    // Just outside the row's rectangle: no hover and a click runs nothing.
    let out_y = start[2][1] + start[2][3] + 2.0;
    let (x, y) = (x, out_y);
    let st = run_empty(&e, &format!("settle\nmove {x} {y}\nsettle\nassert-state /welcome/hover null\nmousedown {x} {y}\nmouseup {x} {y}\nsettle"));
    assert_eq!(st["tabs"].as_array().unwrap().len(), 0, "{st}");
}

#[test]
fn a_pointer_moving_inside_one_row_asks_for_no_frame() {
    let e = env(None);
    let (start, _, _) = layout(&e);
    let r = &start[2];
    let a = e.root.join("a.json");
    let b = e.root.join("b.json");
    let st = run_empty(
        &e,
        &format!(
            "settle\nmove {} {}\nsettle\ndump-state {}\nmove {} {}\nmove {} {}\nmove {} {}\nsettle\ndump-state {}",
            r[0] + 20.0,
            r[1] + 5.0,
            a.display(),
            r[0] + 60.0,
            r[1] + 12.0,
            r[0] + r[2] * 0.5,
            r[1] + r[3] - 6.0,
            r[0] + r[2] - 8.0,
            r[1] + 8.0,
            b.display()
        ),
    );
    let a: Value = serde_json::from_str(&std::fs::read_to_string(&a).unwrap()).unwrap();
    let b: Value = serde_json::from_str(&std::fs::read_to_string(&b).unwrap()).unwrap();
    assert_eq!(b["welcome"]["hover"], "New file", "{}", st["welcome"]);
    assert_eq!(a["redraws"], b["redraws"], "moving inside a row repainted: {} -> {}", a["redraws"], b["redraws"]);
    assert_eq!(st["timers"], json!([]), "a timer is armed");
    // Entering the next row is one frame.
    let c = e.root.join("c.json");
    let st = run_empty(&e, &format!("settle\n{}\nsettle\ndump-state {}\n{}", move_to(&start[2]), c.display(), move_to(&start[1])));
    let c: Value = serde_json::from_str(&std::fs::read_to_string(&c).unwrap()).unwrap();
    assert_eq!(st["redraws"].as_u64().unwrap() - c["redraws"].as_u64().unwrap(), 1, "{} -> {}", c["redraws"], st["redraws"]);
}

#[test]
fn no_row_is_hovered_under_an_overlay_and_the_hover_does_not_come_back_stale() {
    let e = env(None);
    let (start, _, _) = layout(&e);
    // The Command Palette opens over the page while the pointer stays on a row.
    let (st, fills) = hovered(&e, &format!("{}\nkey ctrl+shift+p", move_to(&start[2])));
    assert!(!st["quickInput"]["mode"].is_null(), "the palette did not open: {}", st["quickInput"]);
    assert!(st["welcome"]["hover"].is_null(), "a row stayed hovered under the palette: {}", st["welcome"]);
    assert_eq!(all_hover_fills(&fills), 0, "a row is painted hovered under the palette");
    // The pointer moves onto another row under the palette: still none; after it closes, none until a move.
    let (st, fills) = hovered(&e, &format!("{}\nkey ctrl+shift+p\n{}\nkey escape", move_to(&start[2]), move_to(&start[1])));
    assert!(st["quickInput"]["mode"].is_null(), "{}", st["quickInput"]);
    assert!(st["welcome"]["hover"].is_null(), "{}", st["welcome"]);
    assert_eq!(all_hover_fills(&fills), 0);
    // And a click that opens the picker (More) leaves nothing hovered.
    let (_, _, more) = layout(&e);
    let (x, y) = spot(&more);
    let (st, fills) = hovered(&e, &format!("move {x} {y}\nmousedown {x} {y}\nmouseup {x} {y}"));
    assert!(!st["quickInput"]["mode"].is_null(), "{st}");
    assert!(st["welcome"]["hover"].is_null(), "{}", st["welcome"]);
    assert_eq!(all_hover_fills(&fills), 0);
}

#[test]
fn no_hover_is_left_after_a_click_closes_the_page() {
    let e = env(None);
    let (start, _, _) = layout(&e);
    // "New file" opens a tab: the page is gone, so is its hover.
    let (x, y) = spot(&start[2]);
    let st = run_empty(&e, &format!("settle\nmove {x} {y}\nmousedown {x} {y}\nmouseup {x} {y}\nsettle"));
    assert_eq!(st["tabs"].as_array().unwrap().len(), 1, "{st}");
    assert!(st["welcome"].is_null(), "{}", st["welcome"]);
    assert_eq!(st["cursor"], "Default", "the hand stayed over an editor");
}

#[test]
fn the_pointer_cursor_is_the_hand_over_a_row_and_the_default_elsewhere() {
    let e = env(None);
    let (start, recent, more) = layout(&e);
    let cursor = |script: &str| run_empty(&e, &format!("settle\n{script}\nsettle"))["cursor"].clone();
    assert_eq!(cursor(&move_to(&start[1])), "Pointer");
    assert_eq!(cursor(&move_to(&recent[0])), "Pointer");
    assert_eq!(cursor(&move_to(&more)), "Pointer");
    assert_eq!(cursor("move 5 5"), "Default");
    assert_eq!(cursor(&format!("{}\nmouseleave\nmove 5 5", move_to(&start[1]))), "Default");
    assert_eq!(cursor(&format!("{}\nmove 5 5", move_to(&start[1]))), "Default");
}

#[test]
fn the_keyboard_focus_look_stays_apart_from_the_hover() {
    let e = env(None);
    let (start, _, _) = layout(&e);
    // Focus on "New file" by keys, the pointer on another row: the focus ring is on the focused row only,
    // the hover colour on the hovered row only.
    let painted = e.root.join("painted.json");
    let st = run_empty(&e, &format!("settle\nkey tab\nkey down\nkey down\n{}\nsettle\ndump-painted {}", move_to(&start[1]), painted.display()));
    assert_eq!(st["welcome"]["focused"], "New file", "{}", st["welcome"]);
    assert_eq!(st["welcome"]["hover"], "Switch to Agent Mode", "{}", st["welcome"]);
    let p: Value = serde_json::from_str(&std::fs::read_to_string(&painted).unwrap()).unwrap();
    let items = p.as_array().cloned().or_else(|| p["items"].as_array().cloned()).unwrap();
    let ringed = |r: &[f64]| items.iter().filter(|i| i["kind"] == "rect" && i["borderWidth"].as_f64().unwrap_or(0.0) > 0.0 && {
        let q = rect(&i["rect"]);
        (q[0] - (r[0] - 4.0)).abs() < 0.5 && (q[1] - (r[1] - 4.0)).abs() < 0.5 && (q[2] - (r[2] + 8.0)).abs() < 0.5 && (q[3] - (r[3] + 8.0)).abs() < 0.5
    }).count();
    assert_eq!(ringed(&start[2]), 1, "the focused row has no ring");
    assert_eq!(ringed(&start[1]), 0, "the hovered row has a focus ring");
    let fills: Vec<(Vec<f64>, String)> = items.iter().filter(|i| i["kind"] == "rect").map(|i| (rect(&i["rect"]), i["fill"].as_str().unwrap().to_string())).collect();
    assert_eq!(hover_fills(&fills, &start[1]), 1, "the hovered row has no hover colour");
}

#[test]
fn the_compact_page_rows_show_the_hover_too() {
    let e = env(None);
    let (code, out, st) = run_args(&e, "1440x900", &[&e.ws], "settle", None);
    assert_eq!(code, 0, "{out}");
    let rows: Vec<Vec<f64>> = st["welcome"]["rows"].as_array().unwrap().iter().map(rect).collect();
    let r = &rows[1];
    let painted = e.root.join("painted.json");
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    let (code, out, st) = run_args(&e, "1440x900", &[&e.ws], &format!("settle\nmove {x} {y}\nsettle\ndump-painted {}", painted.display()), None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(st["welcome"]["hover"], "Go to File", "{}", st["welcome"]);
    let p: Value = serde_json::from_str(&std::fs::read_to_string(&painted).unwrap()).unwrap();
    let items = p.as_array().cloned().or_else(|| p["items"].as_array().cloned()).unwrap();
    let fills: Vec<(Vec<f64>, String)> = items.iter().filter(|i| i["kind"] == "rect").map(|i| (rect(&i["rect"]), i["fill"].as_str().unwrap().to_string())).collect();
    assert_eq!(hover_fills(&fills, r), 1);
    assert_eq!(all_hover_fills(&fills), 1);
}

#[test]
fn the_startup_checkbox_shows_the_hover_fill_over_its_click_rectangle() {
    let e = env(None);
    let st = run_empty(&e, "settle");
    let cb = rect(&st["welcome"]["checkbox"]);
    let (_, fills) = hovered(&e, &move_to(&cb));
    assert_eq!(hover_fills(&fills, &cb), 1, "the checkbox row has no hover fill");
    assert_eq!(all_hover_fills(&fills), 1);
    let (st, _) = hovered(&e, &move_to(&cb));
    assert_eq!(st["welcome"]["hover"], "Show on startup", "{}", st["welcome"]);
}

/// Opens an overlay with `open`, then moves the pointer over Start rows: no frame is asked for, nothing is
/// hovered, and the hand is not shown.
fn overlay_swallows_moves(open: &str, up: &str) {
    let e = env(None);
    let (start, _, _) = layout(&e);
    let a = e.root.join("a.json");
    let script = format!(
        "settle\n{open}\nsettle\nassert-state {up}\ndump-state {}\nmove {} {}\nmove {} {}\nmove {} {}\nsettle",
        a.display(),
        spot(&start[1]).0,
        spot(&start[1]).1,
        spot(&start[2]).0,
        spot(&start[2]).1,
        spot(&start[3]).0,
        spot(&start[3]).1,
    );
    let st = run_empty(&e, &script);
    let a: Value = serde_json::from_str(&std::fs::read_to_string(&a).unwrap()).unwrap();
    assert_eq!(a["redraws"], st["redraws"], "moving over the page under an overlay asked for frames: {} -> {}", a["redraws"], st["redraws"]);
    assert!(st["welcome"]["hover"].is_null(), "{}", st["welcome"]);
    assert_eq!(st["cursor"], "Default", "the hand shows under an overlay");
}

#[test]
fn a_pointer_over_the_page_under_an_open_menu_asks_for_no_frame_and_hovers_nothing() {
    overlay_swallows_moves("click-at /titleBar/menus/0", "/menuOpen \"File\"");
}

#[test]
fn a_pointer_over_the_page_under_an_open_dropdown_asks_for_no_frame_and_hovers_nothing() {
    // The compact page (a folder is open): the agent menu is a dropdown over it.
    let e = env(None);
    // (the chat opens beside the page first, so the rows are measured with it open)
    let (code, out, st) = run_args(&e, "1440x900", &[&e.ws], "settle\ncmd workbench.action.chat.open\nsettle", None);
    assert_eq!(code, 0, "{out}");
    let rows: Vec<Vec<f64>> = st["welcome"]["rows"].as_array().unwrap().iter().map(rect).collect();
    let a = e.root.join("a.json");
    let pts: String = rows.iter().take(3).map(|r| format!("move {} {}\n", r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)).collect();
    let script = format!("settle\ncmd workbench.action.chat.open\nsettle\ncmd workbench.action.chat.selectAgent\nwait-for 5000 /dropdown != null\nsettle\ndump-state {}\n{pts}settle", a.display());
    let (code, out, st) = run_args(&e, "1440x900", &[&e.ws], &script, None);
    assert_eq!(code, 0, "{out}");
    let a: Value = serde_json::from_str(&std::fs::read_to_string(&a).unwrap()).unwrap();
    assert!(a["dropdown"].is_object(), "no dropdown: {}", a["dropdown"]);
    assert_eq!(a["redraws"], st["redraws"], "moving over the page under a dropdown asked for frames: {} -> {}", a["redraws"], st["redraws"]);
    assert!(st["welcome"]["hover"].is_null(), "{}", st["welcome"]);
    assert_eq!(st["cursor"], "Default");
}

#[test]
fn the_agent_pills_stay_visible_on_the_hovered_card() {
    let e = env(None);
    let st = run_empty(&e, "settle");
    let card = rect(&st["welcome"]["agentCard"]);
    let painted = e.root.join("painted.json");
    let (x, y) = (card[0] + card[2] - 4.0, card[1] + 4.0);
    let st = run_empty(&e, &format!("settle\nmove {x} {y}\nsettle\ndump-painted {}", painted.display()));
    assert_eq!(st["welcome"]["hover"], "Agent", "{}", st["welcome"]);
    let p: Value = serde_json::from_str(&std::fs::read_to_string(&painted).unwrap()).unwrap();
    let items = p.as_array().cloned().or_else(|| p["items"].as_array().cloned()).unwrap();
    // the card itself carries the hover fill; the pills are the small rounded rects inside it
    let inside = |r: &[f64]| r[0] >= card[0] && r[1] >= card[1] && r[0] + r[2] <= card[0] + card[2] && r[1] + r[3] <= card[1] + card[3] && r[3] < card[3] * 0.5;
    let pills: Vec<String> = items.iter().filter(|i| i["kind"] == "rect").filter(|i| inside(&rect(&i["rect"]))).map(|i| i["fill"].as_str().unwrap().to_string()).collect();
    assert!(pills.len() >= 2, "the agent pills were not painted: {pills:?}");
    // WCAG contrast of two "#RRGGBBAA" fills
    let lum = |hex: &str| {
        let v: Vec<f64> = (0..3).map(|i| u8::from_str_radix(&hex[1 + 2 * i..3 + 2 * i], 16).unwrap() as f64 / 255.0).map(|c| if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }).collect();
        0.2126 * v[0] + 0.7152 * v[1] + 0.0722 * v[2]
    };
    for f in &pills {
        assert_ne!(f, LIST_HOVER, "a pill is painted in the hover colour of the card: {pills:?}");
        let (a, b) = (lum(f), lum(LIST_HOVER));
        let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
        assert!(ratio >= 1.07, "a pill stands only {ratio:.3} : 1 off the hovered card: {f}");
    }
}

// ---- a popup under the pointer: the highlight follows it, one frame per changed row, none inside a row ----

fn centre(r: &[f64]) -> (f64, f64) {
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

/// Runs `open` (which leaves a popup up), then each of `steps` (a `move` line) and returns the frames
/// (`redraws`) each step asked for. `args` are the window's arguments.
fn frames_per_step(e: &Env, args: &[&Path], open: &str, steps: &[String]) -> Vec<u64> {
    let mut script = format!("settle\n{open}\nsettle\n");
    let files: Vec<PathBuf> = (0..=steps.len()).map(|i| e.root.join(format!("step{i}.json"))).collect();
    script.push_str(&format!("dump-state {}\n", files[0].display()));
    for (i, s) in steps.iter().enumerate() {
        script.push_str(&format!("{s}\ndump-state {}\n", files[i + 1].display()));
    }
    let (code, out, _) = run_args(e, "1440x900", args, &script, None);
    assert_eq!(code, 0, "{out}");
    let r: Vec<u64> = files.iter().map(|f| serde_json::from_str::<Value>(&std::fs::read_to_string(f).unwrap()).unwrap()["redraws"].as_u64().unwrap()).collect();
    r.windows(2).map(|w| w[1] - w[0]).collect()
}

fn popup_rows(e: &Env, args: &[&Path], open: &str, ptr: &str) -> (Vec<Vec<f64>>, Value) {
    let (code, out, st) = run_args(e, "1440x900", args, &format!("settle\n{open}\nsettle"), None);
    assert_eq!(code, 0, "{out}");
    let rows = st.pointer(ptr).unwrap_or_else(|| panic!("no {ptr}: popup {} dropdown {}", st["popupMenu"], st["dropdown"])).as_array().unwrap().iter().map(|r| rect(if r["rect"].is_array() { &r["rect"] } else { r })).collect();
    (rows, st)
}

fn mv(p: (f64, f64)) -> String {
    format!("move {} {}", p.0, p.1)
}

#[test]
fn a_context_menu_highlight_follows_the_pointer_one_frame_per_changed_row() {
    let e = env(None);
    let open = "rclick 700 300";
    let file = e.ws.join("src/main.rs");
    let args: [&Path; 2] = [&e.ws, &file];
    let (rows, st) = popup_rows(&e, &args, open, "/popupMenu/rows");
    assert!(rows.len() >= 2, "{}", st["popupMenu"]);
    let (a, b) = (&rows[0], &rows[1]);
    let steps = vec![
        mv(centre(a)),                                // none -> row 0: one frame
        mv((a[0] + 8.0, a[1] + 3.0)),                  // inside row 0: none
        mv((a[0] + a[2] - 8.0, a[1] + a[3] - 3.0)),    // inside row 0: none
        mv(centre(b)),                                // row 0 -> row 1: one frame
        mv((b[0] + 9.0, b[1] + 4.0)),                  // inside row 1: none
        "move 700 800".to_string(),                    // off the menu, in the editor: none
        "move 720 810".to_string(),                    // still off it: none
    ];
    assert_eq!(frames_per_step(&e, &args, open, &steps), [1, 0, 0, 1, 0, 0, 0]);
}

#[test]
fn a_title_bar_menu_highlight_follows_the_pointer_and_another_title_switches_the_menu() {
    let e = env(None);
    let open = "click-at /titleBar/menus/0";
    let (rows, st) = popup_rows(&e, &[], open, "/popupMenu/rows");
    assert!(rows.len() >= 2, "{}", st["popupMenu"]);
    let titles: Vec<Vec<f64>> = st["titleBar"]["menus"].as_array().unwrap().iter().map(rect).collect();
    assert!(titles.len() >= 2, "{}", st["titleBar"]);
    let (a, b) = (&rows[0], &rows[1]);
    let steps = vec![
        mv(centre(a)),                    // one frame
        mv((a[0] + 8.0, a[1] + 3.0)),      // inside the row: none
        mv(centre(b)),                    // one frame
        mv((b[0] + 9.0, b[1] + 4.0)),      // inside: none
        mv(centre(&titles[1])),           // another title while a menu is open: the menu switches, one frame
        mv((titles[1][0] + 3.0, titles[1][1] + 3.0)), // still that title: none
        "move 5 700".to_string(),          // off the menu: none
    ];
    assert_eq!(frames_per_step(&e, &[], open, &steps), [1, 0, 1, 0, 1, 0, 0]);
}

#[test]
fn a_dropdown_highlight_follows_the_pointer_one_frame_per_changed_row() {
    let e = env(None);
    let open = "cmd workbench.action.chat.open\nsettle\ncmd workbench.action.chat.selectAgent\nwait-for 5000 /dropdown != null";
    let (rows, st) = popup_rows(&e, &[&e.ws], open, "/dropdown/rows");
    assert!(rows.len() >= 2, "{}", st["dropdown"]);
    let (a, b) = (&rows[0], &rows[1]);
    let steps = vec![
        mv(centre(a)),                 // enters row 0: one frame
        mv(centre(b)),                 // row 0 -> row 1: one frame
        mv((b[0] + 9.0, b[1] + 4.0)),   // inside row 1: none
        mv((b[0] + b[2] - 9.0, b[1] + b[3] - 4.0)), // inside row 1: none
        mv(centre(a)),                 // back to row 0: one frame
        "move 3 3".to_string(),         // off the dropdown: none
        "move 6 40".to_string(),        // still off it: none
    ];
    let f = frames_per_step(&e, &[&e.ws], open, &steps);
    assert_eq!(f, [1, 1, 0, 0, 1, 0, 0], "{f:?}");
}
