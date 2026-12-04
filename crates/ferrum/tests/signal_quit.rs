//! SIGTERM / SIGINT / SIGHUP quit through the workbench: unsaved work is made durable in the
//! recovery journal (not dropped, not saved to the file) and comes back at the next start,
//! including what was typed since the last flush interval. Linux only.
#![cfg(target_os = "linux")]

mod common;

use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
}

fn env() -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let (ws, cfg) = (root.join("ws"), root.join("cfg"));
    for d in [&ws, &cfg] {
        std::fs::create_dir_all(d).unwrap();
    }
    // a flush interval far longer than the test: only the signal's own flush can make typing durable
    std::fs::write(cfg.join("settings.json"), json!({"ferrum.journal.flushIntervalMs": 600000}).to_string()).unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, false).unwrap();
    Env { _dir: dir, root, ws, cfg }
}

fn command(e: &Env, script: &std::path::Path, file: &str) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    c.arg("--no-render").arg("--script").arg(script).arg(file).env("FERRUM_CONFIG_DIR", &e.cfg).env_remove("FERRUM_STATE_DIR").env("HOME", e.root.join("home")).env("FERRUM_LOG", "warn");
    c
}

/// Start an instance that types `typed` into the file and then waits; send it `sig` once it waits.
/// Returns (exit code, seconds from the signal to the exit).
fn typed_then_signalled(e: &Env, file: &str, typed: &str, sig: &str) -> (Option<i32>, f64) {
    let marker = e.root.join("waiting.json");
    let _ = std::fs::remove_file(&marker);
    let sp = e.root.join("typing.txt");
    std::fs::write(&sp, format!("settle\ntype {typed}\ndump-state {}\nwait 120000\n", marker.display())).unwrap();
    let mut child = command(e, &sp, file).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let t0 = Instant::now();
    while !marker.exists() {
        assert!(t0.elapsed() < Duration::from_secs(60), "the instance never reached its wait");
        std::thread::sleep(Duration::from_millis(50));
    }
    let status = Command::new("kill").args([&format!("-{sig}"), &child.id().to_string()]).status().unwrap();
    assert!(status.success());
    let t1 = Instant::now();
    loop {
        if let Some(st) = child.try_wait().unwrap() {
            return (st.code(), t1.elapsed().as_secs_f64());
        }
        if t1.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            panic!("{sig} did not end the instance within 20 s");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn restored_text(e: &Env, file: &str) -> Value {
    let state = e.root.join("restored.json");
    let sp = e.root.join("restore.txt");
    std::fs::write(&sp, format!("settle\nwait-for 10000 /journal/restored >= 1\nsettle\ndump-state {}\n", state.display())).unwrap();
    let out = common::output(&mut command(e, &sp, file));
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap()
}

#[test]
fn sigterm_keeps_unsaved_typing_that_no_flush_interval_had_saved() {
    for sig in ["TERM", "HUP", "INT"] {
        let e = env();
        let file = e.ws.join("a.txt");
        std::fs::write(&file, "hello\n").unwrap();
        let (code, secs) = typed_then_signalled(&e, file.to_str().unwrap(), "KEPT", sig);
        assert_eq!(code, Some(0), "{sig}: a clean quit, not death by the signal");
        assert!(secs < 10.0, "{sig}: quit took {secs} s");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "hello\n", "{sig}: the file itself is untouched");
        let d = restored_text(&e, file.to_str().unwrap());
        assert_eq!(d["active"]["text"], "KEPThello\n", "{sig}: the typing came back");
        assert_eq!(d["active"]["dirty"], true, "{sig}");
    }
}
