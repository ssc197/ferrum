//! Windowed smoke test: drives a REAL window (needs a display, so it is `#[ignore]`d):
//! `cargo test -p ferrum --test windowed -- --ignored`. It types, opens a popup, resizes and
//! maximises, and after each step asserts that the buffer the software presenter presented
//! equals a from-scratch render of the same scene (`assert-presented`).

mod common;

use std::process::Command;

#[test]
#[ignore = "opens a window on the desktop (WAYLAND_DISPLAY / DISPLAY)"]
fn real_window_presents_exactly_what_was_painted() {
    assert!(
        std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some(),
        "no display available"
    );
    let dir = tempfile::tempdir().unwrap();
    let (ws, cfg) = (dir.path().join("ws"), dir.path().join("cfg"));
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(ws.join("a.rs"), "fn main() {\n    println!(\"hi\");\n}\n").unwrap();
    let key = ferrum_platform::paths::canonicalize(&ws).unwrap().to_string_lossy().into_owned();
    std::fs::write(cfg.join("workspace-trust.json"), serde_json::json!({ "trusted": [], "untrusted": [key] }).to_string()).unwrap();
    let state = dir.path().join("state.json");
    let script = dir.path().join("s.txt");
    std::fs::write(
        &script,
        format!(
            "settle\nassert-presented\nclick 700 200\ntype hello\nassert-text hello\nassert-presented\n\
             cmd workbench.action.quickOpen\ntype a\nsettle\nassert-state /quickInput/mode \"files\"\nassert-presented\nkey escape\n\
             resize 900 600\nwait 300\nassert-presented\nmaximize\nwait 400\nassert-presented\nrestore\nwait 400\nassert-presented\n\
             dump-state {}\n",
            state.display()
        ),
    )
    .unwrap();
    let out = common::output(Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .args(["--script"])
        .arg(&script)
        .arg("--windowed")
        .arg(&ws)
        .arg(ws.join("a.rs"))
        .env("FERRUM_CONFIG_DIR", &cfg).env("FERRUM_STATE_DIR", std::path::Path::new(&cfg).join("state"))
        .env("FERRUM_RENDERER", "software")
        .env("FERRUM_LOG", "warn")
        );
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let st: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap();
    assert!(st["redraws"].as_u64().unwrap_or(0) > 3, "real frames were painted");
}
