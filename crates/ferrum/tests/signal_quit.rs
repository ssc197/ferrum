//! SIGTERM / SIGINT / SIGHUP quit through the workbench: unsaved work is made durable in the
//! recovery journal (not dropped, not saved to the file) and comes back at the next start,
//! including what was typed since the last flush interval. Linux only.
#![cfg(target_os = "linux")]

mod common;

use serde_json::{Value, json};
use std::os::unix::process::CommandExt;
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

unsafe extern "C" {
    fn signal(sig: i32, handler: usize) -> usize;
}

/// The child starts with SIGHUP, SIGINT and SIGTERM at their defaults, whatever this test process
/// inherited (a gate run under `nohup` has SIGHUP ignored, and the child would keep ignoring it).
fn default_signals(c: &mut Command) {
    // SAFETY: only signal(2), async-signal-safe, between fork and exec.
    unsafe {
        c.pre_exec(|| {
            for sig in [1, 2, 15] {
                signal(sig, 0); // SIG_DFL
            }
            Ok(())
        });
    }
}

fn command(e: &Env, script: &std::path::Path, file: &str) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    c.arg("--no-render").arg("--script").arg(script).arg(file).env("FERRUM_CONFIG_DIR", &e.cfg).env_remove("FERRUM_STATE_DIR").env("HOME", e.root.join("home")).env("FERRUM_LOG", "warn");
    default_signals(&mut c);
    c
}

/// Start an instance that types `typed` into the file and then waits; returns it once it waits.
/// `ignore_hup`: it is started the way `nohup` does, with SIGHUP ignored.
fn start_typing(e: &Env, file: &str, typed: &str, ignore_hup: bool) -> std::process::Child {
    start_with(e, file, typed, ignore_hup, false)
}

/// As `start_typing`; `busy`: after it waits, its UI thread is stuck in a long loop that never looks
/// at a wake (`bench-paint`), so a signal's clean quit cannot run until the loop ends.
fn start_with(e: &Env, file: &str, typed: &str, ignore_hup: bool, busy: bool) -> std::process::Child {
    let marker = e.root.join("waiting.json");
    let _ = std::fs::remove_file(&marker);
    let sp = e.root.join("typing.txt");
    std::fs::write(&sp, format!("settle\ntype {typed}\ndump-state {}\n{}", marker.display(), if busy { "bench-paint 2000000000\n" } else { "wait 120000\n" })).unwrap();
    let mut c = if ignore_hup {
        // `trap '' HUP` sets SIG_IGN, which the exec'd program inherits
        let mut c = Command::new("sh");
        c.arg("-c").arg("trap '' HUP; exec \"$0\" \"$@\"").arg(env!("CARGO_BIN_EXE_ferrum")).arg("--no-render").arg("--script").arg(&sp).arg(file);
        c.env("FERRUM_CONFIG_DIR", &e.cfg).env_remove("FERRUM_STATE_DIR").env("HOME", e.root.join("home")).env("FERRUM_LOG", "warn");
        default_signals(&mut c);
        c
    } else {
        command(e, &sp, file)
    };
    let child = c.stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let t0 = Instant::now();
    while !marker.exists() {
        assert!(t0.elapsed() < Duration::from_secs(60), "the instance never reached its wait");
        std::thread::sleep(Duration::from_millis(50));
    }
    child
}

fn send(child: &std::process::Child, sig: &str) {
    let status = Command::new("kill").args([&format!("-{sig}"), &child.id().to_string()]).status().unwrap();
    assert!(status.success());
}

/// Wait for the exit: (exit code, seconds), or `None` when it is still running after `secs`.
fn wait_exit(child: &mut std::process::Child, secs: u64) -> Option<(Option<i32>, f64)> {
    let t1 = Instant::now();
    loop {
        if let Some(st) = child.try_wait().unwrap() {
            return Some((st.code(), t1.elapsed().as_secs_f64()));
        }
        if t1.elapsed() > Duration::from_secs(secs) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Returns (exit code, seconds from the signal to the exit).
fn typed_then_signalled(e: &Env, file: &str, typed: &str, sig: &str) -> (Option<i32>, f64) {
    let mut child = start_typing(e, file, typed, false);
    send(&child, sig);
    match wait_exit(&mut child, 20) {
        Some(r) => r,
        None => {
            let _ = child.kill();
            panic!("{sig} did not end the instance within 20 s");
        }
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

/// A program started with SIGHUP ignored (`nohup`) keeps ignoring it; SIGTERM still quits it.
#[test]
fn an_ignored_sighup_stays_ignored_and_sigterm_still_quits_cleanly() {
    let e = env();
    let file = e.ws.join("a.txt");
    std::fs::write(&file, "hello\n").unwrap();
    let mut child = start_typing(&e, file.to_str().unwrap(), "KEPT", true);
    send(&child, "HUP");
    assert!(wait_exit(&mut child, 3).is_none(), "SIGHUP was ignored at start: the instance must still be running");
    send(&child, "TERM");
    let (code, _) = wait_exit(&mut child, 20).unwrap_or_else(|| {
        let _ = child.kill();
        panic!("SIGTERM did not end the instance")
    });
    assert_eq!(code, Some(0));
    let d = restored_text(&e, file.to_str().unwrap());
    assert_eq!(d["active"]["text"], "KEPThello\n");
}

/// Systemd and logind send SIGTERM and at once SIGHUP: the second signal must not cut the quit
/// short (the flush is the point).
#[test]
fn sigterm_followed_at_once_by_sighup_or_sigint_still_flushes() {
    for second in ["HUP", "INT"] {
        let e = env();
        let file = e.ws.join("a.txt");
        std::fs::write(&file, "hello\n").unwrap();
        let mut child = start_typing(&e, file.to_str().unwrap(), "KEPT", false);
        send(&child, "TERM");
        send(&child, second);
        let (code, _) = wait_exit(&mut child, 20).unwrap_or_else(|| {
            let _ = child.kill();
            panic!("TERM + {second}: no exit")
        });
        assert_eq!(code, Some(0), "TERM then {second}: a clean quit");
        let d = restored_text(&e, file.to_str().unwrap());
        assert_eq!(d["active"]["text"], "KEPThello\n", "TERM then {second}: the typing was flushed");
    }
}

/// Two SIGINTs (Ctrl-C twice) end it at once. The UI thread is stuck (it cannot act on a wake), so the
/// first SIGINT's clean quit does not happen; the second ends the process with `_exit(128 + SIGINT)`.
/// (Without the escalation the instance would stay until the loop ends, which is hours.)
#[test]
fn two_sigints_end_it_promptly() {
    let e = env();
    let file = e.ws.join("a.txt");
    std::fs::write(&file, "hello\n").unwrap();
    let mut child = start_with(&e, file.to_str().unwrap(), "KEPT", false, true);
    send(&child, "INT");
    // the first is taken (the handler ran) and nothing ends the instance
    assert!(wait_exit(&mut child, 1).is_none(), "one SIGINT must not end a stuck instance");
    send(&child, "INT");
    let r = wait_exit(&mut child, 5);
    if r.is_none() {
        let _ = child.kill();
    }
    let (code, _) = r.expect("the second SIGINT did not end the instance at once");
    assert_eq!(code, Some(128 + 2), "ended by _exit(128 + SIGINT), not by a quit");
}
