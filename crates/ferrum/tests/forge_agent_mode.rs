//! Agent Mode in Forge style: the rects of the title bar,
//! the navigation and the centre, and the flat fills of the nav, its New chat row and the
//! frame gaps, on the real `ferrum` binary rendering offscreen (`--screenshot`).
//!
//! `FERRUM_SHOTS=<dir> cargo test -p ferrum --test forge_agent_mode -- --ignored screenshots`
//! writes the screenshots.
#![cfg(target_os = "linux")]

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};
use std::path::Path;
use std::time::SystemTime;

/// A few chats of two folders in the index (the nav has something to list).
fn index(e: &Env) {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_millis() as i64;
    let ws = p(&e.ws);
    let other = p(&e.root.join("api-server"));
    let rows = [
        (&ws, "claude-code", "Fix the flaky parser test", 60, true),
        (&ws, "claude-code", "Explain the render loop", 3_600, false),
        (&ws, "codex", "Add a --json flag to the CLI", 7_200, false),
        (&other, "claude-code", "Rate limiter for the login route", 90_000, false),
        (&other, "codex", "Migrate the config loader", 200_000, false),
        (&"WSL: Ubuntu:/home/u/infra".to_string(), "claude-code", "Terraform plan for staging", 400_000, false),
    ];
    let entries: Vec<Value> = rows
        .iter()
        .enumerate()
        .map(|(i, (f, a, t, age, pin))| json!({"folder": f, "agent": a, "id": format!("{i:08}-1111-4111-8111-111111111111"), "title": t, "created": now - age * 1000, "updated": now - age * 1000, "pinned": pin}))
        .collect();
    std::fs::create_dir_all(e.root.join("state")).unwrap();
    std::fs::write(e.root.join("state/chat-history.json"), json!({"version": 1, "entries": entries}).to_string()).unwrap();
}

fn run_render(e: &Env, script: &str, shot: &Path, size: &str) -> (i32, String) {
    let sp = e.root.join("script.txt");
    std::fs::write(&sp, script).unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--size").arg(size).arg("--screenshot").arg(shot).arg("--script").arg(&sp).arg("--agent").arg(&e.ws);
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_SCRATCH_DIR", e.root.join("scratch"))
        .env("FERRUM_LOG", "warn")
        .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()));
    let o = agent_env::common::output(&mut cmd);
    (o.status.code().unwrap_or(-1), format!("{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

#[test]
fn nav_and_centre_rects_and_flat_fills() {
    let e = env(true, "claude", json!([]));
    index(&e);
    // nav (8, 38, 280, H - 46); New chat row at (16, 46, 264, 36) in ferrum.surface.active;
    // the nav in sideBar.background; the 8 px gap between nav and centre in the frame colour
    let s = format!(
        "settle\nwait 200\nsettle\n{}assert-pixel 180 48 #221D18\nassert-pixel 14 880 #171411\nassert-pixel 292 400 #0F0D0B\nassert-pixel 4 400 #0F0D0B\n",
        dump(&e, "a.json")
    );
    let (code, out) = run_render(&e, &s, &e.root.join("unused.png"), "1440x900");
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["mode"], "agent");
    assert_eq!(a["layout"]["nav"], json!([8.0, 38.0, 280.0, 854.0]), "{}", a["layout"]);
    assert_eq!(a["layout"]["centre"], json!([296.0, 38.0, 1136.0, 854.0]), "{}", a["layout"]);
    let n = &a["agentMode"]["nav"];
    assert_eq!(n["newChat"], json!([16.0, 46.0, 264.0, 36.0]), "{n}");
    assert_eq!(n["search"], json!([16.0, 88.0, 264.0, 32.0]), "6 px below New chat: {n}");
    assert_eq!(n["projects"], json!([16.0, 128.0, 264.0, 32.0]), "8 px below the search: {n}");
    assert_eq!(n["customize"], json!([16.0, 160.0, 264.0, 32.0]), "{n}");
    assert_eq!(n["groupControl"]["rect"][1], 204.0, "12 px below the rows: {n}");
    assert_eq!(n["groupControl"]["rect"][3], 28.0);
    let settings = n["settings"].as_array().unwrap();
    assert_eq!(settings[1].as_f64().unwrap() + settings[3].as_f64().unwrap(), 892.0 - 8.0, "Settings is pinned to the bottom: {n}");
    let first = &n["sections"][0];
    assert_eq!(first["title"], "Pinned");
    assert_eq!(first["rows"][0]["rect"][3], 30.0, "a chat row is 30 high");
}

#[test]
#[ignore]
fn screenshots() {
    let dir = std::path::PathBuf::from(std::env::var("FERRUM_SHOTS").unwrap_or_else(|_| "/tmp/ferrum-forge-agent-mode".into()));
    std::fs::create_dir_all(&dir).unwrap();
    let shot = |n: &str| format!("shot {}\n", dir.join(format!("{n}.png")).display());
    let e = env(true, "claude", json!([]));
    index(&e);
    let s = format!(
        "settle\nwait 300\nsettle\n{}cmd ferrum.agentMode.groupBy {{\"by\": \"project\"}}\nsettle\n{}cmd ferrum.agentMode.search\ntype parser\nsettle\n{}",
        shot("agent-mode-nav-by-day"),
        shot("agent-mode-nav-by-project"),
        shot("agent-mode-nav-search")
    );
    let (code, out) = run_render(&e, &s, &dir.join("unused.png"), "1440x900");
    assert_eq!(code, 0, "{out}");
}
