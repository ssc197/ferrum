//! Crash recovery end to end: the real `ferrum` binary in scripted headless mode, crashed
//! with the test-only `crash` step / crash points (`ferrum::journal::faults`: a hard exit,
//! no cleanup), then started again on the same state directory.

mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

const CRASH: i32 = ferrum::journal::faults::CRASH_EXIT;

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
}

fn env_with(settings: Value) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    for d in [&ws, &cfg] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(cfg.join("settings.json"), settings.to_string()).unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, false).unwrap();
    Env { _dir: dir, root, ws, cfg }
}

fn env() -> Env {
    env_with(json!({}))
}

impl Env {
    fn journals(&self) -> PathBuf {
        self.cfg.join("state").join("journals")
    }

    /// Every journal file left in the state directory.
    fn journal_files(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(rd) = std::fs::read_dir(self.journals()) {
            for d in rd.flatten() {
                if let Ok(fs) = std::fs::read_dir(d.path()) {
                    out.extend(fs.flatten().map(|f| f.path()));
                }
            }
        }
        out
    }

    fn file(&self, name: &str, text: &str) -> String {
        let p = self.ws.join(name);
        std::fs::write(&p, text).unwrap();
        p.to_string_lossy().into_owned()
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.ws.join(name)).unwrap()
    }
}

/// Run a script; returns (exit code, stderr, last dump).
fn run(e: &Env, script: &str, args: &[&str]) -> (i32, String, Value) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::SeqCst);
    let state = e.root.join(format!("state-{n}.json"));
    let _ = std::fs::remove_file(&state);
    let script_path = e.root.join(format!("script-{n}.txt"));
    let script = script.replace("DUMP", &format!("dump-state {}", state.display()));
    std::fs::write(&script_path, format!("{script}\ndump-state {}\n", state.display())).unwrap();
    let out = common::output(
        Command::new(env!("CARGO_BIN_EXE_ferrum"))
            .arg("--no-render")
            .arg("--script")
            .arg(&script_path)
            .args(args)
            .env("FERRUM_CONFIG_DIR", &e.cfg)
            .env_remove("FERRUM_STATE_DIR")
            .env("FERRUM_LOG", "warn"),
    );
    let dump = serde_json::from_str(&std::fs::read_to_string(&state).unwrap_or_default()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stderr).into_owned(), dump)
}

fn toasts(d: &Value) -> Vec<String> {
    d["toasts"].as_array().map(|a| a.iter().filter_map(|t| t["message"].as_str().map(str::to_string)).collect()).unwrap_or_default()
}

const FLUSH: &str = "cmd workbench.test.journalFlush";
const RESTORED: &str = "wait-for 10000 /journal/restored >= 1";

#[test]
fn crash_before_the_flush_interval_loses_at_most_the_last_interval() {
    let e = env();
    let a = e.file("a.txt", "hello\n");
    let (code, err, _) = run(&e, &format!("settle\ntype AAA\n{FLUSH}\ntype BBB\ncrash"), &[&a]);
    assert_eq!(code, CRASH, "{err}");
    let (code, err, d) = run(&e, &format!("settle\n{RESTORED}\nsettle"), &[&a]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(d["active"]["text"], "AAAhello\n", "an exact earlier state: the last flushed one");
    assert_eq!(d["active"]["dirty"], true);
    assert_eq!(e.read("a.txt"), "hello\n", "the file itself is untouched");
    assert!(toasts(&d).contains(&"Restored unsaved changes to 'a.txt' from a previous session.".to_string()), "{:?}", toasts(&d));
    // The old journal is gone once the new session's is durable; the new one is live.
    assert_eq!(d["journal"]["segments"].as_array().map(Vec::len), Some(1));
}

#[test]
fn crash_after_the_interval_recovers_everything() {
    let e = env_with(json!({"ferrum.journal.flushIntervalMs": 100}));
    let a = e.file("a.txt", "hello\n");
    let (code, err, _) = run(&e, "settle\ntype AAA\nkey enter\ntype BBB\nwait-for 5000 /journal/durable >= 1\nwait-for 5000 /journal/pending == 0\ncrash", &[&a]);
    assert_eq!(code, CRASH, "{err}");
    let (_, _, d) = run(&e, &format!("settle\n{RESTORED}"), &[&a]);
    assert_eq!(d["active"]["text"], "AAA\nBBBhello\n");
}

#[test]
fn startup_reopens_files_with_leftovers() {
    let e = env();
    let a = e.file("a.txt", "one\n");
    let b = e.file("b.txt", "two\n");
    let (code, _, _) = run(&e, &format!("settle\ntype A\ncmd workbench.action.nextEditor\ntype B\n{FLUSH}\ncrash"), &[&a, &b]);
    assert_eq!(code, CRASH);
    // Started without any path: both documents come back, dirty.
    let (_, err, d) = run(&e, "settle\nwait-for 10000 /journal/restored >= 2\nsettle", &[]);
    let docs = d["docs"].as_array().cloned().unwrap_or_default();
    let dirty: Vec<&str> = docs.iter().filter(|x| x["dirty"] == true).filter_map(|x| x["title"].as_str()).collect();
    assert!(dirty.contains(&"a.txt") && dirty.contains(&"b.txt"), "{docs:?} {err}");
}

#[test]
fn untitled_buffers_survive_a_crash() {
    let e = env();
    let (code, _, _) = run(&e, &format!("settle\ncmd workbench.action.files.newUntitledFile\ntype notes to self\n{FLUSH}\ncrash"), &[]);
    assert_eq!(code, CRASH);
    let (_, err, d) = run(&e, &format!("settle\n{RESTORED}\nsettle"), &[]);
    assert_eq!(d["active"]["text"], "notes to self", "{err}");
    assert_eq!(d["active"]["dirty"], true);
    assert!(toasts(&d).iter().any(|t| t.starts_with("Restored unsaved 'Untitled-") && t.ends_with("' from a previous session.")), "{:?}", toasts(&d));
    // Discard closes it and deletes its journal.
    let (_, _, d) = run(&e, &format!("settle\n{RESTORED}\nclick-toast Discard\nsettle\nwait-for 5000 /journal/deleted >= 1"), &[]);
    assert!(d["docs"].as_array().is_none_or(|a| a.iter().all(|x| x["dirty"] != true)), "{}", d["docs"]);
    let (_, _, d) = run(&e, "settle", &[]);
    assert_eq!(d["journal"]["restored"], json!([]), "nothing left after Discard");
}

#[test]
fn file_changed_on_disk_since_is_never_overwritten_but_offered_as_a_copy() {
    let e = env();
    let a = e.file("a.txt", "original\n");
    let (code, _, _) = run(&e, &format!("settle\ntype MINE-\n{FLUSH}\ncrash"), &[&a]);
    assert_eq!(code, CRASH);
    e.file("a.txt", "changed by git checkout\n");
    let (_, err, d) = run(&e, &format!("settle\n{RESTORED}\nsettle\nDUMP\nclick-toast Open Recovered Copy\nsettle"), &[&a]);
    assert!(toasts(&d).is_empty() || !toasts(&d).iter().any(|t| t.contains("Restored unsaved changes")), "{err}");
    assert_eq!(d["active"]["text"], "MINE-original\n", "the copy is an untitled buffer with the recovered text");
    assert_eq!(d["active"]["path"], Value::Null);
    assert_eq!(e.read("a.txt"), "changed by git checkout\n");
    let titles: Vec<String> = d["docs"].as_array().unwrap().iter().map(|x| x["title"].as_str().unwrap_or("").to_string()).collect();
    assert!(titles.iter().any(|t| t == "a.txt"));
    let a_doc = d["docs"].as_array().unwrap().iter().find(|x| x["title"] == "a.txt").unwrap();
    assert_eq!(a_doc["dirty"], false, "the disk file is opened as it is");
}

#[test]
fn stale_message_is_shown() {
    let e = env();
    let a = e.file("a.txt", "original\n");
    let (code, _, _) = run(&e, &format!("settle\ntype MINE-\n{FLUSH}\ncrash"), &[&a]);
    assert_eq!(code, CRASH);
    e.file("a.txt", "changed\n");
    let (_, _, d) = run(&e, &format!("settle\n{RESTORED}\nsettle"), &[&a]);
    assert!(toasts(&d).contains(&"Unsaved changes to 'a.txt' from a previous session were not restored because the file on disk is not the one they were made to (it changed since, or a save of it was interrupted). You can open them as a copy.".to_string()), "{:?}", toasts(&d));
    assert_eq!(d["active"]["text"], "changed\n");
}

/// Each crash point of the save protocol (saved record durable before the rename).
#[test]
fn crash_at_each_save_protocol_point_recovers_the_right_state() {
    for (point, disk_after, restored) in [
        ("save.beforeSavedRecord", "hello\n", true),
        ("save.afterSavedRecord", "hello\n", true),
        ("save.afterRename", "Xhello\n", false),
    ] {
        let e = env();
        let a = e.file("a.txt", "hello\n");
        let (code, err, _) = run(&e, &format!("settle\ntype X\n{FLUSH}\ncmd workbench.test.crashAt {{\"point\": \"{point}\"}}\nkey ctrl+s\nwait 3000"), &[&a]);
        assert_eq!(code, CRASH, "{point}: {err}");
        assert_eq!(e.read("a.txt"), disk_after, "{point}");
        let script = if restored { format!("settle\n{RESTORED}\nsettle") } else { "settle\nwait 300\nsettle".to_string() };
        let (_, err, d) = run(&e, &script, &[&a]);
        assert_eq!(d["active"]["text"], "Xhello\n", "{point}: {err}");
        assert_eq!(d["active"]["dirty"], restored, "{point}");
        if !restored {
            assert!(toasts(&d).iter().all(|t| !t.contains("Restored")), "{point}: nothing to restore after the rename");
            assert!(e.journal_files().is_empty(), "{point}: leftover deleted: {:?}", e.journal_files());
        }
    }
}

/// A clean save deletes the journal; typing after it starts a new one from the saved
/// text; a crash then replays only what came after the save.
#[test]
fn save_then_more_typing_then_crash() {
    let e = env();
    let a = e.file("a.txt", "hello\n");
    let (code, err, _) = run(&e, &format!("settle\ntype X\nkey ctrl+s\nwait-for 5000 /active/dirty == false\nwait-for 5000 /journal/segments == []\ntype Y\n{FLUSH}\ncrash"), &[&a]);
    assert_eq!(code, CRASH, "{err}");
    assert_eq!(e.read("a.txt"), "Xhello\n");
    let (_, _, d) = run(&e, &format!("settle\n{RESTORED}"), &[&a]);
    assert_eq!(d["active"]["text"], "XYhello\n");
}

#[test]
fn dont_save_and_clean_quit_leave_no_journal() {
    let e = env();
    let a = e.file("a.txt", "hello\n");
    // Close with "Don't Save".
    let (code, err, _) = run(&e, &format!("settle\ntype X\n{FLUSH}\nkey ctrl+w\nadvance 500\nkey right\nassert-state /modal/selected \"Don't Save\"\nkey enter\nsettle\nwait-for 5000 /journal/deleted >= 1"), &[&a]);
    assert_eq!(code, 0, "{err}");
    assert!(e.journal_files().is_empty(), "{:?}", e.journal_files());
    // Quit with "Don't Save".
    let (code, err, _) = run(&e, &format!("settle\ntype X\n{FLUSH}\ncmd workbench.action.quit\nadvance 500\nkey right\nkey enter\nsettle"), &[&a]);
    assert_eq!(code, 0, "{err}");
    assert!(e.journal_files().is_empty(), "{:?}", e.journal_files());
    // Save, then quit.
    let (code, err, _) = run(&e, &format!("settle\ntype X\n{FLUSH}\nkey ctrl+s\nwait-for 5000 /active/dirty == false\ncmd workbench.action.quit\nsettle"), &[&a]);
    assert_eq!(code, 0, "{err}");
    assert!(e.journal_files().is_empty(), "{:?}", e.journal_files());
    // A crash leaves one.
    let (code, _, _) = run(&e, &format!("settle\ntype X\n{FLUSH}\ncrash"), &[&a]);
    assert_eq!(code, CRASH);
    assert_eq!(e.journal_files().len(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let f = &e.journal_files()[0];
        assert_eq!(mode(&e.journals()), 0o700);
        assert_eq!(mode(f.parent().unwrap()), 0o700);
        assert_eq!(mode(f), 0o600);
    }
}

/// Undo / redo / multi-cursor typing / a revert of a tool group: replayed exactly, the
/// authors preserved (attribution after recovery = before the crash).
#[test]
fn undo_redo_multicursor_and_tool_edits_replay_with_attribution() {
    let e = env();
    let a = e.file("a.txt", "one\ntwo\nthree\n");
    let script = format!(
        "settle\ntype abc\nkey ctrl+z\nkey ctrl+y\ncmd editor.action.insertCursorBelow\ntype Z\nkey escape\n\
         cmd editor.action.selectAll\nkey ctrl+shift+u\nkey ctrl+z\n{FLUSH}\nDUMP\ncrash"
    );
    let (code, err, before) = run(&e, &script, &[&a]);
    assert_eq!(code, CRASH, "{err}");
    let (_, _, d) = run(&e, &format!("settle\n{RESTORED}"), &[&a]);
    assert_eq!(d["active"]["text"], before["active"]["text"]);
    assert_eq!(d["active"]["authorBytes"], before["active"]["authorBytes"], "attribution preserved");
}

#[test]
fn corrupted_and_foreign_journals_are_refused_safely() {
    let e = env();
    let a = e.file("a.txt", "hello\n");
    let b = e.file("b.txt", "other\n");
    // b's journal, planted in a's directory; and garbage.
    let (code, _, _) = run(&e, &format!("settle\ntype FOREIGN\n{FLUSH}\ncrash"), &[&b]);
    assert_eq!(code, CRASH);
    let fb = e.journal_files().pop().unwrap();
    let a_dir = e.journals().join(ferrum::journal::dir_key_for_path(&ferrum_platform::paths::canonicalize(Path::new(&a)).unwrap()));
    std::fs::create_dir_all(&a_dir).unwrap();
    std::fs::copy(&fb, a_dir.join("0000000000000001-0000.fjl")).unwrap();
    std::fs::write(a_dir.join("0000000000000002-0000.fjl"), b"\xF7garbage that is no journal at all").unwrap();
    std::fs::remove_file(&fb).unwrap();
    let (code, err, d) = run(&e, "settle\nwait 300\nsettle", &[&a]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(d["active"]["text"], "hello\n");
    assert_eq!(d["active"]["dirty"], false);
    assert!(toasts(&d).iter().all(|t| !t.contains("Restored")), "{:?}", toasts(&d));
    // Garbage (no valid header, but not empty) cannot be proven to hold no work: kept, and
    // the user is told; a foreign journal (valid, but its header names another
    // file) is never used here and never deleted either: it is someone's unsaved work.
    let mut left: Vec<String> = std::fs::read_dir(&a_dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    left.sort();
    assert_eq!(left, vec!["0000000000000001-0000.fjl".to_string(), "0000000000000002-0000.fjl".to_string()], "nothing deleted");
    assert!(toasts(&d).contains(&"Recovery data for 'a.txt' is damaged and cannot be read. It was kept untouched; Discard deletes it.".to_string()), "{:?}", toasts(&d));
}

/// Plant the journal of a crashed session of ANOTHER process (snapshot base + one op), its
/// files dated `age_s` seconds back: `path` None = an untitled document. Returns the file.
fn plant_leftover(e: &Env, path: Option<&Path>, base: &str, typed: &str, age_s: u64) -> PathBuf {
    use ferrum_text::oplog::*;
    let mut b = ferrum_text::Buffer::from_str(base);
    let mut h = JournalHeader::new(b.document_id(), b.replica(), b.rope(), BaseSource::Snapshot);
    match path {
        Some(p) => {
            h.disk = Some(DiskIdentity::of_bytes(base.as_bytes()));
            h.path = p.to_string_lossy().into_owned();
        }
        None => h.untitled = 7,
    }
    let mut f = Vec::new();
    let mut w = JournalWriter::create(&h, &mut f).unwrap();
    w.write_snapshot(&h.base_frontier, b.rope(), &mut f).unwrap();
    let _ = b.take_committed().count();
    b.edit(&[(0..0, typed)]);
    for op in b.take_committed() {
        w.write_op(&op.unwrap(), &mut f).unwrap();
    }
    let t = b.text();
    w.write_checkpoint(&b.committed_frontier(), t.chars().count() as u64, Some(text_hash(&t)), &mut f).unwrap();
    let key = match path {
        Some(p) => ferrum::journal::dir_key_for_path(p),
        None => ferrum::journal::dir_key_untitled(h.document),
    };
    let dir = e.journals().join(key);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{:016x}-0000.fjl", b.replica().0));
    std::fs::write(&file, &f).unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(age_s);
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(old).unwrap();
    file
}

#[test]
fn developer_delete_recovery_data() {
    let e = env();
    let a = e.file("a.txt", "hello\n");
    let (code, _, _) = run(&e, &format!("settle\ntype X\n{FLUSH}\ncrash"), &[&a]);
    assert_eq!(code, CRASH);
    let old = e.journal_files();
    assert_eq!(old.len(), 1);
    // A leftover of an older session of another process: listed, not opened.
    let c = e.file("c.txt", "cee\n");
    let planted = plant_leftover(&e, Some(Path::new(&c)), "cee\n", "OLD ", 3600);
    // The startup scan restores the last session's a.txt. Delete asks first (Cancel is the
    // default), then removes every journal no live session holds; this window's own
    // (a.txt, restored, dirty) is rewritten, never left unprotected.
    let (code, err, d) = run(
        &e,
        &format!("settle\nwait-for 10000 /journal/restored >= 1\nwait-for 10000 /journal/leftovers >= 1\nsettle\nwait-for 5000 /journal/segments >= 1\ncmd ferrum.journal.deleteRecoveryData\nadvance 500\nassert-state /modal/selected \"Cancel\"\nkey left\nkey enter\nsettle\nwait-for 10000 /notifications contains \"Deleted\"\nsettle\n{FLUSH}\nDUMP\ncrash"),
        &[],
    );
    assert_eq!(code, CRASH, "{err}");
    // Counted truthfully: a.txt's old history (dropped by its fresh segment) and the planted
    // leftover; this window's own adopted leftover is never "in use by another window".
    assert!(toasts(&d).iter().any(|t| t.starts_with("Deleted ") && !t.contains("in use by another Ferrum window")), "{:?}", toasts(&d));
    let now = e.journal_files();
    assert!(!now.contains(&old[0]) && !now.contains(&planted), "the leftovers are gone: {now:?}");
    assert_eq!(now.len(), 1, "this window's dirty document keeps its (rewritten) journal: {now:?}");
    // ... so a crash right after still restores it.
    let (_, _, d) = run(&e, &format!("settle\n{RESTORED}\nsettle"), &[&a]);
    assert_eq!(d["active"]["text"], "Xhello\n");
}

/// A workspace cannot turn recovery off (user layer only while untrusted).
#[test]
fn workspace_cannot_disable_the_journal() {
    let e = env();
    std::fs::create_dir_all(e.ws.join(".vscode")).unwrap();
    std::fs::write(e.ws.join(".vscode/settings.json"), r#"{"ferrum.journal.enabled": false, "ferrum": {"journal": {"flushIntervalMs": 60000}}}"#).unwrap();
    assert!(ferrum::trust::is_restricted_key("ferrum.journal.enabled"));
    let a = e.file("a.txt", "hello\n");
    let ws = e.ws.to_string_lossy().into_owned();
    let (_, _, d) = run(&e, "settle", &[&ws, &a]);
    assert_eq!(d["journal"]["enabled"], true);
    assert_eq!(d["journal"]["intervalMs"], 1000);
}

/// Energy: idle with a clean document and with a dirty but journaled one costs no wake,
/// no timer, no fsync; typing for ~3 s costs about one fsync per second.
#[test]
fn journal_energy() {
    let e = env();
    let a = e.file("a.txt", "hello\n");
    let mut s = String::from("blur\nsettle\nDUMP\nwait 1500\nDUMP\nfocus\n");
    for _ in 0..30 {
        s += "type x\nwait 100\n";
    }
    s += "wait-for 5000 /journal/pending == 0\nwait 1200\nsettle\nDUMP\nblur\nsettle\nDUMP\nwait 2000\nDUMP\n";
    // DUMP placeholders all go to one file: dump to numbered files instead.
    let mut n = 0;
    let s: String = s
        .lines()
        .map(|l| {
            if l == "DUMP" {
                n += 1;
                format!("dump-state {}", e.root.join(format!("e{n}.json")).display())
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let (code, err, _) = run(&e, &s, &[&a]);
    assert_eq!(code, 0, "{err}");
    let st = |i: usize| -> Value { serde_json::from_str(&std::fs::read_to_string(e.root.join(format!("e{i}.json"))).unwrap()).unwrap() };
    let (a1, a2, typed, b1, b2) = (st(1), st(2), st(3), st(4), st(5));
    // 1. clean document, idle.
    assert_eq!(a1["wakes"], a2["wakes"]);
    assert_eq!(a1["journal"]["fsyncs"], a2["journal"]["fsyncs"]);
    assert_eq!(a1["journal"]["writerWakes"], a2["journal"]["writerWakes"]);
    assert_eq!(a2["journal"]["timerArmed"], false);
    // 2. typing ~3 s: about one fsync per second (plus the one at blur).
    let fs = typed["journal"]["fsyncs"].as_u64().unwrap() - a2["journal"]["fsyncs"].as_u64().unwrap();
    println!("typing 30 keys over ~3 s: {fs} fsyncs");
    assert!((1..=5).contains(&fs), "{fs} fsyncs");
    // 3. dirty but journaled, idle: nothing.
    assert_eq!(b2["active"]["dirty"], true);
    assert_eq!(b1["wakes"], b2["wakes"], "idle wakes");
    assert_eq!(b1["redraws"], b2["redraws"]);
    assert_eq!(b1["journal"]["fsyncs"], b2["journal"]["fsyncs"]);
    assert_eq!(b1["journal"]["writerWakes"], b2["journal"]["writerWakes"]);
    assert_eq!(b2["journal"]["timerArmed"], false);
    assert!(!b2["timers"].as_array().unwrap().contains(&json!(ferrum::workbench::TIMER_JOURNAL)));
}

/// A journal larger than the rotation threshold rotates (new segment from a snapshot; the
/// old one deleted once the new is durable) and still recovers.
#[test]
fn journal_rotation() {
    let e = env_with(json!({"ferrum.journal.maxSizeMB": 0.01}));
    let a = e.file("a.txt", "x\n");
    let big = "y".repeat(4000);
    // Typing 4000 chars and deleting them again, 4 times (each step flushed): the journal
    // outgrows both the 10 KB threshold and twice the (small) text.
    let mut s = String::from("settle\n");
    for _ in 0..4 {
        s += &format!("type {big}\n{FLUSH}\nkey ctrl+a\nkey backspace\n{FLUSH}\n");
    }
    s += &format!("type end\n{FLUSH}\nDUMP\ncrash");
    let (code, err, d) = run(&e, &s, &[&a]);
    assert_eq!(code, CRASH, "{err}");
    let _ = d;
    let files = e.journal_files();
    assert_eq!(files.len(), 1, "superseded segments deleted: {files:?}");
    assert!(files[0].to_string_lossy().ends_with(".fjl") && !files[0].to_string_lossy().ends_with("-0000.fjl"), "rotated: {files:?}");
    let (_, _, d) = run(&e, &format!("settle\n{RESTORED}"), &[&a]);
    assert_eq!(d["active"]["text"].as_str().map(str::len), Some(3));
}
