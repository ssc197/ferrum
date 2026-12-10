//! The Forge visual identity: the default theme, the
//! "Ferrum" alias, the bundled fonts' line height and `ferrum.density`, on the real `ferrum`
//! binary in scripted headless mode.
//!
//! `FERRUM_SHOTS=<dir> cargo test -p ferrum --test forge_theme -- --ignored screenshots`
//! writes the editor in each built-in theme for review.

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

const SAMPLE: &str = r#"// Forge: a sample for the theme screenshots.
use std::collections::HashMap;

/// Counts the words of `text`.
pub fn count_words(text: &str) -> HashMap<&str, usize> {
    let mut counts = HashMap::new();
    for word in text.split_whitespace() {
        *counts.entry(word).or_insert(0) += 1;
    }
    counts
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode { Fast, Careful }

fn main() {
    let n = 42u32;
    let s = "hello forge";
    if n > 3 && s.len() != 0 {
        println!("{} {:?}", count_words(s).len(), Mode::Fast);
    }
}
"#;

fn env(settings: Option<Value>) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("proj");
    let cfg = root.join("cfg");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(ws.join("src/main.rs"), SAMPLE).unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, true).unwrap();
    if let Some(s) = settings {
        std::fs::write(cfg.join("settings.json"), s.to_string()).unwrap();
    }
    Env { _dir: dir, root, ws, cfg }
}

/// Runs `script` with `src/main.rs` open and returns the final dump-state.
fn run(e: &Env, script: &str, shot: Option<&Path>) -> Value {
    let sp = e.root.join("script.txt");
    let state = e.root.join("state.json");
    std::fs::write(&sp, format!("{script}\ndump-state {}\n", state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    match shot {
        Some(p) => cmd.arg("--screenshot").arg(p),
        None => cmd.arg("--no-render"),
    };
    cmd.arg("--size").arg("1280x800").arg("--script").arg(&sp).arg(&e.ws).arg(e.ws.join("src/main.rs"));
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("HOME", e.root.join("home"))
        .env("FERRUM_LOG", "warn");
    let out = common::output(&mut cmd);
    assert!(out.status.success(), "ferrum failed: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_str(&std::fs::read_to_string(&state).expect("state written")).expect("state json")
}

#[test]
fn forge_theme_default() {
    // No settings at all: Forge, the bundled code font at 13.5 / 22, comfortable density.
    let e = env(None);
    let st = run(&e, "settle", None);
    assert_eq!(st["theme"], "Ferrum Forge", "{}", st["theme"]);
    assert_eq!(st["active"]["display"]["lineH"], 22.0, "{}", st["active"]["display"]);
    assert_eq!(st["editorFontSize"], 13.5);
    assert_eq!(st["layout"]["density"], "comfortable");
    assert_eq!(st["layout"]["rowH"], 26.0);
    assert_eq!(st["layout"]["tabH"], 32.0);
}

#[test]
fn ferrum_means_forge_and_oxide_is_one_pick_away() {
    // A settings file from before Forge says "Ferrum": that is Forge now.
    let e = env(Some(json!({ "workbench.colorTheme": "Ferrum" })));
    let st = run(&e, "settle", None);
    assert_eq!(st["theme"], "Ferrum Forge");
    // Picking "Ferrum Oxide" in the theme picker persists it.
    let st = run(&e, "settle\ncmd workbench.action.selectTheme\nsettle\ntype Ferrum Oxide\nsettle\nkey enter\nsettle", None);
    assert_eq!(st["theme"], "Ferrum Oxide");
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    assert_eq!(saved["workbench.colorTheme"], "Ferrum Oxide");
    // And it is what the next start shows.
    let st = run(&e, "settle", None);
    assert_eq!(st["theme"], "Ferrum Oxide");
}

#[test]
fn line_height_and_density_settings() {
    let e = env(Some(json!({ "editor.lineHeight": 30, "ferrum.density": "compact" })));
    let st = run(&e, "settle", None);
    assert_eq!(st["active"]["display"]["lineH"], 30.0);
    assert_eq!(st["layout"]["density"], "compact");
    assert_eq!(st["layout"]["rowH"], 22.0);
    assert_eq!(st["layout"]["tabH"], 28.0);
    let e = env(Some(json!({ "editor.lineHeight": 0, "editor.fontSize": 14, "ferrum.density": "spacious" })));
    let st = run(&e, "settle", None);
    let lh = st["active"]["display"]["lineH"].as_f64().unwrap();
    assert!((19.0..=21.0).contains(&lh), "automatic line height for 14 px: {lh}");
    assert_eq!(st["editorFontSize"], 14.0);
    assert_eq!(st["layout"]["rowH"], 30.0);
}

/// Evidence for review: the editor in each built-in theme.

#[test]
#[ignore]
fn screenshots() {
    let dir = PathBuf::from(std::env::var("FERRUM_SHOTS").expect("FERRUM_SHOTS"));
    std::fs::create_dir_all(&dir).unwrap();
    for (theme, file) in [
        ("Ferrum Forge", "forge"),
        ("Ferrum Light", "light"),
        ("Ferrum Oxide", "oxide"),
        ("Ferrum Dark", "dark"),
    ] {
        let e = env(Some(json!({ "workbench.colorTheme": theme })));
        let st = run(&e, "settle\nkey ctrl+g\ntype 9\nkey enter\nsettle\nkey shift+down\nkey shift+down\nsettle", Some(&dir.join(format!("editor-{file}.png"))));
        assert_eq!(st["theme"], theme);
    }
}
