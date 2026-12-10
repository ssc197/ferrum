//! End-to-end scenarios, written inverted (the real `ferrum` binary in scripted
//! headless mode, private state folders only): each `defect_*` scenario now
//! asserts the fixed behaviour.

#![cfg(unix)]

mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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
        for d in std::fs::read_dir(self.journals()).into_iter().flatten().flatten() {
            out.extend(std::fs::read_dir(d.path()).into_iter().flatten().flatten().map(|f| f.path()));
        }
        out.sort();
        out
    }
    fn journals_contain(&self, needle: &str) -> bool {
        self.journal_files().iter().any(|p| std::fs::read(p).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes())))
    }
}

static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn script_path(e: &Env, s: &str) -> (PathBuf, PathBuf) {
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dump = e.root.join(format!("dump-{n}.json"));
    let sp = e.root.join(format!("script-{n}.txt"));
    std::fs::write(&sp, s.replace("DUMP", &format!("dump-state {}", dump.display()))).unwrap();
    (sp, dump)
}

fn cmd(e: &Env, sp: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    c.arg("--no-render").arg("--script").arg(sp).args(args).env_remove("FERRUM_STATE_DIR").env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_LOG", "warn");
    c
}

fn run(e: &Env, s: &str, args: &[&str]) -> (i32, String, Value) {
    let (sp, dump) = script_path(e, s);
    let out = common::output(&mut cmd(e, &sp, args));
    let d = serde_json::from_str(&std::fs::read_to_string(&dump).unwrap_or_default()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stderr).into_owned(), d)
}

fn toasts(d: &Value) -> Vec<String> {
    d["toasts"].as_array().map(|a| a.iter().filter_map(|t| t["message"].as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn doc<'a>(d: &'a Value, suffix: &str) -> Option<&'a Value> {
    d["docs"].as_array()?.iter().find(|x| x["path"].as_str().is_some_and(|p| p.ends_with(suffix)))
}

/// "Revert File" of a file that vanished: the reload cannot happen, so the
/// document keeps its unsaved text AND stays dirty (the user is told); closing it asks, and
/// the journal keeps the work.
#[test]
fn revert_of_a_vanished_file_keeps_the_document_dirty_and_its_journal() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    // The file vanishes (another program / git) right before Revert File.
    let s = format!("settle\ntype PRECIOUS_R5\n{FLUSH}\nsettle\nremove-file {fs}\nsettle\ncmd workbench.action.files.revert\nsettle\nwait 800\nsettle\nDUMP\nkey ctrl+w\nsettle\nwait 800\n{FLUSH}\nsettle\nwait 500\ncrash\n");
    let (sp, dump) = script_path(&e, &s);
    let st = common::output(cmd(&e, &sp, &[&fs]).stdout(Stdio::null()));
    assert_eq!(st.status.code(), Some(CRASH), "{}", String::from_utf8_lossy(&st.stderr));
    let d: Value = serde_json::from_str(&std::fs::read_to_string(&dump).unwrap()).unwrap();
    let a = doc(&d, "a.txt").cloned().unwrap_or(Value::Null);
    assert!(a["text"].as_str().unwrap_or("").contains("PRECIOUS_R5"), "the unsaved text is still shown: {a}");
    assert_eq!(a["dirty"], true, "a revert that did not happen never marks the document clean");
    assert!(toasts(&d).iter().any(|t| t.contains("could not be reverted")), "the user is told: {:?}", toasts(&d));
    assert!(e.journals_contain("PRECIOUS_R5"), "the journal keeps the work: {:?}", e.journal_files());
    assert!(!f.exists(), "nothing was written");
}

/// Remote leftovers of a distribution that is not connected: the Review list
/// shows them one by one and "Open Recovered Copy" opens the text from the journal without
/// connecting; the journal stays untouched.
#[test]
fn remote_leftovers_open_as_a_copy_without_connecting() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let srv = PathBuf::from(env!("CARGO_BIN_EXE_ferrum")).with_file_name("ferrum-server");
    if !srv.is_file() {
        eprintln!("skipped: build the workspace bins first (ferrum-server)");
        return;
    }
    let f = e.ws.join("notes.txt");
    std::fs::write(&f, "remote base\n").unwrap();
    let key = format!("test+Ubuntu:{}", e.ws.display());
    ferrum::trust::record_key_to(&e.cfg.join("workspace-trust.json"), &key, ferrum::trust::identity_full(&e.ws), false, None).unwrap();
    let s = format!(
        "wait-for 30000 /remote/state == \"connected\"\nwait-for 20000 /workspace != null\nsettle\ncmd workbench.test.open {{\"path\": \"{}\"}}\nwait-for 10000 /active/loaded == true\nkey ctrl+end\ntype REMOTE_ONLY_COPY\n{FLUSH}\nsettle\ncrash\n",
        f.display()
    );
    let (sp, _) = script_path(&e, &s);
    let mut c = cmd(&e, &sp, &["--remote", "test+direct:Ubuntu", &e.ws.to_string_lossy()]);
    c.env("FERRUM_TEST_SERVER", &srv).env("SHELL", "/bin/sh");
    let out = common::output(&mut c);
    assert_eq!(out.status.code(), Some(CRASH), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(e.journals_contain("REMOTE_ONLY_COPY"));
    let before = e.journal_files();
    let listed = e.root.join("listed.json");
    let (_, _, d) = run(&e, &format!("settle\nwait-for 10000 /journal/scanDone == true\nsettle\nwait-for 5000 /journal/leftovers >= 1\nsettle\ndump-state {}\ncmd workbench.test.leftover {{\"index\": 0, \"action\": \"copy\"}}\nsettle\nwait 800\nsettle\nDUMP\ncrash\n", listed.display()), &[]);
    let l: Value = serde_json::from_str(&std::fs::read_to_string(&listed).unwrap()).unwrap();
    assert!(toasts(&l).iter().any(|t| t.contains("1 file has unsaved changes from a previous session")), "{:?}", toasts(&l));
    assert!(l["journal"]["leftoverTitles"].as_array().is_some_and(|a| a.iter().any(|t| t.as_str().is_some_and(|t| t.contains("notes.txt")))), "listed by name: {}", l["journal"]);
    let any_doc_has = d["docs"].as_array().into_iter().flatten().any(|x| x["text"].as_str().unwrap_or("").contains("REMOTE_ONLY_COPY"));
    assert!(any_doc_has, "the recovered text opens without connecting: {:?}", toasts(&d));
    assert!(e.journals_contain("REMOTE_ONLY_COPY"), "the remote journal is kept");
    for p in &before {
        assert!(p.exists(), "untouched: {}", p.display());
    }
    // The copy is open (journaled) when the editor crashes; the next start
    // CONNECTS: the work is offered once — the open copy is recognised, the file is not
    // restored a second time — and its recovery data stays until the copy is decided.
    let (_, _, d) = run(&e, &format!("settle\nwait-for 10000 /journal/scanDone == true\nsettle\nwait-for 5000 /journal/leftovers >= 1\nsettle\ncmd workbench.test.leftover {{\"index\": 0, \"action\": \"copy\"}}\nsettle\nwait 800\nsettle\n{FLUSH}\nsettle\nDUMP\ncrash\n"), &[]);
    let copies = |d: &Value| d["docs"].as_array().into_iter().flatten().filter(|x| x["text"].as_str().unwrap_or("").contains("REMOTE_ONLY_COPY")).count();
    assert_eq!(copies(&d), 1, "one copy open: {}", d["docs"]);
    let s = "wait-for 30000 /remote/state == \"connected\"\nwait-for 20000 /workspace != null\nsettle\nwait-for 10000 /journal/scanDone == true\nsettle\nwait 1500\nsettle\nDUMP\ncrash\n".to_string();
    let (sp, dump) = script_path(&e, &s);
    let mut c = cmd(&e, &sp, &["--remote", "test+direct:Ubuntu", &e.ws.to_string_lossy()]);
    c.env("FERRUM_TEST_SERVER", &srv).env("SHELL", "/bin/sh");
    let out = common::output(&mut c);
    assert_eq!(out.status.code(), Some(CRASH), "{}", String::from_utf8_lossy(&out.stderr));
    let d: Value = serde_json::from_str(&std::fs::read_to_string(&dump).unwrap()).unwrap();
    assert_eq!(copies(&d), 1, "the work is offered once (the open copy), never restored again: {} {:?}", d["docs"], toasts(&d));
    assert!(doc(&d, "notes.txt").is_some_and(|x| x["dirty"] == false), "the file opened when its host connected, as it is on disk: {}", d["docs"]);
    assert!(e.journals_contain("REMOTE_ONLY_COPY"), "kept until the copy is decided");
}

/// A `.fjl.part` holding a snapshot of the only copy of the work (killed
/// between its fsync and its rename) is offered — and never removed as "unfinished", not
/// even when it is old.
#[test]
fn part_file_with_the_only_copy_of_work_is_offered_and_never_removed() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let s = format!(
        "settle\ncmd workbench.test.crashAt {{\"point\": \"journal.startError\"}}\ntype ONLY_IN_PART_R5\n{FLUSH}\nsettle\nwait 300\nsettle\nDUMP\ncmd workbench.test.crashAt {{\"point\": \"journal.startBeforeFsync\"}}\ncmd ferrum.journal.retry\n{FLUSH}\nsettle\nwait 2000\n"
    );
    let (code, _, _) = run(&e, &s, &[&fs]);
    assert_eq!(code, CRASH);
    let parts: Vec<PathBuf> = e.journal_files().into_iter().filter(|p| p.extension().is_some_and(|x| x == "part")).collect();
    assert_eq!(parts.len(), 1, "{:?}", e.journal_files());
    assert!(std::fs::read(&parts[0]).unwrap().windows(15).any(|w| w == b"ONLY_IN_PART_R5"), "the part holds the work");
    // Ten minutes later, a startup scan (no file named): never removed, offered.
    let old = std::time::SystemTime::now() - Duration::from_secs(1200);
    let fh = std::fs::File::options().write(true).open(&parts[0]).unwrap();
    fh.set_modified(old).unwrap();
    drop(fh);
    let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/scanDone == true\nwait 1500\nsettle\nDUMP\ncrash\n", &[]);
    let t = doc(&d, "a.txt").and_then(|x| x["text"].as_str()).unwrap_or("").to_string();
    assert!(t.contains("ONLY_IN_PART_R5"), "offered: {t:?} toasts {:?}", toasts(&d));
    assert!(e.journals_contain("ONLY_IN_PART_R5"), "kept: {:?}", e.journal_files());
    // Opening the file again offers it again.
    let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/scanDone == true\nwait 1500\nsettle\nDUMP\ncrash\n", &[&fs]);
    let t = doc(&d, "a.txt").and_then(|x| x["text"].as_str()).unwrap_or("").to_string();
    assert!(t.contains("ONLY_IN_PART_R5"), "offered again: {t:?}");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "base\n", "nothing written to the file");
}

fn quick_open(name: &str) -> String {
    format!("cmd workbench.action.quickOpen\ntype {name}\nsettle\nkey enter\nsettle\n")
}

/// Save As over a file open in a CLEAN editor (the system dialog confirmed the
/// replace), and that editor becomes dirty while the save waits after its hooks (a slow
/// format-on-save): at the commit the target is checked again — the user is asked, the
/// dirty editor is never closed without a prompt, nothing is written.
#[test]
fn save_as_rechecks_the_target_editor_at_commit_and_asks() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let (a, b) = (e.ws.join("a.txt"), e.ws.join("b.txt"));
    std::fs::write(&a, "a disk\n").unwrap();
    std::fs::write(&b, "b disk\n").unwrap();
    let ws = e.ws.to_string_lossy().into_owned();
    let s = format!(
        "settle\n{}{}type A_WORK\ncmd workbench.test.holdSaves\ncmd workbench.action.files.saveAs\nadvance 2000\ndialog pick {}\nsettle\n{}type B_UNSAVED\n{FLUSH}\ncmd workbench.test.resumeSaves\nsettle\nwait 300\nsettle\nDUMP\nkey enter\nsettle\nwait 300\nsettle\ncrash\n",
        quick_open("b.txt"),
        quick_open("a.txt"),
        b.display(),
        quick_open("b.txt")
    );
    let (code, err, d) = run(&e, &s, &[&ws]);
    assert_eq!(code, CRASH, "{err}");
    let msg = d["modal"]["message"].as_str().unwrap_or("").to_string();
    assert!(msg.contains("'b.txt' is open with unsaved changes"), "asked at the commit: {}", d["modal"]);
    assert_eq!(d["modal"]["default"], "Cancel");
    let bd = d["docs"].as_array().into_iter().flatten().find(|x| x["path"].as_str().is_some_and(|p| p.ends_with("b.txt")) && x["text"].as_str().unwrap_or("").contains("B_UNSAVED"));
    assert!(bd.is_some_and(|x| x["dirty"] == true), "the dirty editor is still open: {}", d["docs"]);
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "b disk\n", "nothing written before the answer (Cancel)");
    assert!(e.journals_contain("B_UNSAVED"), "its unsaved work is protected");
}

/// Leftovers whose file is merely UNREACHABLE (its folder renamed / not mounted) are
/// never matched as "moved" to an identical file elsewhere; a MISSING one (deleted, its
/// folder there) is, with the true wording ("has the same contents"), as an undecided restore
/// whose original journal stays until the user decides.
#[test]
fn moved_restores_only_missing_files_and_keep_the_original_until_decided() {
    for case in ["unreachable", "missing"] {
        let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
        let old = e.ws.join("old");
        std::fs::create_dir_all(&old).unwrap();
        let f = old.join("a.txt");
        std::fs::write(&f, "the same base text\n").unwrap();
        let (code, _, _) = run(&e, &format!("settle\ntype MOVED_WORK_\n{FLUSH}\nsettle\ncrash\n"), &[&f.to_string_lossy()]);
        assert_eq!(code, CRASH);
        let old_dir = e.journals().join(ferrum::journal::dir_key_for_path(&f));
        assert!(old_dir.is_dir());
        // The same session had more recent work in 20 other documents: a.txt's leftover is
        // listed (not reopened at its old path) at the next start.
        let more = "cmd workbench.action.files.newUntitledFile\ntype u\n".repeat(ferrum::journal::AUTO_RESTORE_MAX);
        let (code, _, _) = run(&e, &format!("settle\nwait 50\n{more}{FLUSH}\nsettle\ncrash\n"), &[]);
        assert_eq!(code, CRASH);
        let elsewhere = match case {
            "unreachable" => {
                std::fs::rename(&old, e.ws.join("old2")).unwrap();
                e.ws.join("old2").join("a.txt")
            }
            _ => {
                std::fs::remove_file(&f).unwrap();
                let n = e.ws.join("new");
                std::fs::create_dir_all(&n).unwrap();
                std::fs::write(n.join("a.txt"), "the same base text\n").unwrap();
                n.join("a.txt")
            }
        };
        let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/scanDone == true\nwait 1500\nsettle\nDUMP\ncrash\n", &[&elsewhere.to_string_lossy()]);
        let here = d["docs"].as_array().into_iter().flatten().find(|x| x["path"].as_str() == Some(&*elsewhere.to_string_lossy())).cloned().unwrap_or(Value::Null);
        let t = toasts(&d);
        if case == "unreachable" {
            assert_eq!(here["dirty"], false, "an unreachable file's work is never applied elsewhere: {here} {t:?}");
            assert!(!t.iter().any(|x| x.contains("same contents") || x.contains("not there any more")), "{t:?}");
        } else {
            assert!(here["text"].as_str().unwrap_or("").contains("MOVED_WORK_"), "restored: {here} {t:?}");
            assert!(t.iter().any(|x| x.contains(&format!("This file has the same contents as the one the changes were made to ({})", f.display()))), "{t:?}");
            assert!(!t.iter().any(|x| x.contains("this file is the one they were made to")), "{t:?}");
            assert!(d["journal"]["undecided"].as_array().is_some_and(|a| !a.is_empty()), "an undecided restore: {}", d["journal"]);
        }
        assert!(std::fs::read_dir(&old_dir).into_iter().flatten().flatten().any(|x| x.path().extension().is_some_and(|x| x == "fjl")), "{case}: the original journal is kept until the user decides");
    }
}

/// An explicit save of an undecided restore from DAMAGED recovery
/// data is the Keep: the damaged original journal goes only once that save is durable — a
/// save that fails leaves it (and the user is told the save failed).
#[test]
fn keep_by_save_removes_the_damaged_original_only_after_a_durable_save() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let (code, _, _) = run(&e, &format!("settle\ntype FIRST_\n{FLUSH}\nsettle\ntype SECOND_\n{FLUSH}\nsettle\ncrash\n"), &[&fs]);
    assert_eq!(code, CRASH);
    let files = e.journal_files();
    assert_eq!(files.len(), 1, "{files:?}");
    let original = files[0].clone();
    let mut b = std::fs::read(&original).unwrap();
    let n = b.len();
    b[n - 6] ^= 0x40; // inside the last checkpoint: some of the last changes are lost
    std::fs::write(&original, &b).unwrap();
    // The save fails: the file's name is a folder now.
    let (_, _, d) = run(&e, &format!("settle\nwait-for 10000 /journal/restored >= 1\nsettle\nremove-file {fs}\nmkdir {fs}\nkey ctrl+s\nsettle\nwait 800\nsettle\nDUMP\ncrash\n"), &[&fs]);
    assert!(d["journal"]["restored"].as_array().is_some_and(|a| a.iter().any(|r| r["status"] == "Partial")), "a restore from damaged data: {}", d["journal"]["restored"]);
    assert!(f.is_dir(), "nothing was written");
    assert!(original.exists(), "the damaged original stays: the save that would have kept it failed");
    // The same with a save that works: once it is durable, the original goes.
    std::fs::remove_dir(&f).unwrap();
    std::fs::write(&f, "base\n").unwrap();
    let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/restored >= 1\nsettle\nkey ctrl+s\nsettle\nwait-for 10000 /docs/0/dirty == false\nwait 300\nsettle\nDUMP\ncrash\n", &[&fs]);
    assert!(std::fs::read_to_string(&f).unwrap().contains("FIRST_"), "saved: {}", d["docs"]);
    assert!(!original.exists(), "the durable save was the Keep: the damaged original went");
}

/// Damaged recovery data whose header cannot be read (it may belong to a remote or a
/// local file; nothing says which) is never presented as an "Untitled" document: it is
/// listed as an unknown file's damaged recovery data.
#[test]
fn unreadable_recovery_data_is_never_called_untitled() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let d = e.journals().join("0123456789abcdef0123456789abcdef");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("000000000000000a-0000.fjl"), b"\x07garbage that is not a journal header but holds bytes").unwrap();
    let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/scanDone == true\nsettle\nwait 500\nsettle\nDUMP\ncrash\n", &[]);
    let t = toasts(&d);
    assert!(!t.iter().any(|x| x.contains("Untitled")), "{t:?}");
    assert!(d["journal"]["leftoverTitles"].as_array().is_some_and(|a| a.iter().any(|x| x == "Unknown file")), "listed: {}", d["journal"]);
}

/// Usability (asserted): ordinary flows show no recovery prompt or toast.
/// edit -> save -> close -> reopen: nothing; crash -> Keep -> save -> close: the one restore
/// toast, and no recovery data left; Revert of an edited file: nothing but the revert.
#[test]
fn ordinary_flows_show_no_recovery_prompts() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let (_, _, d) = run(&e, "settle\ntype hello\nkey ctrl+s\nsettle\nwait-for 10000 /docs/0/dirty == false\nsettle\nkey ctrl+w\nsettle\nDUMP\n", &[&fs]);
    assert!(d["modal"].is_null() && toasts(&d).is_empty(), "(a) {} {:?}", d["modal"], toasts(&d));
    assert!(e.journal_files().is_empty(), "(a) no recovery data: {:?}", e.journal_files());
    let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/scanDone == true\nwait 500\nsettle\nDUMP\n", &[&fs]);
    assert!(d["modal"].is_null() && toasts(&d).is_empty(), "(a') reopen {:?}", toasts(&d));
    let (code, _, _) = run(&e, &format!("settle\ntype CRASHWORK\n{FLUSH}\nsettle\ncrash\n"), &[&fs]);
    assert_eq!(code, CRASH);
    let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/restored >= 1\nsettle\nclick-toast Keep\nsettle\nkey ctrl+s\nsettle\nwait-for 10000 /docs/0/dirty == false\nwait 300\nsettle\nkey ctrl+w\nsettle\nwait 300\nsettle\nDUMP\n", &[&fs]);
    let t = toasts(&d);
    assert!(t.iter().filter(|x| x.contains("previous session")).count() <= 1 && d["modal"].is_null(), "(b) {t:?}");
    assert!(std::fs::read_to_string(&f).unwrap().contains("CRASHWORK"));
    assert!(e.journal_files().is_empty(), "(b) no recovery data left: {:?}", e.journal_files());
    let (_, _, d) = run(&e, "settle\ntype EDIT\nsettle\ncmd workbench.action.files.revert\nwait-for 10000 /docs/0/dirty == false\nsettle\nkey ctrl+w\nsettle\nDUMP\n", &[&fs]);
    assert!(d["modal"].is_null() && toasts(&d).is_empty(), "(c) revert {} {:?}", d["modal"], toasts(&d));
    assert!(e.journal_files().is_empty(), "(c) {:?}", e.journal_files());
}
