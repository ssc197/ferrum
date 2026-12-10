//! End-to-end scenarios, written inverted (the real `ferrum` binary in scripted
//! headless mode, private state folders unless a test says otherwise): each `defect_*`
//! scenario now asserts the fixed behaviour.

#![cfg(unix)]

mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

const CRASH: i32 = ferrum::journal::faults::CRASH_EXIT;
const FLUSH: &str = "cmd workbench.test.journalFlush";

struct Env {
    _t: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
}

fn env(settings: Value) -> Env {
    let t = tempfile::tempdir().unwrap();
    let root = ferrum_platform::paths::canonicalize(t.path()).unwrap();
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(cfg.join("settings.json"), settings.to_string()).unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, false).unwrap();
    Env { _t: t, root, ws, cfg }
}

impl Env {
    fn journals(&self) -> PathBuf {
        self.cfg.join("state").join("journals")
    }
    fn journal_files(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(rd) = std::fs::read_dir(self.journals()) {
            for d in rd.flatten() {
                if let Ok(fs) = std::fs::read_dir(d.path()) {
                    out.extend(fs.flatten().map(|f| f.path()));
                }
            }
        }
        out.sort();
        out
    }
    fn journals_contain(&self, needle: &str) -> bool {
        self.journal_files().iter().any(|p| std::fs::read(p).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes())))
    }
}

static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Run the binary (`script`: a `--script` file, DUMP replaced by a dump-state step).
/// `private`: FERRUM_CONFIG_DIR = the env's config (else the caller's `extra` decide).
fn run_full(e: &Env, script: Option<&str>, args: &[&str], private: bool, extra: &[(&str, &str)]) -> (i32, String, Value) {
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dump = e.root.join(format!("dump-{n}.json"));
    let mut c = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    c.arg("--no-render");
    if let Some(s) = script {
        let sp = e.root.join(format!("script-{n}.txt"));
        std::fs::write(&sp, s.replace("DUMP", &format!("dump-state {}", dump.display()))).unwrap();
        c.arg("--script").arg(&sp);
    }
    c.args(args).env_remove("FERRUM_STATE_DIR").env_remove("FERRUM_CONFIG_DIR").env("FERRUM_LOG", "warn");
    if private {
        c.env("FERRUM_CONFIG_DIR", &e.cfg);
    }
    for (k, v) in extra {
        c.env(k, v);
    }
    let out = common::output(&mut c);
    let d = serde_json::from_str(&std::fs::read_to_string(&dump).unwrap_or_default()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stderr).into_owned(), d)
}

fn run(e: &Env, script: &str, args: &[&str]) -> (i32, String, Value) {
    run_full(e, Some(script), args, true, &[])
}

fn toasts(d: &Value) -> Vec<String> {
    d["toasts"].as_array().map(|a| a.iter().filter_map(|t| t["message"].as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn doc<'a>(d: &'a Value, suffix: &str) -> Option<&'a Value> {
    d["docs"].as_array()?.iter().find(|x| x["path"].as_str().is_some_and(|p| p.ends_with(suffix)))
}

fn doc_text(d: &Value, suffix: &str) -> Option<String> {
    doc(d, suffix)?["text"].as_str().map(str::to_string)
}

fn crash_with_work(e: &Env, file: &Path, work: &str) {
    let fs = file.to_string_lossy().into_owned();
    let (code, err, _) = run(e, &format!("settle\ntype {work}\n{FLUSH}\nsettle\ncrash\n"), &[&fs]);
    assert_eq!(code, CRASH, "{err}");
    assert!(e.journals_contain(work), "the work is journaled");
}

/// Is `work` offered (restored in place) when `file` is opened in a private run?
fn offered(e: &Env, file: &Path, work: &str) -> (bool, Vec<String>) {
    let fs = file.to_string_lossy().into_owned();
    let (_, _, d) = run(e, "settle\nwait-for 10000 /journal/scanDone == true\nwait 1500\nsettle\nDUMP\ncrash\n", &[&fs]);
    let t = doc_text(&d, file.file_name().unwrap().to_str().unwrap()).unwrap_or_default();
    (t.contains(work), toasts(&d))
}

// ----------------------------------------------------------------

///  After a
/// crash, `ferrum --no-render FILE` / `--screenshot out.png FILE` with a PRIVATE state
/// folder: it may restore (adopt) the leftover, but its end never deletes adopted work.
#[test]
fn headless_run_never_deletes_adopted_recovery_data() {
    for mode in ["no-render", "screenshot"] {
        let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
        let f = e.ws.join("a.txt");
        std::fs::write(&f, "base\n").unwrap();
        crash_with_work(&e, &f, "PRECIOUS_UNSAVED_WORK");
        let fs = f.to_string_lossy().into_owned();
        let shot = e.root.join("s.png");
        let shot_s = shot.to_string_lossy().into_owned();
        let args: Vec<&str> = if mode == "screenshot" { vec!["--screenshot", &shot_s, &fs] } else { vec![&fs] };
        let (_, err, _) = run_full(&e, None, &args, true, &[]);
        assert!(e.journals_contain("PRECIOUS_UNSAVED_WORK"), "{mode}: the recovery data survives a headless run: {err}");
        let (again, t) = offered(&e, &f, "PRECIOUS_UNSAVED_WORK");
        assert!(again, "{mode}: offered on the next start: {t:?}");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "base\n");
    }
}

/// The REAL state folder (no FERRUM_STATE_DIR / FERRUM_CONFIG_DIR: XDG dirs of a fake home):
/// a non-interactive run never scans, adopts, restores or deletes: its journal is off for the
/// whole run and it says so on stderr; the leftover is offered by the next interactive-like
/// (private) run on that folder.
#[test]
fn unattended_runs_with_the_real_state_dir_leave_recovery_data_alone() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let home = e.root.join("home");
    let state_home = home.join(".local").join("state");
    let real_state = state_home.join("ferrum");
    std::fs::create_dir_all(home.join(".config")).unwrap();
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let rs = real_state.to_string_lossy().into_owned();
    // Make a leftover in what will be the real state folder (a private run naming it).
    let (code, err, _) = run_full(&e, Some(&format!("settle\ntype REAL_STATE_WORK\n{FLUSH}\nsettle\ncrash\n")), &[&fs], true, &[("FERRUM_STATE_DIR", &rs)]);
    assert_eq!(code, CRASH, "{err}");
    let files = |d: &Path| -> Vec<(PathBuf, Vec<u8>)> {
        let mut v = Vec::new();
        for x in std::fs::read_dir(d.join("journals")).into_iter().flatten().flatten() {
            for f in std::fs::read_dir(x.path()).into_iter().flatten().flatten() {
                v.push((f.path(), std::fs::read(f.path()).unwrap_or_default()));
            }
        }
        v.sort();
        v
    };
    let before = files(&real_state);
    assert_eq!(before.len(), 1);
    let config_home = home.join(".config");
    let fake = [("HOME", home.to_str().unwrap()), ("XDG_STATE_HOME", state_home.to_str().unwrap()), ("XDG_CONFIG_HOME", config_home.to_str().unwrap())];
    let shot = e.root.join("s.png");
    let shot_s = shot.to_string_lossy().into_owned();
    let script = format!("settle\nwait 1500\nsettle\ntype MORE\n{FLUSH}\nsettle\nDUMP\n");
    for (what, script, args) in [
        ("--no-render FILE", None, vec![fs.as_str()]),
        ("--screenshot", None, vec!["--screenshot", shot_s.as_str(), fs.as_str()]),
        ("--script", Some(script.as_str()), vec![fs.as_str()]),
    ] {
        let (_, err, d) = run_full(&e, script, &args, false, &fake);
        assert!(err.contains(ferrum::journal::UNATTENDED_OFF_MESSAGE), "{what}: said on stderr: {err}");
        assert_eq!(files(&real_state), before, "{what}: the real state folder is untouched");
        if script.is_some() {
            assert_eq!(d["journal"]["enabled"], json!(false), "{what}: {}", d["journal"]);
            assert_eq!(doc_text(&d, "a.txt").as_deref(), Some("MOREbase\n"), "{what}: nothing restored");
            assert_eq!(d["journal"]["restored"], json!([]));
        }
    }
    let (code, _, d) = run_full(&e, Some("settle\nwait-for 10000 /journal/restored >= 1\nsettle\nDUMP\ncrash\n"), &[&fs], true, &[("FERRUM_STATE_DIR", &rs)]);
    assert_eq!(code, CRASH);
    assert_eq!(doc_text(&d, "a.txt").as_deref(), Some("REAL_STATE_WORKbase\n"), "still offered: {:?}", toasts(&d));
}

/// A setting turning the journal off (here: the settings file changes while running) stops
/// writing and deletes NOTHING: the journal written so far stays and is offered after a crash.
#[test]
fn disabling_the_journal_by_a_setting_deletes_nothing() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let off = json!({"ferrum.journal.flushIntervalMs": 100, "ferrum.journal.enabled": false}).to_string();
    let sp = e.cfg.join("settings.json");
    let s = format!(
        "settle\ntype BEFORE_OFF_\n{FLUSH}\nsettle\nwrite-file {} {off}\nwait-for 10000 /journal/protectionOff != []\nsettle\ntype AFTER_OFF_\n{FLUSH}\nsettle\nDUMP\ncrash\n",
        sp.display()
    );
    let (code, err, d) = run(&e, &s, &[&fs]);
    assert_eq!(code, CRASH, "{err}");
    assert_eq!(d["status"].as_array().map(|s| s.contains(&json!("Recovery off"))), Some(false), "the user's own setting: no warning");
    assert!(e.journals_contain("BEFORE_OFF_"), "the journal written before the setting changed stays");
    assert!(!e.journals_contain("AFTER_OFF_"), "nothing is written after it");
    std::fs::write(&sp, json!({"ferrum.journal.flushIntervalMs": 100}).to_string()).unwrap();
    let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/restored >= 1\nsettle\nDUMP\ncrash\n", &[&fs]);
    assert_eq!(doc_text(&d, "a.txt").as_deref(), Some("BEFORE_OFF_base\n"), "{:?}", toasts(&d));
}

/// "Don't Save" pressed in the close prompt is the proof that lets a dirty document's journal
/// go (the focus moved to it, then Enter).
#[test]
fn dont_save_press_deletes_the_journal() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let (_, err, d) = run(&e, &format!("settle\ntype DISCARD_ME\n{FLUSH}\nsettle\nkey ctrl+w\nsettle\nDUMP\nadvance 500\nkey right\nkey enter\nsettle\nwait 500\nsettle\ncrash\n"), &[&fs]);
    assert!(d["modal"]["buttons"].to_string().contains("Don't Save"), "{} {err}", d["modal"]);
    assert!(!e.journals_contain("DISCARD_ME"), "Don't Save deletes it: {:?}", e.journal_files());
}

// ----------------------------------------------------------------

/// Under `ulimit -f` the journal's write fails with EFBIG (told), it never kills the editor.
#[test]
fn file_size_limit_is_a_write_error_not_a_kill() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("a.txt");
    // Larger than the limit: the journal's base snapshot alone exceeds it.
    std::fs::write(&f, "x".repeat(400 << 10)).unwrap();
    let fs = f.to_string_lossy().into_owned();
    let sp = e.root.join("ulimit-script.txt");
    std::fs::write(&sp, format!("settle\ntype abc\n{FLUSH}\nsettle\nwait 300\nsettle\ncrash\n")).unwrap();
    let mut c = Command::new("sh");
    c.arg("-c").arg("ulimit -f 256; exec \"$0\" \"$@\"").arg(env!("CARGO_BIN_EXE_ferrum")).arg("--no-render").arg("--script").arg(&sp).arg(&fs);
    c.env_remove("FERRUM_STATE_DIR").env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_LOG", "warn");
    let out = common::output(&mut c);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(CRASH), "the editor survived the file-size limit (no SIGXFSZ, exit 153): {err}");
    assert!(err.contains("Crash recovery is not available for 'a.txt'"), "told: {err}");
}

// ----------------------------------------------------------------

/// (`defect_renamed_parent_work_is_kept_but_unreachable`) The project folder is renamed after a crash: the old file is UNREACHABLE (its folder
/// is missing — not mounted looks the same), which says nothing about where the file is, so
/// its work is never applied to an identical file elsewhere. It is kept, the user is told,
/// and "Open Recovered Copy" opens it from the journal (nothing written).
#[test]
fn renamed_parent_work_is_kept_and_offered_as_a_copy_never_applied_elsewhere() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    crash_with_work(&e, &f, "WORK_BEFORE_RENAME");
    let ws2 = e.root.join("ws-renamed");
    std::fs::rename(&e.ws, &ws2).unwrap();
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &ws2, false).unwrap();
    let f2 = ws2.join("a.txt");
    let fs2 = f2.to_string_lossy().into_owned();
    let (_, err, d) = run(&e, "settle\nwait-for 10000 /journal/scanDone == true\nwait-for 10000 /journal/restored >= 1\nsettle\nwait 1000\nsettle\nDUMP\nclick-toast Open Recovered Copy\nsettle\nwait 800\nsettle\nDUMP\ncrash\n", &[&fs2]);
    let t = doc(&d, "ws-renamed/a.txt").and_then(|x| x["text"].as_str()).unwrap_or("").to_string();
    assert_eq!(t, "base\n", "never applied elsewhere: {:?} {err}", toasts(&d));
    assert!(!toasts(&d).iter().any(|m| m.contains("same contents")), "{:?}", toasts(&d));
    let copy = d["docs"].as_array().into_iter().flatten().any(|x| x["path"].is_null() && x["text"].as_str().is_some_and(|t| t.contains("WORK_BEFORE_RENAME")));
    assert!(copy, "the work opens as a copy: {}", d["docs"]);
    assert_eq!(std::fs::read_to_string(&f2).unwrap(), "base\n", "nothing written");
}

/// "Check for Recoverable Files" lists a leftover whose old path is open in a tab, and an
/// unreachable one offers "Open Recovered Copy" (its journal holds the text).
#[test]
fn unreachable_leftovers_are_listed_and_can_be_opened_as_a_copy() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    crash_with_work(&e, &f, "UNREACHABLE_WORK");
    let away = e.root.join("away");
    std::fs::rename(&e.ws, &away).unwrap();
    let (_, err, d) = run(
        &e,
        "settle\nwait-for 10000 /journal/restored >= 1\nsettle\ncmd ferrum.journal.checkRecoverable\nsettle\nwait-for 10000 /journal/scanDone == true\nwait-for 10000 /journal/leftovers >= 1\nDUMP\ncmd workbench.test.leftover {\"index\": 0, \"action\": \"copy\"}\nsettle\nwait 1000\nsettle\nDUMP\ncrash\n",
        &[],
    );
    assert!(toasts(&d).iter().any(|t| t.contains("cannot be reached")), "{:?} {err}", toasts(&d));
    assert!(d["docs"].as_array().unwrap().iter().any(|x| x["text"].as_str().is_some_and(|t| t.contains("UNREACHABLE_WORK"))), "the copy holds the work: {}", d["docs"]);
    let s = ferrum::journal::LeftoverStatus::Unreachable("x".into());
    assert!(s.can_copy(), "Open Recovered Copy is offered for an unreachable file");
}

// ----------------------------------------------------------------

fn status_has_recovery_off(d: &Value) -> bool {
    d["status"].as_array().is_some_and(|s| s.contains(&json!("Recovery off")))
}

/// inverted) Write failure, Retry whose new segment cannot be started: still "Recovery off",
/// listed as unprotected, told again; a later Retry that works restores protection.
#[test]
fn failed_retry_stays_recovery_off_and_says_so() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let d0 = e.root.join("first.json");
    let s = format!(
        "settle\ntype FIRST_\n{FLUSH}\ncmd workbench.test.crashAt {{\"point\": \"journal.writeError\"}}\ntype SECOND_\n{FLUSH}\nsettle\nwait 300\nsettle\ndump-state {}\ncmd workbench.test.crashAt {{\"point\": \"journal.startError\"}}\ncmd ferrum.journal.retry\nsettle\ntype AFTER_RETRY_\n{FLUSH}\nsettle\nwait 300\nsettle\ncmd workbench.test.crashAt {{}}\ntype MORE_\n{FLUSH}\nsettle\nwait 300\nsettle\nDUMP\ncmd ferrum.journal.retry\nsettle\nwait-for 5000 /journal/protectionOff == []\ntype PROTECTED_AGAIN_\n{FLUSH}\nsettle\ncrash\n",
        d0.display()
    );
    let (code, err, d) = run(&e, &s, &[&fs]);
    assert_eq!(code, CRASH, "{err}");
    let first: Value = serde_json::from_str(&std::fs::read_to_string(&d0).unwrap_or_default()).unwrap_or(Value::Null);
    assert!(first["journal"]["protectionOff"].as_array().is_some_and(|a| !a.is_empty()), "the write failure was shown");
    assert!(d["journal"]["protectionOff"].as_array().is_some_and(|a| !a.is_empty()), "after the failed retry: still off: {}", d["journal"]);
    assert!(status_has_recovery_off(&d), "{}", d["status"]);
    assert_eq!(d["journal"]["segments"], json!([]), "never reported as protected");
    assert_eq!(d["journal"]["invariant"], json!([]));
    assert!(toasts(&d).iter().filter(|t| t.starts_with("Crash recovery is not available for 'a.txt'")).count() >= 1, "{:?}", toasts(&d));
    let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/restored >= 1\nsettle\nDUMP\ncrash\n", &[&fs]);
    assert!(doc_text(&d, "a.txt").unwrap_or_default().contains("PROTECTED_AGAIN_"), "the second Retry protects again: {:?}", doc_text(&d, "a.txt"));
}

/// Delete Recovery Data while this window's new segment cannot start: the result says the
/// history of 'a.txt' could not be removed (and offers Retry); Retry once it works removes it.
#[test]
fn delete_recovery_data_reports_history_it_could_not_remove() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let s = format!(
        "settle\ntype SECRET_PASSWORD_123\n{FLUSH}\nkey shift+ctrl+home\nkey backspace\ntype harmless\n{FLUSH}\ncmd workbench.test.crashAt {{\"point\": \"journal.startError\"}}\ncmd ferrum.journal.deleteRecoveryData\nadvance 500\nkey left\nkey enter\nsettle\nwait-for 10000 /notifications contains \"history\"\nsettle\nDUMP\ncmd workbench.test.crashAt {{}}\ncmd ferrum.journal.deleteRecoveryDataRetry\nsettle\nwait-for 10000 /notifications contains \"Deleted 1 recovery data file.\"\nsettle\nwait 300\ncrash\n"
    );
    let (code, err, d) = run(&e, &s, &[&fs]);
    assert_eq!(code, CRASH, "{err}");
    let t = toasts(&d);
    assert!(
        t.iter().any(|x| x.starts_with("Deleted 0 recovery data files. The history of 'a.txt' could not be removed: simulated failure.")),
        "said plainly: {t:?} {}",
        d["notifications"]
    );
    assert!(status_has_recovery_off(&d), "and protection is shown off: {}", d["status"]);
    assert!(!e.journals_contain("SECRET_PASSWORD_123"), "the Retry removed the history: {:?}", e.journal_files());
    let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/restored >= 1\nsettle\nDUMP\ncrash\n", &[&fs]);
    assert_eq!(doc_text(&d, "a.txt").as_deref(), Some("harmlessbase\n"), "the work itself is still protected");
}

///  A rotation
/// that keeps failing: told, shown off, and the journal stops at its cap.
#[test]
fn failing_rotation_is_told_and_bounded() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100, "ferrum.journal.maxSizeMB": 0.01}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let mut s = format!("settle\ntype x\n{FLUSH}\nsettle\ncmd workbench.test.crashAt {{\"point\": \"journal.startError\"}}\n");
    let big = "z".repeat(2000);
    for _ in 0..200 {
        s.push_str(&format!("type {big}\nkey shift+ctrl+home\nkey backspace\n{FLUSH}\n"));
    }
    // the failure is told on the UI thread after the journal writer's failed rotation: wait
    // for that event (not a fixed pause), then let the size settle
    s.push_str("settle\nwait-for 30000 /notifications contains \"Crash recovery is not available for 'a.txt'\"\nsettle\nDUMP\ncrash\n");
    let (_, _, d) = run(&e, &s, &[&fs]);
    let size: u64 = e.journal_files().iter().map(|p| std::fs::metadata(p).map_or(0, |m| m.len())).sum();
    let total_cap = 16 * (0.01 * 1024.0 * 1024.0) as u64;
    assert!(size <= total_cap, "bounded: {size} bytes against a total cap of {total_cap}");
    assert!(toasts(&d).iter().any(|t| t.starts_with("Crash recovery is not available for 'a.txt'")), "told: {:?}", toasts(&d));
    assert!(status_has_recovery_off(&d), "{}", d["status"]);
    assert_eq!(d["journal"]["invariant"], json!([]));
}

/// The plain flow stays silent: edit, save, close, reopen: no prompt, no toast, no journal.
#[test]
fn plain_edit_save_close_reopen_has_no_prompts() {
    let e = env(json!({}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let s = format!("settle\ntype hello\n{FLUSH}\nsettle\nDUMP\ncmd workbench.action.files.save\nsettle\nwait 300\ncmd workbench.action.closeActiveEditor\nsettle\n");
    let (_, _, d) = run(&e, &s, &[&fs]);
    assert_eq!(d["journal"]["invariant"], json!([]));
    assert_eq!(d["journal"]["segments"].as_array().map(Vec::len), Some(1), "protected once confirmed");
    let (_, _, d2) = run(&e, "settle\nwait 1500\nsettle\nDUMP\n", &[&fs]);
    assert!(d2["modal"].is_null() && toasts(&d2).is_empty(), "{:?}", toasts(&d2));
    assert!(e.journal_files().is_empty());
}

// ----------------------------------------------------------------

/// Six batches typed, then one bit flipped two thirds into the journal: a damaged restore.
fn damaged_restore_env() -> (Env, PathBuf, String) {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let mut s = String::from("settle\n");
    for i in 0..6 {
        s.push_str(&format!("type B{i}_{}\n{FLUSH}\n", "w".repeat(300)));
    }
    s.push_str("crash\n");
    let (code, _, _) = run(&e, &s, &[&fs]);
    assert_eq!(code, CRASH);
    let files = e.journal_files();
    assert_eq!(files.len(), 1);
    let mut b = std::fs::read(&files[0]).unwrap();
    let at = b.len() * 2 / 3;
    b[at] ^= 0x10;
    std::fs::write(&files[0], &b).unwrap();
    (e, f, fs)
}

///  A
/// damaged restore, then a second crash before the user decided: the next start still says
/// damaged, typing does not count as Keep, and the damaged original is still on disk.
#[test]
fn damaged_restore_survives_a_second_crash_undecided() {
    let (e, f, fs) = damaged_restore_env();
    let original = e.journal_files();
    let (_, _, d1) = run(&e, &format!("settle\nwait-for 10000 /journal/restored >= 1\nsettle\nwait 1000\n{FLUSH}\nsettle\nDUMP\ncrash\n"), &[&fs]);
    assert!(toasts(&d1).iter().any(|t| t.contains("recovery data was damaged")), "run 2: {:?}", toasts(&d1));
    assert!(original.iter().all(|p| p.exists()), "the damaged original stays until Keep / Discard");
    let (_, _, d2) = run(&e, "settle\nwait-for 10000 /journal/restored >= 1\nsettle\nDUMP\ntype X\nsettle\nwait 300\nDUMP\ncrash\n", &[&fs]);
    assert!(toasts(&d2).iter().any(|t| t.contains("damaged")), "run 3: still shown as damaged: {:?}", toasts(&d2));
    assert_eq!(d2["journal"]["undecided"].as_array().map(Vec::len), Some(1), "run 3: typing is not Keep");
    assert!(original.iter().all(|p| p.exists()), "still kept");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "base\n");
    // Keep: the original goes, and after one more crash the restore is no longer "damaged".
    // (the original also shows text the restore does not — the fragments after
    // the damage, offered as a copy that holds it: it goes once THAT copy is decided too.)
    let frag = d2["toasts"].as_array().into_iter().flatten().find(|t| t["message"].as_str().is_some_and(|m| m.contains("fragments"))).and_then(|t| t["key"].as_str()?.trim_start_matches("journal.copy.").parse::<u64>().ok());
    let discard = frag.map(|t| format!("cmd ferrum.journal.discard {{\"token\": {t}}}\nsettle\n")).unwrap_or_default();
    let (_, err, _) = run(&e, &format!("settle\nwait-for 10000 /journal/restored >= 1\nsettle\nclick-toast Keep\nsettle\n{discard}type K\n{FLUSH}\nsettle\nwait-for 5000 /journal/rotations >= 1\n{FLUSH}\nsettle\nwait 300\ncrash\n"), &[&fs]);
    assert!(original.iter().all(|p| !p.exists()), "Keep (and the Discard of the copy derived from it) removed the damaged original: {err}");
    let (_, _, d4) = run(&e, "settle\nwait-for 10000 /journal/restored >= 1\nsettle\nDUMP\ncrash\n", &[&fs]);
    assert!(!toasts(&d4).iter().any(|t| t.contains("damaged")), "decided: {:?}", toasts(&d4));
}

///  Ctrl+W
/// then Enter on an undecided damaged restore: the prompt says so, Enter does not write.
#[test]
fn close_prompt_enter_never_writes_an_undecided_damaged_restore() {
    let (e, f, fs) = damaged_restore_env();
    let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/restored >= 1\nsettle\nkey ctrl+w\nDUMP\nkey enter\nsettle\nwait 500\nsettle\ncrash\n", &[&fs]);
    let detail = d["modal"]["detail"].as_str().unwrap_or("").to_string();
    assert_eq!(detail, ferrum::workbench::restored_close_detail("a.txt", true), "{}", d["modal"]);
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "base\n", "Enter did not write the damaged restore");
    // The quit prompt lists it separately, damaged marked; Enter does not save it either.
    let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/restored >= 1\nsettle\ncmd workbench.action.quit\nsettle\nDUMP\nkey enter\nsettle\nwait 500\nsettle\ncrash\n", &[&fs]);
    let detail = d["modal"]["detail"].as_str().unwrap_or("").to_string();
    assert!(detail.contains("Restored from a previous session — not yet reviewed: a.txt (recovery data damaged)."), "{detail}");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "base\n");
}
