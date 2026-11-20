//! End-to-end scenarios (the real `ferrum` binary in scripted
//! headless mode, private state folders only): each `defect_*` scenario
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
