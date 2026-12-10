//! End-to-end scenarios (the real `ferrum` binary in scripted headless
//! mode). The `defect_*` scenarios are written inverted: the work must survive and the
//! user must be told what happened. Windows run concurrently with the test through FIFOs
//! (a `write-file` into a FIFO blocks until the test reads it): no sleeps.

#![cfg(unix)]

mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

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
    fn settings(&self, v: Value) {
        std::fs::write(self.cfg.join("settings.json"), v.to_string()).unwrap();
    }
    fn fifo(&self, name: &str) -> PathBuf {
        let p = self.root.join(name);
        assert!(Command::new("mkfifo").arg(&p).status().unwrap().success());
        p
    }
}

static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn command(e: &Env, script: &str, args: &[&str], extra: &[(&str, &str)]) -> (Command, PathBuf) {
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dump = e.root.join(format!("dump-{n}.json"));
    let sp = e.root.join(format!("script-{n}.txt"));
    std::fs::write(&sp, script.replace("DUMP", &format!("dump-state {}", dump.display()))).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    c.arg("--no-render").arg("--script").arg(&sp).args(args).env("FERRUM_CONFIG_DIR", &e.cfg).env_remove("FERRUM_STATE_DIR").env("FERRUM_LOG", "warn");
    for (k, v) in extra {
        c.env(k, v);
    }
    (c, dump)
}

fn run_with(e: &Env, script: &str, args: &[&str], extra: &[(&str, &str)]) -> (i32, String, Value) {
    let (mut c, dump) = command(e, script, args, extra);
    let out = common::output(&mut c);
    let d = serde_json::from_str(&std::fs::read_to_string(&dump).unwrap_or_default()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stderr).into_owned(), d)
}

fn run(e: &Env, script: &str, args: &[&str]) -> (i32, String, Value) {
    run_with(e, script, args, &[])
}

/// A window that lives on: returns once its script wrote `fifo`.
fn spawn_until(e: &Env, script: &str, args: &[&str], fifo: &Path, extra: &[(&str, &str)]) -> (Child, PathBuf) {
    let (mut c, dump) = command(e, script, args, extra);
    let child = c.stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let p = fifo.to_path_buf();
    std::thread::spawn(move || {
        let _ = tx.send(std::fs::read(&p).is_ok());
    });
    assert_eq!(rx.recv_timeout(Duration::from_secs(120)), Ok(true), "the window never got ready");
    (child, dump)
}

fn kill(mut c: Child) {
    let _ = c.kill();
    let _ = c.wait();
}

fn read_dump(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap_or_default()).unwrap_or(Value::Null)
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

/// Two windows (processes) on the same file. The second shows the file as it is on disk,
/// says the file has unsaved changes in another window, and never restores or deletes the
/// first one's live journal. Both killed: on restart one is restored in place, the other
/// offered as a copy; neither session's work is deleted.
#[test]
fn two_processes_same_file_both_sessions_survive() {
    let e = env(json!({}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let fa = e.fifo("a-ready");
    let (a, _) = spawn_until(&e, &format!("settle\ntype AAA-WORK \n{FLUSH}\nwrite-file {} x\nwait 120000\n", fa.display()), &[&fs], &fa, &[]);
    let fb = e.fifo("b-ready");
    let (b, bdump) = spawn_until(
        &e,
        &format!("settle\nwait-for 10000 /notifications contains \"another Ferrum window\"\nsettle\nDUMP\ntype bbb \n{FLUSH}\nwrite-file {} x\nwait 120000\n", fb.display()),
        &[&fs],
        &fb,
        &[],
    );
    let bd = read_dump(&bdump);
    assert_eq!(doc_text(&bd, "a.txt").as_deref(), Some("base\n"), "the second window shows the disk version");
    assert!(toasts(&bd).iter().any(|t| t.contains("This file has unsaved changes in another Ferrum window")), "{:?}", toasts(&bd));
    assert!(e.journals_contain("AAA-WORK"), "the first window's live journal is untouched");
    kill(a);
    kill(b);
    assert!(e.journals_contain("AAA-WORK") && e.journals_contain("bbb"));
    let (_, err, d) = run(&e, "settle\nwait-for 10000 /journal/restored >= 2\nsettle\nDUMP\ncrash\n", &[&fs]);
    let t = doc_text(&d, "a.txt").unwrap_or_default();
    assert!(t == "AAA-WORKbase\n" || t == "bbbbase\n", "one session restored in place: {t:?} {err}");
    assert!(toasts(&d).iter().any(|t| t.starts_with("Another Ferrum session also had unsaved changes to 'a.txt'")), "{:?}", toasts(&d));
    assert!(e.journals_contain("AAA-WORK") && e.journals_contain("bbb"), "neither session's work was deleted");
}

/// A file larger than the snapshot limit (its journal applies to the file on disk) whose
/// folder is not there at the next start: the journal is kept untouched, the user is told
/// exactly that; when the folder is back, the work is restored.
#[test]
fn unreachable_large_file_journal_is_kept_and_restored_later() {
    let e = env(json!({}));
    let sub = e.ws.join("mnt");
    std::fs::create_dir_all(&sub).unwrap();
    let f = sub.join("big.txt");
    let big: String = (0..700_000).map(|i| format!("line {i:07} of a large file\n")).collect();
    assert!(big.len() > ferrum::journal::SNAPSHOT_BASE_MAX);
    std::fs::write(&f, &big).unwrap();
    let fs = f.to_string_lossy().into_owned();
    let (code, err, _) = run(&e, &format!("settle\ntype UNSAVED-WORK \n{FLUSH}\ncrash\n"), &[&fs]);
    assert_eq!(code, CRASH, "{err}");
    let before = e.journal_files();
    assert_eq!(before.len(), 1);
    let away = e.ws.join("mnt-away");
    std::fs::rename(&sub, &away).unwrap(); // "not mounted"
    let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/restored >= 1\nsettle\nDUMP\ncrash\n", &[]);
    assert!(toasts(&d).iter().any(|t| t.starts_with("Unsaved changes for 'big.txt' from a previous session were kept untouched: the file cannot be reached")), "{:?}", toasts(&d));
    assert_eq!(e.journal_files(), before, "kept untouched");
    // The file is missing (its folder is there): kept too, and said so.
    std::fs::create_dir_all(&sub).unwrap();
    let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/restored >= 1\nsettle\nDUMP\ncrash\n", &[]);
    assert!(
        toasts(&d).contains(&"Unsaved changes for 'big.txt' exist but cannot be applied because the original file is missing; they will be restored if the file reappears.".to_string()),
        "{:?}",
        toasts(&d)
    );
    assert_eq!(e.journal_files(), before, "kept untouched");
    std::fs::remove_dir(&sub).unwrap();
    std::fs::rename(&away, &sub).unwrap();
    let (_, err, d2) = run(&e, "settle\nwait-for 20000 /journal/restored >= 1\nsettle\nDUMP\ncrash\n", &[&fs]);
    assert!(doc(&d2, "big.txt").and_then(|x| x["dirty"].as_bool()).unwrap_or(false), "restored: {:?} {err}", toasts(&d2));
    assert!(toasts(&d2).contains(&"Restored unsaved changes to 'big.txt' from a previous session.".to_string()), "{:?}", toasts(&d2));
}

/// Rotation while new segments cannot be started (disk full / no file handles): the old
/// segment stays live and keeps being written; after a crash everything durable is restored.
#[test]
fn rotation_failure_keeps_the_old_segment_live() {
    let e = env(json!({"ferrum.journal.maxSizeMB": 0.01, "ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let more: Vec<String> = (0..30).map(|i| format!("type more{i:02}-{}\nkey ctrl+z\n{FLUSH}", "y".repeat(200))).collect();
    let s = format!("settle\ntype FIRST-DURABLE-WORK \n{FLUSH}\ncmd workbench.test.crashAt {{\"point\": \"journal.startError\"}}\n{}\ntype LAST \n{FLUSH}\nDUMP\ncrash\n", more.join("\n"));
    let (code, err, d) = run(&e, &s, &[&fs]);
    assert_eq!(code, CRASH, "{err}");
    assert!(d["journal"]["rotationFailures"].as_u64().unwrap_or(0) >= 1, "{}", d["journal"]);
    // The failure is shown ("Recovery off", told once) — the old segment
    // still being written (up to its cap) is never presented as protection.
    assert_eq!(d["journal"]["protectionOff"][0]["cause"], json!("Rotate"), "{}", d["journal"]);
    assert!(toasts(&d).iter().any(|t| t.starts_with("Crash recovery is not available for 'a.txt': a new recovery data file could not be started")), "{:?}", toasts(&d));
    let last = doc_text(&d, "a.txt").unwrap();
    // (Whether the first typing is undone with the first "more" depends on undo coalescing
    // timing under load; what matters is the last state and that it comes back.)
    assert!(last.contains("LAST"), "{last:?}");
    let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/restored >= 1\nsettle\nDUMP\ncrash\n", &[&fs]);
    assert_eq!(doc_text(&d, "a.txt"), Some(last), "the last durable state");
}

/// Kills inside a rotation (the successor written but not fsynced; the successor durable and
/// the old one closed but not removed): the latest durable text is restored, once.
#[test]
fn crash_inside_a_rotation_restores_the_latest_state() {
    for point in ["journal.startBeforeFsync", "journal.rotateBeforeRemove"] {
        let e = env(json!({"ferrum.journal.maxSizeMB": 0.01}));
        let f = e.ws.join("a.txt");
        std::fs::write(&f, "base\n").unwrap();
        let fs = f.to_string_lossy().into_owned();
        let big = "y".repeat(6000);
        // Phase 1 rotates once (typing a lot, deleting it); phase 2 rotates again and is
        // killed inside that rotation.
        let s = format!("settle\ntype WORK\nkey enter\n{FLUSH}\ntype {big}\nkey shift+ctrl+home\nkey backspace\ntype ONE\n{FLUSH}\nsettle\nwait-for 5000 /journal/rotations >= 1\nDUMP\ncmd workbench.test.crashAt {{\"point\": \"{point}\"}}\ntype {big}\nkey shift+ctrl+home\nkey backspace\ntype TWO\n{FLUSH}\nwait 3000\n");
        let (code, err, d0) = run(&e, &s, &[&fs]);
        assert_eq!(code, CRASH, "{point}: {err}");
        let phase1 = doc_text(&d0, "a.txt").unwrap();
        assert_eq!(phase1, "ONEbase\n");
        let (_, err, d) = run(&e, "settle\nwait-for 10000 /journal/restored >= 1\nsettle\nDUMP\ncrash\n", &[&fs]);
        let got = doc_text(&d, "a.txt").unwrap_or_default();
        assert!(got == phase1 || got == "TWObase\n", "{point}: the last durable state, got {got:?}: {err} {:?}", toasts(&d));
        assert!(!toasts(&d).iter().any(|t| t.contains("copy") || t.contains("cannot")), "{point}: one restore, no copy: {:?}", toasts(&d));
    }
}

/// Typing while and after Save As, then a crash: the work comes back for the NEW path; the
/// old name never brings the document back.
#[test]
fn save_as_then_typing_then_crash_restores_the_new_path() {
    let e = env(json!({}));
    let f = e.ws.join("old.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let new = e.ws.join("new.txt");
    let s = format!("settle\ntype one\n{FLUSH}\ncmd workbench.action.files.saveAs\nadvance 2000\ndialog pick {}\ntype TWO\nsettle\nwait-for 5000 /active/dirty == true\ntype THREE\n{FLUSH}\nDUMP\ncrash\n", new.display());
    let (code, err, d) = run(&e, &s, &[&fs]);
    assert_eq!(code, CRASH, "{err}");
    assert!(d["active"]["path"].as_str().is_some_and(|p| p.ends_with("new.txt")), "{}", d["active"]);
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "base\n");
    let (_, _, d2) = run(&e, "settle\nwait-for 10000 /journal/restored >= 1\nsettle\nDUMP\ncrash\n", &[]);
    let t = doc_text(&d2, "new.txt").unwrap_or_default();
    assert!(t.contains("TWO") && t.contains("THREE") && t.contains("one"), "new.txt restored with the typing: {t:?} {:?}", toasts(&d2));
    assert!(doc(&d2, "old.txt").is_none_or(|x| x["dirty"] == false), "the old name does not come back");
    let (_, _, d3) = run(&e, "settle\nwait 300\nsettle\nDUMP\ncrash\n", &[&fs]);
    assert_eq!(doc_text(&d3, "old.txt").as_deref(), Some("base\n"), "opening old.txt offers nothing");
}

/// A kill during the rebind itself (the new path's journal not durable yet): the document
/// is not restored under the old name; the work is offered as a copy for the new name.
#[test]
fn crash_during_the_rebind_never_restores_the_old_name() {
    let e = env(json!({}));
    let f = e.ws.join("old.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let new = e.ws.join("new.txt");
    let s = format!("settle\ntype one\n{FLUSH}\ncmd workbench.test.crashAt {{\"point\": \"journal.startBeforeFsync\"}}\ncmd workbench.action.files.saveAs\nadvance 2000\ndialog pick {}\nwait 3000\n", new.display());
    let (code, err, _) = run(&e, &s, &[&fs]);
    assert_eq!(code, CRASH, "{err}");
    let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/restored >= 1\nsettle\nDUMP\ncrash\n", &[&fs]);
    assert_eq!(doc(&d, "old.txt").map(|x| x["dirty"].clone()), Some(json!(false)), "{:?}", toasts(&d));
    assert!(toasts(&d).iter().any(|t| t.starts_with("Unsaved changes from a previous session belong to 'new.txt'")), "{:?}", toasts(&d));
}

/// The state directory cannot be used: typing works, the user gets ONE warning with Retry
/// and a status item; dump-state lists no live journal. A 0500 state dir is never chmodded.
#[test]
fn unusable_state_dir_is_told_once() {
    use std::os::unix::fs::PermissionsExt;
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let st = e.cfg.join("state");
    std::fs::write(&st, "not a directory").unwrap();
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let g = e.ws.join("b.txt");
    std::fs::write(&g, "other\n").unwrap();
    let (fs, gs) = (f.to_string_lossy().into_owned(), g.to_string_lossy().into_owned());
    let (_, err, d) = run(&e, &format!("settle\ntype abc \n{FLUSH}\ncmd workbench.action.nextEditor\ntype def \n{FLUSH}\nsettle\nDUMP\ncrash\n"), &[&fs, &gs]);
    let warn: Vec<String> = toasts(&d).into_iter().filter(|t| t.starts_with("Crash recovery is not available for")).collect();
    assert_eq!(warn.len(), 1, "one warning per cause: {:?} {err}", toasts(&d));
    assert!(warn[0].contains("its recovery data could not be written"), "{warn:?}");
    assert_eq!(d["journal"]["segments"], json!([]), "no live journal listed");
    assert_eq!(d["journal"]["protectionOff"].as_array().map(Vec::len), Some(2));
    assert!(d["status"].as_array().unwrap().contains(&json!("Recovery off")), "{}", d["status"]);
    // 0500: unusable, told, and left as the user set it.
    std::fs::remove_file(&st).unwrap();
    std::fs::create_dir(&st).unwrap();
    std::fs::set_permissions(&st, std::fs::Permissions::from_mode(0o500)).unwrap();
    let (_, _, d) = run(&e, &format!("settle\ntype abc \n{FLUSH}\nsettle\nDUMP\ncrash\n"), &[&fs]);
    assert!(toasts(&d).iter().any(|t| t.starts_with("Crash recovery is not available for 'a.txt'")), "{:?}", toasts(&d));
    assert_eq!(std::fs::metadata(&st).unwrap().permissions().mode() & 0o777, 0o500, "never chmodded");
    std::fs::set_permissions(&st, std::fs::Permissions::from_mode(0o700)).unwrap();
    // Retry once it works again: protected.
    let (_, _, d) = run(&e, &format!("settle\ntype abc \n{FLUSH}\nsettle\nwait-for 5000 /journal/segments >= 1\nDUMP\ncrash\n"), &[&fs]);
    assert_eq!(d["journal"]["protectionOff"], json!([]));
}

/// A write failure while journaling: one warning with Retry; Retry restores protection.
#[test]
fn write_failure_is_told_and_retry_restores_protection() {
    let e = env(json!({}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let s = format!("settle\ntype one \n{FLUSH}\ncmd workbench.test.crashAt {{\"point\": \"journal.writeError\"}}\ntype two \n{FLUSH}\nsettle\nDUMP\ncmd workbench.test.crashAt {{}}\nclick-toast Retry\nsettle\ntype three \n{FLUSH}\nsettle\nwait-for 5000 /journal/protectionOff == []\n{FLUSH}\ncrash\n");
    let (code, err, d) = run(&e, &s, &[&fs]);
    assert_eq!(code, CRASH, "{err}");
    assert!(toasts(&d).iter().any(|t| t.starts_with("Crash recovery is not available for 'a.txt': writing its recovery data failed")), "{:?}", toasts(&d));
    let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/restored >= 1\nsettle\nDUMP\ncrash\n", &[&fs]);
    assert_eq!(doc_text(&d, "a.txt").as_deref(), Some("onetwothreebase\n"), "after Retry everything is protected again");
}

/// A restored document is never written by auto-save of any mode, nor by Save All unless
/// confirmed; quit prompts say it is restored. Typing keeps an exact restore (auto-save
/// may then write it); a Partial restore needs the explicit choice.
#[test]
fn autosave_and_restored_documents() {
    for mode in ["off", "afterDelay", "onFocusChange", "onWindowChange"] {
        let e = env(json!({}));
        let f = e.ws.join("a.txt");
        std::fs::write(&f, "base\n").unwrap();
        let fs = f.to_string_lossy().into_owned();
        let (code, _, _) = run(&e, &format!("settle\ntype RECOVERED \n{FLUSH}\ncrash\n"), &[&fs]);
        assert_eq!(code, CRASH);
        e.settings(json!({"files.autoSave": mode, "files.autoSaveDelay": 200}));
        let s = "settle\nwait-for 10000 /journal/restored >= 1\nsettle\nblur\nwait 800\nfocus\nsettle\ncmd workbench.action.files.saveAll\nsettle\nDUMP\nkey enter\nsettle\nwait 500\nsettle\ncmd workbench.action.quit\nsettle\nDUMP\ncrash\n";
        let (code, err, d) = run(&e, s, &[&fs]);
        assert_eq!(code, CRASH, "{mode}: {err}");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "base\n", "autoSave={mode}: the restored text was written without a decision");
        assert_eq!(doc(&d, "a.txt").map(|x| x["dirty"].clone()), Some(json!(true)));
        assert!(d["modal"]["detail"].as_str().is_some_and(|t| t.contains("Restored from a previous session — not yet reviewed: a.txt. Saving writes the restored text over the file.")), "{mode}: quit prompt: {}", d["modal"]);
        // Typing keeps an exact restore: from then on it is an ordinary dirty document.
        if mode == "afterDelay" {
            let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/restored >= 1\nsettle\ntype Z\nwait-for 5000 /journal/undecided == []\nwait 1500\nsettle\nDUMP\ncrash\n", &[&fs]);
            assert_eq!(d["journal"]["undecided"], json!([]));
            assert_eq!(std::fs::read_to_string(&f).unwrap(), "ZRECOVEREDbase\n", "after the user's own typing, auto-save works");
        }
    }
}

/// A Partial restore (damaged recovery data) stays undecided while typed into: auto-save
/// never writes it.
#[test]
fn partial_restore_needs_an_explicit_choice() {
    let e = env(json!({}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let (code, _, _) = run(&e, &format!("settle\ntype ONE \n{FLUSH}\ntype TWO \n{FLUSH}\ncrash\n"), &[&fs]);
    assert_eq!(code, CRASH);
    // Damage the last record's payload (CRC mismatch: not a torn tail).
    let j = e.journal_files().pop().unwrap();
    let mut b = std::fs::read(&j).unwrap();
    let n = b.len();
    b[n - 6] ^= 0xFF;
    std::fs::write(&j, &b).unwrap();
    e.settings(json!({"files.autoSave": "afterDelay", "files.autoSaveDelay": 200}));
    let (_, err, d) = run(&e, "settle\nwait-for 10000 /journal/restored >= 1\nsettle\ntype Z\nwait 1500\nsettle\nDUMP\ncrash\n", &[&fs]);
    assert!(toasts(&d).iter().any(|t| t.contains("The recovery data was damaged")), "{:?} {err}", toasts(&d));
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "base\n", "typing does not decide a Partial restore");
    assert_eq!(d["journal"]["undecided"].as_array().map(Vec::len), Some(1));
}

/// "Delete Recovery Data" in a window whose journal is disabled goes through the lock
/// check: another window's live journal is never deleted, and the user is told it was kept.
#[test]
fn delete_recovery_data_never_deletes_live_journals() {
    let e = env(json!({}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let fa = e.fifo("a-ready");
    let (a, _) = spawn_until(&e, &format!("settle\ntype LIVE-WORK \n{FLUSH}\nwrite-file {} x\nwait 120000\n", fa.display()), &[&fs], &fa, &[]);
    let before = e.journal_files();
    assert_eq!(before.len(), 1);
    let cfg2 = e.root.join("cfg2");
    std::fs::create_dir_all(&cfg2).unwrap();
    std::fs::write(cfg2.join("settings.json"), json!({"ferrum.journal.enabled": false}).to_string()).unwrap();
    let st = e.cfg.join("state");
    let (_, err, bd) = run_with(
        &e,
        "settle\ncmd ferrum.journal.deleteRecoveryData\nadvance 500\nkey left\nkey enter\nsettle\nwait-for 10000 /notifications contains \"Deleted\"\nDUMP\n",
        &[],
        &[("FERRUM_CONFIG_DIR", cfg2.to_str().unwrap()), ("FERRUM_STATE_DIR", st.to_str().unwrap())],
    );
    assert_eq!(e.journal_files(), before, "the live journal is untouched: {err}");
    assert!(toasts(&bd).contains(&"Deleted 0 recovery data files. 1 file in use by another Ferrum window was kept.".to_string()), "{:?}", toasts(&bd));
    kill(a);
    let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/restored >= 1\nsettle\nDUMP\ncrash\n", &[&fs]);
    assert_eq!(doc_text(&d, "a.txt").as_deref(), Some("LIVE-WORKbase\n"));
}

/// Plant `n` leftovers of an earlier session (another process): half files that no longer
/// exist, half untitled.
fn plant(e: &Env, n: usize) {
    use ferrum_text::oplog::*;
    let root = e.journals();
    std::fs::create_dir_all(&root).unwrap();
    for i in 0..n {
        let path = if i % 2 == 0 { format!("{}/gone/f{i}.txt", e.ws.display()) } else { String::new() };
        let mut b = ferrum_text::Buffer::from_str("old text\n");
        let mut h = JournalHeader::new(b.document_id(), b.replica(), b.rope(), BaseSource::Snapshot);
        h.disk = Some(DiskIdentity::of_bytes(b"old text\n"));
        h.path = path.clone();
        if path.is_empty() {
            h.untitled = 1;
            h.disk = None;
        }
        let mut f = Vec::new();
        let mut w = JournalWriter::create(&h, &mut f).unwrap();
        w.write_snapshot(&h.base_frontier, b.rope(), &mut f).unwrap();
        let _ = b.take_committed().count();
        b.edit(&[(0..0, "unsaved ")]);
        for op in b.take_committed() {
            w.write_op(&op.unwrap(), &mut f).unwrap();
        }
        let t = b.text();
        w.write_checkpoint(&b.committed_frontier(), t.chars().count() as u64, Some(text_hash(&t)), &mut f).unwrap();
        let key = if path.is_empty() { ferrum::journal::dir_key_untitled(h.document) } else { ferrum::journal::dir_key_for_path(Path::new(&path)) };
        let dir = root.join(key);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("0000000000000001-0000.fjl"), &f).unwrap();
    }
}

fn leftovers_run(n: usize) -> (Value, Duration, String) {
    let e = env(json!({}));
    plant(&e, n);
    let t0 = std::time::Instant::now();
    // Typing right away: the scan runs in the background, the UI answers.
    let (code, err, d) = run(&e, "settle\ntype x\nDUMP\nwait-for 120000 /journal/scanDone == true\nsettle\nwait-for 120000 /journal/leftovers >= 1\nsettle\nDUMP\ncrash\n", &[]);
    assert_eq!(code, CRASH, "{err}");
    let files = e.journal_files().len();
    (d, t0.elapsed(), format!("{files} journal files left"))
}

/// Many leftovers: at most AUTO_RESTORE_MAX tabs open (the last session's), the rest is ONE
/// notification with "Review…"; nothing is deleted.
#[test]
fn many_leftover_journals_open_a_bounded_number_of_tabs() {
    let n = 300;
    let (d, took, files) = leftovers_run(n);
    let tabs = d["tabs"].as_array().map_or(0, Vec::len);
    assert!(tabs <= ferrum::journal::AUTO_RESTORE_MAX, "{tabs} tabs");
    let list = toasts(&d).into_iter().filter(|t| t.ends_with("have unsaved changes from a previous session.")).collect::<Vec<_>>();
    assert_eq!(list.len(), 1, "{:?}", toasts(&d));
    assert_eq!(d["journal"]["leftovers"].as_u64().unwrap() as usize + tabs, n, "every leftover is either open or listed");
    let left: usize = files.split(' ').next().unwrap().parse().unwrap();
    assert!(left >= n, "nothing deleted: {files} ({took:?})");
}

/// 10k leftover folders (`R3_LEFTOVERS`): startup stays responsive, memory bounded.
/// `cargo test --release -p ferrum --test journal_sessions_e2e -- --ignored many_leftovers_10k --nocapture`
#[test]
#[ignore]
fn many_leftovers_10k() {
    let n: usize = std::env::var("R3_LEFTOVERS").ok().and_then(|v| v.parse().ok()).unwrap_or(10_000);
    let e = env(json!({}));
    plant(&e, n);
    let first = e.root.join("first.json");
    let script = format!("settle\ntype x\ndump-state {}\nwait-for 300000 /journal/scanDone == true\nsettle\nDUMP\ncrash\n", first.display());
    let (mut c, dump) = command(&e, &script, &[], &[]);
    let t0 = std::time::Instant::now();
    let out = Command::new("/usr/bin/time").arg("-f").arg("maxrss_kb=%M").arg(c.get_program()).args(c.get_args()).envs(c.get_envs().filter_map(|(k, v)| v.map(|v| (k, v)))).env_remove("FERRUM_STATE_DIR").output().unwrap();
    let _ = &mut c;
    let total = t0.elapsed();
    let typed_at = std::fs::metadata(&first).and_then(|m| m.modified()).ok();
    let d = read_dump(&dump);
    let err = String::from_utf8_lossy(&out.stderr);
    eprintln!(
        "{n} leftovers: run {total:?}; first keystroke dumped {:?} after start; tabs {}; listed {}; toasts {:?}; {}",
        typed_at.and_then(|t| t.duration_since(std::time::SystemTime::now() - total).ok()),
        d["tabs"].as_array().map_or(0, Vec::len),
        d["journal"]["leftovers"],
        toasts(&d).iter().filter(|t| t.contains("previous session")).collect::<Vec<_>>(),
        err.lines().filter(|l| l.contains("maxrss")).collect::<Vec<_>>().join(" ")
    );
    assert!(d["tabs"].as_array().map_or(0, Vec::len) <= ferrum::journal::AUTO_RESTORE_MAX);
}

/// fsync ordering seen from outside: an LD_PRELOAD logger of fsync / fdatasync / rename /
/// unlink / mkdir (`tests/tools/syncspy.c`, compiled here with `cc`).
/// `cargo test -p ferrum --test journal_sessions_e2e -- --ignored fsync_order --nocapture`
#[test]
#[ignore]
fn fsync_order_via_preload() {
    let e = env(json!({}));
    let so = e.root.join("syncspy.so");
    let src = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/tools/syncspy.c");
    assert!(Command::new("cc").args(["-shared", "-fPIC", "-O2", "-o"]).arg(&so).arg(src).arg("-ldl").status().unwrap().success());
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let log = e.root.join("sync.log");
    let s = format!("settle\ntype abc \n{FLUSH}\ntype def \ncmd workbench.action.files.save\nwait-for 5000 /active/dirty == false\ntype ghi \n{FLUSH}\nDUMP\ncrash\n");
    let (_, _, d) = run_with(&e, &s, &[&fs], &[("LD_PRELOAD", so.to_str().unwrap()), ("SYNCSPY_LOG", log.to_str().unwrap())]);
    let l = std::fs::read_to_string(&log).unwrap_or_default();
    let root = e.root.to_string_lossy().into_owned();
    for line in l.lines().filter(|x| x.contains(&root)) {
        eprintln!("{}", line.replace(&root, "<root>"));
    }
    eprintln!("journal stats: fsyncs {} batches {} durable {}", d["journal"]["fsyncs"], d["journal"]["batches"], d["journal"]["durable"]);
    assert!(!l.is_empty());
}
