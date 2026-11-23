//! End-to-end scenarios (the real `ferrum` binary in scripted
//! headless mode, private state folders only): each `defect_*` / `probe_*` scenario of the
//! review that showed a race between two operations on one document's file now asserts the
//! behaviour of the per-document operation lane ("Document operation
//! `cargo test -p ferrum --test journal_lane_e2e -- --test-threads=2`
#![cfg(unix)]

mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

const CRASH: i32 = ferrum::journal::faults::CRASH_EXIT;
const FLUSH: &str = "cmd workbench.test.journalFlush";
const RECOVER: &str = "settle\nwait-for 10000 /journal/scanDone == true\nsettle\nwait 800\nsettle\n";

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
    /// Files in the workspace folder (names) whose bytes contain `needle`.
    fn ws_files_containing(&self, needle: &str) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(&self.ws)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|f| std::fs::read(f.path()).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes())))
            .map(|f| f.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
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

fn read_dump(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap_or_default()).unwrap_or(Value::Null)
}

fn toasts(d: &Value) -> Vec<String> {
    d["toasts"].as_array().map(|a| a.iter().filter_map(|t| t["message"].as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn doc<'a>(d: &'a Value, suffix: &str) -> Option<&'a Value> {
    d["docs"].as_array()?.iter().find(|x| x["path"].as_str().is_some_and(|p| p.ends_with(suffix)))
}

/// A file large enough that its save is still being written when the next script steps run.
fn large_base() -> String {
    "a fairly long line of the file so the save takes a while to write\n".repeat(1_000_000)
}

/// Revert, then Save at once, with `files.insertFinalNewline` (a save participant). The
/// revert runs first on the lane (for the version pressed); THEN the save is prepared from
/// the reverted buffer: its participant adds the final newline to the REVERTED text. The
/// work the user asked to discard is never written; no "edited while it was being reverted".
#[test]
fn revert_then_save_with_a_save_participant_saves_the_reverted_text() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100, "files.insertFinalNewline": true}));
    let f = e.ws.join("mid.txt");
    let mut base: String = (0..230_000).map(|i| format!("line {i:07} of a file below the large-file size\n")).collect();
    base.push_str("no final newline");
    std::fs::write(&f, &base).unwrap();
    let s = format!("settle\nwait-for 20000 /active/loaded == true\nkey ctrl+home\ntype WORK_TO_DISCARD_\n{FLUSH}\nsettle\ncmd workbench.action.files.revert\nkey ctrl+s\nsettle\nwait-for 30000 /active/saving == false\nsettle\nwait 500\nsettle\nDUMP\ncrash\n");
    let (code, err, d) = run(&e, &s, &[f.to_str().unwrap()]);
    assert_eq!(code, CRASH, "{err}");
    let disk = std::fs::read_to_string(&f).unwrap();
    assert!(!disk.contains("WORK_TO_DISCARD_"), "the discarded work was written: starts {:?}", disk.chars().take(30).collect::<String>());
    assert_eq!(disk, format!("{base}\n"), "the reverted text, with the participant's final newline");
    assert_eq!(doc(&d, "mid.txt").map(|x| x["dirty"].clone()), Some(Value::Bool(false)), "clean");
    assert!(!toasts(&d).iter().any(|t| t.contains("was edited while it was being reverted")), "{:?}", toasts(&d));
}

/// Ctrl+S, type, Ctrl+S while the first save is still being written: the second save is
/// queued on the lane and prepared once the first finished — the file ends with the NEWEST
/// text and the document is clean (never the older text, never silently dirty).
#[test]
fn a_second_save_while_the_first_is_written_saves_the_newest_text() {
    for i in 0..3usize {
        let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
        let a = e.ws.join("a.txt");
        let base = "a fairly long line of the file so the save takes a while to write\n".repeat(400_000 + 100_000 * i);
        std::fs::write(&a, &base).unwrap();
        let s = format!("settle\nwait-for 30000 /active/loaded == true\ntype ONE_\n{FLUSH}\nkey ctrl+s\ntype TWO_\nkey ctrl+s\nsettle\nwait-for 30000 /active/saving == false\nsettle\nwait 300\nsettle\nDUMP\ncrash\n");
        let (code, err, d) = run(&e, &s, &[a.to_str().unwrap()]);
        assert_eq!(code, CRASH, "{err}");
        let disk = std::fs::read_to_string(&a).unwrap();
        assert!(disk.starts_with("ONE_TWO_"), "run {i}: the newest text was saved (starts {:?})", disk.chars().take(12).collect::<String>());
        assert_eq!(doc(&d, "a.txt").map(|x| x["dirty"].clone()), Some(Value::Bool(false)), "run {i}: clean");
    }
}

/// F1 (explorer): the user renames a.txt -> b.txt while its save is being written, and a
/// program writes a NEW a.txt right after. The rename of the file on disk waits for the
/// running save (the lane), so the save finishes writing a.txt first; the other program's
/// write then changes the file the document is bound to — it is never lost silently: either
/// it was written after the save (and the rename moved it), or the save noticed it and kept
/// its own text elsewhere. The typed work is never lost (a file or the recovery data).
#[test]
fn explorer_rename_and_a_new_file_at_the_old_name_lose_nothing() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let (a, b) = (e.ws.join("a.txt"), e.ws.join("b.txt"));
    std::fs::write(&a, large_base()).unwrap();
    let s = format!(
        "settle\nwait-for 30000 /active/loaded == true\ntype WORK_\n{FLUSH}\nkey ctrl+s\nexplorer-move {a} {b}\nwrite-file {a} THE USERS NEW FILE\\n\nsettle\nwait-for 30000 /active/saving == false\nsettle\nwait 500\nsettle\n{FLUSH}\nsettle\nDUMP\ncrash\n",
        a = a.display(),
        b = b.display()
    );
    let (code, err, d) = run(&e, &s, &[a.to_str().unwrap()]);
    assert_eq!(code, CRASH, "{err}");
    let new_kept = !e.ws_files_containing("THE USERS NEW FILE").is_empty();
    assert!(new_kept, "the other program's new file survives somewhere: {:?}", std::fs::read_dir(&e.ws).unwrap().flatten().map(|f| f.file_name()).collect::<Vec<_>>());
    let work = !e.ws_files_containing("WORK_").is_empty() || e.journals_contain("WORK_");
    assert!(work, "the typed work is in a file or in the recovery data");
    // A document is never "clean" while its file does not hold its text.
    if let Some(x) = d["docs"].as_array().and_then(|v| v.iter().find(|x| x["dirty"] == false && x["path"].is_string())) {
        let p = PathBuf::from(x["path"].as_str().unwrap());
        assert!(std::fs::read_to_string(&p).is_ok_and(|t| t.starts_with("WORK_")), "clean only with its text in its file: {}", p.display());
    }
}

/// F1 (the core): another program renames a.txt away while its save is being written and
/// creates a NEW a.txt. The save's final rename into place compares the identity checked at
/// prepare time: it never replaces the new a.txt. Its text is kept in a file next to it and
/// the user is told where; the document stays unsaved (and protected).
#[test]
fn a_save_never_replaces_a_file_created_at_its_name_by_someone_else() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let (a, b) = (e.ws.join("a.txt"), e.ws.join("b.txt"));
    std::fs::write(&a, large_base()).unwrap();
    let moved = e.root.join("moved.json");
    let s = format!(
        "settle\nwait-for 30000 /active/loaded == true\ntype WORK_\n{FLUSH}\nkey ctrl+s\nfs-rename {a} {b}\nwrite-file {a} THE USERS NEW FILE\\n\ndump-state {}\nsettle\nwait-for 30000 /active/saving == false\nsettle\nwait 500\nsettle\nDUMP\ncrash\n",
        moved.display(),
        a = a.display(),
        b = b.display()
    );
    let (code, err, d) = run(&e, &s, &[a.to_str().unwrap()]);
    assert_eq!(code, CRASH, "{err}");
    assert_eq!(read_dump(&moved)["active"]["saving"], true, "the rename and the new file landed while the save was being written");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "THE USERS NEW FILE\n", "the new a.txt was not replaced");
    let kept = e.ws_files_containing("WORK_");
    assert!(!kept.is_empty() || e.journals_contain("WORK_"), "the saved text is kept somewhere");
    assert_eq!(doc(&d, "a.txt").map(|x| x["dirty"].clone()), Some(Value::Bool(true)), "not clean: a.txt does not hold its text");
    assert!(e.journals_contain("WORK_"), "its recovery data stays");
    let told: Vec<String> = toasts(&d).into_iter().filter(|t| t.contains("changed on disk while it was being saved")).collect();
    // (On a loaded machine the save's worker may get to its first check only after the other
    // program was done — nothing written yet: then the user is ASKED, the usual "changed on
    // disk" question, instead of told afterwards. Either way exactly once.)
    let asked = d["modal"]["message"].as_str().is_some_and(|m| m.contains("has changed on disk since you opened it"));
    assert_eq!(told.len() + usize::from(asked), 1, "told (or asked) once: {:?} modal {:?}", toasts(&d), d["modal"]["message"]);
}

/// Two explorer renames while one save is written (a.txt -> b.txt -> c.txt): the moves
/// wait for the save and compose (a -> c); the document ends bound to c.txt, which holds
/// its text, and is clean.
#[test]
fn two_renames_during_one_save_end_at_the_last_name() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let (a, b, c) = (e.ws.join("a.txt"), e.ws.join("b.txt"), e.ws.join("c.txt"));
    std::fs::write(&a, large_base()).unwrap();
    let s = format!(
        "settle\nwait-for 30000 /active/loaded == true\ntype WORK_\n{FLUSH}\nkey ctrl+s\nexplorer-move {a} {b}\nexplorer-move {b} {c}\nsettle\nwait-for 30000 /active/saving == false\nsettle\nwait 500\nsettle\nDUMP\ncrash\n",
        a = a.display(),
        b = b.display(),
        c = c.display()
    );
    let (code, err, d) = run(&e, &s, &[a.to_str().unwrap()]);
    assert_eq!(code, CRASH, "{err}");
    assert!(d["active"]["path"].as_str().is_some_and(|p| p.ends_with("c.txt")), "bound to c.txt: {}", d["active"]["path"]);
    assert!(!a.exists() && !b.exists(), "a.txt and b.txt are gone");
    assert!(std::fs::read_to_string(&c).unwrap().starts_with("WORK_"), "c.txt holds the saved text");
    assert_eq!(doc(&d, "c.txt").map(|x| x["dirty"].clone()), Some(Value::Bool(false)), "clean at c.txt");
}

/// The file is rewritten by another program faster than it can be read; the document has
/// unsaved typing and the user presses Ctrl+S. Each re-read is one lane operation that runs
/// to completion (the first one tells the user the file changed: answered "Keep My
/// Changes" here), and the explicit save takes priority over the re-reads queued after it:
/// it runs — its conflict check asks in the normal "changed on disk" way — instead of
/// waiting silently behind reads that never settle.
#[test]
fn a_save_is_not_starved_by_a_file_rewritten_continuously() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("busy.txt");
    std::fs::write(&f, "a line of a file another program keeps rewriting while it is open\n".repeat(600_000)).unwrap();
    let started = e.root.join("started");
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (f2, st2, stop2) = (f.clone(), started.clone(), stop.clone());
    // Another program: rewrites the first bytes of the file over and over (each write is an
    // external change; reading the whole file takes longer than the next one comes).
    let writer = std::thread::spawn(move || {
        use std::io::{Seek, SeekFrom, Write};
        let mut n = 0u64;
        while !stop2.load(std::sync::atomic::Ordering::SeqCst) {
            if st2.exists()
                && let Ok(mut h) = std::fs::OpenOptions::new().write(true).open(&f2)
            {
                n += 1;
                let _ = h.seek(SeekFrom::Start(0));
                let _ = write!(h, "{n:08}");
                let _ = h.sync_data();
            }
            std::thread::yield_now();
        }
    });
    let s = format!(
        "settle\nwait-for 30000 /active/loaded == true\nkey ctrl+end\ntype TYPED_\nwrite-file {} go\nwait-for 20000 /active/conflict == true\nkey ctrl+s\nwait 3000\nDUMP\ncrash\n",
        started.display()
    );
    let (code, err, d) = run(&e, &s, &[f.to_str().unwrap()]);
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = writer.join();
    assert_eq!(code, CRASH, "{err}");
    let disk = std::fs::read_to_string(&f).unwrap_or_default();
    let mut modals: Vec<String> = d["modalQueue"].as_array().map(|a| a.iter().filter_map(|m| m.as_str().map(str::to_string)).collect()).unwrap_or_default();
    if let Some(m) = d["modal"]["message"].as_str() {
        modals.push(m.to_string());
    }
    let save_asked = modals.iter().any(|m| m.contains("has changed on disk since you opened it"));
    assert!(disk.contains("TYPED_") || save_asked, "the save ran or asked; modals {modals:?}, toasts {:?}", toasts(&d));
}

/// An Untitled document typed into and emptied again (select all, delete) is not
/// "unsaved" (no close prompt, as in VS Code), but its recovery data stays while it has
/// history in this session: after a crash it comes back quietly — empty, with the typed
/// text one Undo away.
#[test]
fn an_emptied_untitled_comes_back_after_a_crash_with_its_history() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let lines: String = (0..500).map(|i| format!("line {i} of a scratch buffer\\n")).collect();
    let (code, err, d) = run(&e, &format!("settle\ncmd workbench.action.files.newUntitledFile\ntype {lines}\n{FLUSH}\nkey ctrl+a\nkey backspace\n{FLUSH}\nsettle\nDUMP\ncrash\n"), &[]);
    assert_eq!(code, CRASH, "{err}");
    assert!(d["docs"].as_array().unwrap().iter().all(|x| x["dirty"] == false), "not unsaved: {}", d["docs"]);
    assert!(e.journals_contain("line 499 of a scratch buffer"), "its recovery data stays while it has history");
    let (_, _, d) = run(&e, &format!("{RECOVER}DUMP\nkey ctrl+z\nsettle\ndump-state {}\ncrash\n", e.root.join("undone.json").display()), &[]);
    assert!(d["modal"].is_null(), "no prompt: {}", d["modal"]);
    let u = read_dump(&e.root.join("undone.json"));
    let text = u["active"]["text"].as_str().or_else(|| u["docs"].as_array().and_then(|a| a.iter().find_map(|x| x["text"].as_str()))).unwrap_or("");
    assert!(text.contains("line 499 of a scratch buffer"), "restored with its history (undo brings the text back): {:?}", text.chars().take(60).collect::<String>());
}

/// The close prompt of an opened recovered copy says it is a recovered copy and that its
/// recovery data is deleted by Don't Save; Don't Save is not the default.
#[test]
fn the_close_prompt_of_a_recovered_copy_names_it_and_its_recovery_data() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let (c, err, _) = run(&e, &format!("settle\ntype RECOVER_ME_\n{FLUSH}\nsettle\nwait 300\ncrash\n"), &[&fs]);
    assert_eq!(c, CRASH, "{err}");
    // The file changes on disk: the next start offers the work as a copy.
    std::fs::write(&f, "changed by git checkout\n").unwrap();
    let (_, _, d) = run(&e, &format!("{RECOVER}click-toast Open Recovered Copy\nsettle\nwait 300\nkey ctrl+w\nsettle\nDUMP\ncrash\n"), &[&fs]);
    let detail = d["modal"]["detail"].as_str().unwrap_or("");
    assert!(detail.contains("recovered copy") && detail.contains("recovery data"), "names the copy and its recovery data: {detail:?}");
    assert_ne!(d["modal"]["default"], "Don't Save", "{}", d["modal"]);
    assert!(d["modal"]["irreversible"].as_array().is_some_and(|a| a.iter().any(|b| b == "Don't Save")), "{}", d["modal"]);
}

/// Close / quit drain the lane: closing an editor while a save of its document is running or
/// queued waits for that save (never abandons it), then closes.
#[test]
fn closing_an_editor_waits_for_its_save() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let held = e.root.join("held.json");
    let s = format!(
        "settle\ntype WORK_\n{FLUSH}\ncmd workbench.test.holdSaves\nkey ctrl+s\nkey ctrl+w\nsettle\ndump-state {}\ncmd workbench.test.resumeSaves\nsettle\nwait-for 10000 /tabs == []\nsettle\nDUMP\ncrash\n",
        held.display()
    );
    let (code, err, d) = run(&e, &s, &[f.to_str().unwrap()]);
    assert_eq!(code, CRASH, "{err}");
    let h = read_dump(&held);
    assert!(h["modal"].is_null(), "no prompt: the close waits for the save: {}", h["modal"]);
    assert!(doc(&h, "a.txt").is_some(), "still open while its save has not run");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "WORK_base\n", "the save ran");
    assert!(doc(&d, "a.txt").is_none(), "then the editor closed: {}", d["docs"]);
    assert!(e.journal_files().is_empty(), "saved: no recovery data left: {:?}", e.journal_files());
}

/// Quit with Save All cannot hang on a lane whose head is stuck: after the bound it says
/// what is still being written and offers Wait (default) / Quit Anyway; quitting anyway
/// loses nothing — the work is offered at the next start.
#[test]
fn a_quit_waiting_for_a_stuck_save_offers_wait_or_quit_anyway() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let fs = f.to_string_lossy().into_owned();
    let asked = e.root.join("asked.json");
    // (The save is held at the head of the lane: it never finishes.)
    let s = format!(
        "settle\ntype WORK_\n{FLUSH}\ncmd workbench.test.holdSaves\ncmd workbench.action.quit\nadvance 500\nassert-state /modal/selected \"Save All\"\nkey enter\nsettle\nwait 4500\nsettle\nadvance 600\ndump-state {}\nkey right\nassert-state /modal/selected \"Quit Anyway\"\nkey enter\nsettle\n",
        asked.display()
    );
    let (code, err, _) = run(&e, &s, &[&fs]);
    assert_eq!(code, 0, "quit: {err}");
    let a = read_dump(&asked);
    assert_eq!(a["modal"]["message"], "Still saving 1 file.", "{}", a["modal"]);
    assert!(a["modal"]["detail"].as_str().is_some_and(|d| d.contains("a.txt") && d.contains("recovery data")), "{}", a["modal"]["detail"]);
    assert_eq!(a["modal"]["default"], "Wait");
    assert_eq!(a["modal"]["selected"], "Wait");
    assert!(a["modal"]["irreversible"].as_array().is_some_and(|x| x.iter().any(|b| b == "Quit Anyway")), "{}", a["modal"]);
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "base\n", "nothing was written");
    assert!(e.journals_contain("WORK_"), "the unsaved work stays in the recovery data");
    let (_, _, d) = run(&e, &format!("{RECOVER}DUMP\ncrash\n"), &[&fs]);
    assert!(d["active"]["text"].as_str().is_some_and(|t| t.starts_with("WORK_")) || doc(&d, "a.txt").is_some_and(|x| x["dirty"] == true), "restored at the next start: {}", d["active"]);
}

/// "Don't Save" at quit is recorded durably before the journals go.
/// A journal the decision record names — still there because the process ended before the
/// writer removed it — is removed by the next start, never offered (nor shown as damaged).
/// A record that does not match (another salt) removes nothing.
#[test]
fn a_recorded_quit_decision_is_applied_by_the_next_start() {
    for matching in [true, false] {
        let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
        let f = e.ws.join("a.txt");
        std::fs::write(&f, "base\n").unwrap();
        let fs = f.to_string_lossy().into_owned();
        let (c, err, _) = run(&e, &format!("settle\ntype DISCARDED_\n{FLUSH}\nsettle\nwait 300\ncrash\n"), &[&fs]);
        assert_eq!(c, CRASH, "{err}");
        let files = e.journal_files();
        assert_eq!(files.len(), 1, "{files:?}");
        let salt = ferrum_text::oplog::JournalReader::new(std::io::BufReader::new(std::fs::File::open(&files[0]).unwrap()), 1 << 20).header().unwrap().salt;
        let rec = e.journals().join("decided-1-1.fjd");
        std::fs::write(&rec, format!("v1 {:016x} {}\n", if matching { salt } else { salt ^ 1 }, files[0].display())).unwrap();
        let (_, _, d) = run(&e, &format!("{RECOVER}DUMP\ncrash\n"), &[]);
        if matching {
            assert!(e.journal_files().is_empty(), "the discarded journal was removed: {:?}", e.journal_files());
            assert!(toasts(&d).is_empty() && d["modal"].is_null(), "nothing offered: {:?}", toasts(&d));
            assert!(!rec.exists(), "the record is used up");
        } else {
            assert!(e.journals_contain("DISCARDED_"), "another journal at that name is never removed by the record");
        }
    }
}

/// Idle cost with a lane that holds a queued operation behind one that does not finish:
/// event-driven — no polling, no wakeups, no fsyncs while nothing happens. (One one-shot
/// timer shows the long-running operation in the status bar after 0.8 s; nothing recurs.)
#[test]
fn a_lane_with_a_queued_operation_behind_a_slow_one_costs_nothing_while_idle() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let (a, b) = (e.root.join("idle-a.json"), e.root.join("idle-b.json"));
    let s = format!(
        "settle\ntype WORK_\n{FLUSH}\nsettle\ncmd workbench.test.holdSaves\nkey ctrl+s\ncmd workbench.action.files.revert\nkey ctrl+s\nsettle\nwait 1200\nsettle\ndump-state {}\nwait 4000\ndump-state {}\ncrash\n",
        a.display(),
        b.display()
    );
    let (code, err, _) = run(&e, &s, &[f.to_str().unwrap()]);
    assert_eq!(code, CRASH, "{err}");
    let (a, b) = (read_dump(&a), read_dump(&b));
    assert_eq!(a["active"]["saving"], true, "a save is at the head (held), a revert and a save wait behind it");
    assert!(a["status"].as_array().is_some_and(|x| x.iter().any(|t| t.as_str().is_some_and(|t| t.contains("Saving 'a.txt'")))), "shown in the status bar: {}", a["status"]);
    assert_eq!(a["wakes"], b["wakes"], "no wakeups in 4 s");
    assert_eq!(a["redraws"], b["redraws"], "no redraws");
    assert_eq!(a["journal"]["fsyncs"], b["journal"]["fsyncs"], "no fsyncs");
    assert_eq!(b["timers"], json!([]), "no timer left armed: {}", b["timers"]);
}

/// Ordinary use (and the sequences the lane orders): no recovery prompt,
/// no notification, nothing unsaved and no recovery data left behind.
#[test]
fn ordinary_sessions_leave_no_prompt_toast_or_leftover() {
    let end = "settle\nwait 1500\nsettle\nDUMP\ncrash\n";
    let mut rows = Vec::new();
    let mut bad = Vec::new();
    let mut report = |name: &str, e: &Env, code: i32, d: &Value, err: &str| {
        let t = toasts(d);
        let dirty = d["docs"].as_array().map_or(0, |a| a.iter().filter(|x| x["dirty"] == true).count());
        let row = format!("{name}: exit {code} modal={} toasts={t:?} dirty={dirty} journal_files={}{}", if d["modal"].is_null() { "none".to_string() } else { d["modal"]["message"].to_string() }, e.journal_files().len(), if d.is_null() { format!(" NO DUMP {}", err.chars().take(200).collect::<String>()) } else { String::new() });
        if d.is_null() || !d["modal"].is_null() || !t.is_empty() || dirty != 0 || !e.journal_files().is_empty() {
            bad.push(row.clone());
        }
        rows.push(row);
    };
    {
        let e = env(json!({}));
        let (a, b) = (e.ws.join("a.txt"), e.ws.join("b.txt"));
        std::fs::write(&a, "base\n").unwrap();
        let (c, err, d) = run(&e, &format!("settle\nexplorer-move {} {}\nsettle\nwait 500\ntype edit\nkey ctrl+s\nsettle\nwait 600\n{end}", a.display(), b.display()), &[a.to_str().unwrap()]);
        report("rename-idle-clean-then-edit-save", &e, c, &d, &err);
    }
    {
        let e = env(json!({}));
        let (a, b) = (e.ws.join("a.txt"), e.ws.join("b.txt"));
        std::fs::write(&a, "base\n").unwrap();
        let (c, err, d) = run(&e, &format!("settle\ntype dirty\n{FLUSH}\nsettle\nexplorer-move {} {}\nsettle\nwait 500\nkey ctrl+s\nsettle\nwait 600\n{end}", a.display(), b.display()), &[a.to_str().unwrap()]);
        report("rename-idle-dirty-then-save", &e, c, &d, &err);
    }
    {
        let e = env(json!({"files.autoSave": "onWindowChange"}));
        let files: Vec<String> = (0..5)
            .map(|i| {
                let p = e.ws.join(format!("f{i}.txt"));
                std::fs::write(&p, "x\n").unwrap();
                p.to_string_lossy().into_owned()
            })
            .collect();
        let a: Vec<&str> = files.iter().map(String::as_str).collect();
        let (c, err, d) = run(&e, &format!("settle\ntype one\nblur\nsettle\nwait 300\nfocus\ncmd workbench.action.files.saveAll\nsettle\nwait 500\nblur\nwait 200\nfocus\nsettle\n{end}"), &a);
        report("onWindowChange+saveAll", &e, c, &d, &err);
    }
    {
        let e = env(json!({"editor.formatOnSave": true, "ferrum.lsp.servers": {"rust": {"command": env!("CARGO_BIN_EXE_ferrum-fake-lsp"), "args": []}}}));
        ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &e.ws, true).unwrap();
        let fake = e.root.join("fake.json");
        std::fs::write(&fake, json!({"responses": {"textDocument/formatting": {"result": [{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "// f\n"}], "delay_ms": 300}}}).to_string()).unwrap();
        let m = e.ws.join("main.rs");
        std::fs::write(&m, "fn main() {}\n").unwrap();
        let (sp, dump) = script_path(&e, &format!("settle\nwait 1500\ntype x\nkey ctrl+s\nsettle\nwait 2000\nsettle\nkey ctrl+w\n{end}"));
        let out = common::output(cmd(&e, &sp, &[m.to_str().unwrap()]).env("FERRUM_FAKE_LSP", &fake));
        report("format-on-save", &e, out.status.code().unwrap_or(-1), &read_dump(&dump), &String::from_utf8_lossy(&out.stderr));
    }
    {
        // Two windows on one folder, each editing its own file, saving, one closing its file.
        let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
        let (a, b) = (e.ws.join("a.txt"), e.ws.join("b.txt"));
        std::fs::write(&a, "a\n").unwrap();
        std::fs::write(&b, "b\n").unwrap();
        let (sa, da) = script_path(&e, &format!("settle\ntype A1\nwait 400\nkey ctrl+s\nsettle\ntype A2\nwait 400\nkey ctrl+s\nsettle\nwait 2500\n{end}"));
        let (sb, db) = script_path(&e, &format!("settle\nwait 200\ntype B1\nwait 300\nkey ctrl+s\nsettle\nwait 300\nkey ctrl+w\nsettle\nwait 2500\n{end}"));
        let ca = cmd(&e, &sa, &[e.ws.to_str().unwrap(), a.to_str().unwrap()]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
        let cb = cmd(&e, &sb, &[e.ws.to_str().unwrap(), b.to_str().unwrap()]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
        let (ra, rb) = (ca.unwrap().wait().map(|s| s.code().unwrap_or(-1)).unwrap_or(-1), cb.unwrap().wait().map(|s| s.code().unwrap_or(-1)).unwrap_or(-1));
        report("two-windows-A", &e, ra, &read_dump(&da), "");
        report("two-windows-B", &e, rb, &read_dump(&db), "");
        let (c, err, d) = run(&e, &format!("{RECOVER}{end}"), &[e.ws.to_str().unwrap()]);
        report("two-windows-then-restart", &e, c, &d, &err);
    }
    // The sequences the lane orders.
    {
        let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
        let a = e.ws.join("a.txt");
        std::fs::write(&a, large_base()).unwrap();
        let (c, err, d) = run(&e, &format!("settle\nwait-for 30000 /active/loaded == true\ntype ONE_\nkey ctrl+s\ntype TWO_\nkey ctrl+s\ntype THREE_\nkey ctrl+s\nsettle\nwait-for 60000 /active/saving == false\n{end}"), &[a.to_str().unwrap()]);
        report("save-type-save-type-save (large file)", &e, c, &d, &err);
        assert!(std::fs::read_to_string(&a).unwrap().starts_with("ONE_TWO_THREE_"));
    }
    {
        let e = env(json!({"ferrum.journal.flushIntervalMs": 100, "files.insertFinalNewline": true, "files.trimTrailingWhitespace": true}));
        let a = e.ws.join("a.txt");
        std::fs::write(&a, "base  \nno newline").unwrap();
        let (c, err, d) = run(&e, &format!("settle\ntype work\n{FLUSH}\ncmd workbench.action.files.revert\nkey ctrl+s\nsettle\nwait 500\ntype more\nkey ctrl+s\ncmd workbench.action.files.revert\nsettle\n{end}"), &[a.to_str().unwrap()]);
        report("revert-save-participants, save-revert", &e, c, &d, &err);
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "morebase\nno newline\n");
    }
    {
        let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
        let (a, b, c2) = (e.ws.join("a.txt"), e.ws.join("b.txt"), e.ws.join("c.txt"));
        std::fs::write(&a, large_base()).unwrap();
        let (c, err, d) = run(
            &e,
            &format!("settle\nwait-for 30000 /active/loaded == true\ntype ONE_\nkey ctrl+s\nexplorer-move {} {}\ntype TWO_\nkey ctrl+s\nexplorer-move {} {}\nsettle\nwait-for 60000 /active/saving == false\n{end}", a.display(), b.display(), b.display(), c2.display()),
            &[a.to_str().unwrap()],
        );
        report("save-rename-type-save-rename (large file)", &e, c, &d, &err);
        assert!(std::fs::read_to_string(&c2).unwrap().starts_with("ONE_TWO_") && !a.exists() && !b.exists());
    }
    {
        let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
        let a = e.ws.join("a.txt");
        std::fs::write(&a, "base\n").unwrap();
        let (c, err, d) = run(&e, &format!("settle\ntype work\nkey ctrl+s\nkey ctrl+w\nsettle\ncmd workbench.action.files.newUntitledFile\ntype scratch\nkey ctrl+a\nkey backspace\nkey ctrl+w\nsettle\n{end}"), &[a.to_str().unwrap()]);
        report("save-and-close, emptied-untitled-closed", &e, c, &d, &err);
    }
    for r in &rows {
        eprintln!("{r}");
    }
    assert!(bad.is_empty(), "ordinary use left a prompt / toast / unsaved document / recovery data:\n{}", bad.join("\n"));
}

/// Quit latency (prints): from the answer of the quit prompt to the process exit, with 50
/// small dirty documents and with one 100 MB dirty document — "Don't Save" and "Save All".
/// `cargo test --release -p ferrum --test journal_lane_e2e probe_quit -- --ignored --nocapture`
#[test]
#[ignore]
fn probe_quit_latency() {
    let line = "0123456789abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrs\n";
    for save_all in [false, true] {
        for (name, n, rep) in [("50 x small", 50usize, 20usize), ("1 x 100 MB", 1, 1_000_000)] {
            let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
            let files: Vec<String> = (0..n)
                .map(|i| {
                    let p = e.ws.join(format!("f{i}.txt"));
                    std::fs::write(&p, line.repeat(rep)).unwrap();
                    p.to_string_lossy().into_owned()
                })
                .collect();
            let a: Vec<&str> = files.iter().map(String::as_str).collect();
            let edits: String = (0..n).map(|_| "type X\ncmd workbench.action.nextEditor\n".to_string()).collect();
            let mark = e.root.join("pressed.json");
            let press = if save_all { "" } else { "key right\n" };
            let s = format!("settle\nwait-for 60000 /active/loaded == true\nsettle\nwait 1500\n{edits}{FLUSH}\nsettle\nwait 500\ncmd workbench.action.quit\nsettle\nadvance 500\n{press}dump-state {}\nkey enter\nsettle\nwait 200\nsettle\n", mark.display());
            let (sp, _) = script_path(&e, &s);
            let mut child = cmd(&e, &sp, &a).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
            let t0 = std::time::Instant::now();
            while !mark.exists() && t0.elapsed().as_secs() < 120 {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            let t1 = std::time::Instant::now();
            let code = child.wait().map(|s| s.code().unwrap_or(-1)).unwrap_or(-1);
            let ms = t1.elapsed().as_millis();
            let saved = files.iter().filter(|f| std::fs::read_to_string(f).is_ok_and(|t| t.starts_with('X'))).count();
            eprintln!("quit, {}: {name}: exit {code}, {ms} ms from the answer to the exit; files saved {saved}/{n}; journal files left {}", if save_all { "Save All" } else { "Don't Save" }, e.journal_files().len());
        }
    }
}
