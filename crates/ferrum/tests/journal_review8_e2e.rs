//! End-to-end scenarios, written inverted (the real
//! `ferrum` binary in scripted headless mode, private config AND state folders): each
//! asserts the correct behaviour. They failed on the
//! tree before the fixes.
//! `cargo test -p ferrum --test journal_review8_e2e -- --test-threads=2`
#![cfg(unix)]

mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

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
    fn ls(&self) -> Vec<String> {
        let mut v = Vec::new();
        fn walk(d: &Path, base: &Path, v: &mut Vec<String>) {
            for f in std::fs::read_dir(d).into_iter().flatten().flatten() {
                let p = f.path();
                if p.is_dir() {
                    walk(&p, base, v);
                } else {
                    v.push(p.strip_prefix(base).unwrap().to_string_lossy().into_owned());
                }
            }
        }
        walk(&self.ws, &self.ws, &mut v);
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
    // (`FERRUM_TEST_BIN`: run the scenarios against another build — how they were seen to
    // fail on the tree the review looked at.)
    let mut c = Command::new(std::env::var_os("FERRUM_TEST_BIN").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_ferrum"))));
    c.arg("--no-render").arg("--script").arg(sp).args(args).env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", e.cfg.join("state")).env("FERRUM_LOG", "warn");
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

fn modals(d: &Value) -> Vec<String> {
    let mut v: Vec<String> = d["modalQueue"].as_array().map(|a| a.iter().filter_map(|m| m.as_str().map(str::to_string)).collect()).unwrap_or_default();
    if let Some(m) = d["modal"]["message"].as_str() {
        v.insert(0, m.to_string());
    }
    v
}

fn rd(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap_or_default()).unwrap_or(Value::Null)
}

fn short(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn brief(d: &Value, suffix: &str) -> String {
    let x = doc(d, suffix);
    format!(
        "[{suffix}: path={} dirty={} deleted={} v={} text={:?} | modals={:?} toasts={:?} lane={}]",
        x.map(|x| x["path"].to_string()).unwrap_or_default(),
        x.map(|x| x["dirty"].to_string()).unwrap_or_default(),
        x.map(|x| x["deleted"].to_string()).unwrap_or_default(),
        x.map(|x| x["version"].to_string()).unwrap_or_default(),
        x.and_then(|x| x["text"].as_str()).map(|t| short(t, 40)),
        modals(d),
        toasts(d).iter().map(|t| short(t, 150)).collect::<Vec<_>>(),
        d["statusById"]["status.lane"]
    )
}

fn big(lines: usize) -> String {
    "a fairly long line of the file so the save takes a while to write\n".repeat(lines)
}

fn conflict_wait() -> &'static str {
    "wait-for 20000 /active/conflict == true\nsettle\n"
}

/// A program that watches the file and writes it the moment Ferrum's save renamed its
/// temp file into place (0–50 ms later). The document must never end "clean" over that
/// program's text, and the next Save must never replace it without the user having seen it.
#[test]
fn a_tool_writing_right_after_the_rename_is_never_overwritten_silently() {
    use std::os::unix::fs::MetadataExt;
    for (i, delay_ms) in [0u64, 0, 1, 1, 2, 5, 10, 20].into_iter().enumerate() {
        let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
        let a = e.ws.join("a.txt");
        std::fs::write(&a, "base\n").unwrap();
        let ino0 = std::fs::metadata(&a).unwrap().ino();
        let d1 = e.root.join("d1.json");
        let (sp, dump) = script_path(&e, &format!("settle\nwait-for 10000 /active/loaded == true\ntype x\nwait 300\nkey ctrl+s\nwait 2500\nsettle\ndump-state {}\ntype y\nkey ctrl+s\nsettle\nwait 1200\nsettle\nDUMP\ncrash\n", d1.display()));
        let mut child = cmd(&e, &sp, &[a.to_str().unwrap()]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
        let t0 = std::time::Instant::now();
        let mut wrote = false;
        while t0.elapsed() < std::time::Duration::from_secs(20) {
            if std::fs::metadata(&a).map(|m| m.ino()).unwrap_or(ino0) != ino0 {
                if delay_ms > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                }
                std::fs::write(&a, "WRITTEN BY A WATCHING TOOL\n").unwrap();
                wrote = true;
                break;
            }
            std::hint::spin_loop();
        }
        let _ = child.wait();
        assert!(wrote, "run {i}: the save never renamed its file into place");
        let (x, d) = (rd(&d1), rd(&dump));
        let disk = std::fs::read_to_string(&a).unwrap_or_default();
        let asked = modals(&d).iter().chain(modals(&x).iter()).any(|m| m.contains("changed on disk"));
        // Either the tool's text was shown (reloaded) and the user's next save is on top of
        // it, or the save asked: never the tool's text gone without a question.
        assert!(disk.contains("WRITTEN BY A WATCHING TOOL") || asked, "run {i} (tool reacts after {delay_ms} ms): the tool's text was replaced silently: after the save {}; at the end {}; disk {disk:?}", brief(&x, "a.txt"), brief(&d, "a.txt"));
        // After the first save settled, a document shown clean shows the file.
        if let Some(v) = doc(&x, "a.txt")
            && v["dirty"] == json!(false)
        {
            assert_eq!(v["text"].as_str(), Some("WRITTEN BY A WATCHING TOOL\n"), "run {i}: clean, but not the file's text");
        }
    }
}

/// Type; another program changes the file; (no dialog: the editor keeps the changes);
/// Undo back to the saved state — the document is then a clean document with a pending
/// external change and shows the file; Revert File too; a later Save is on top of what the
/// user saw, never silently over text they did not see.
#[test]
fn keep_undo_revert_then_save() {
    for mode in ["revert-command", "no-revert"] {
        let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
        let a = e.ws.join("a.txt");
        std::fs::write(&a, "base\n").unwrap();
        let (d1, d2) = (e.root.join("d1.json"), e.root.join("d2.json"));
        let revert = if mode == "revert-command" { "cmd workbench.action.files.revert\n" } else { "" };
        let s = format!(
            "settle\nwait-for 10000 /active/loaded == true\ntype x\nsettle\nwait 50\nwrite-file {a} EXTERNAL TEXT\\n\n{}dump-state {}\nkey ctrl+z\nsettle\n{revert}settle\nwait 800\nsettle\ndump-state {}\ntype y\nkey ctrl+s\nsettle\nwait 1200\nsettle\nDUMP\ncrash\n",
            conflict_wait(),
            d1.display(),
            d2.display(),
            a = a.display()
        );
        let (_code, _err, d) = run(&e, &s, &[a.to_str().unwrap()]);
        let (x1, x2) = (rd(&d1), rd(&d2));
        // The external change is a notification, never a dialog.
        assert!(modals(&x1).is_empty(), "{mode}: a dialog appeared without a user action: {:?}", modals(&x1));
        assert!(toasts(&x1).iter().any(|t| t.contains("has changed on disk")), "{mode}: the user is told: {:?}", toasts(&x1));
        assert_eq!(doc(&x1, "a.txt").and_then(|v| v["text"].as_str()), Some("xbase\n"), "{mode}: the user's edits are kept");
        // After Undo (and Revert File): the editor shows the file.
        let v = doc(&x2, "a.txt").expect("a.txt");
        assert_eq!((v["text"].as_str(), &v["dirty"]), (Some("EXTERNAL TEXT\n"), &json!(false)), "{mode}: after Undo{} the editor shows the file: {}", if revert.is_empty() { "" } else { " + Revert File" }, brief(&x2, "a.txt"));
        // type y + Save: on top of the text the user saw; no question needed.
        assert!(modals(&d).is_empty(), "{mode}: {:?}", modals(&d));
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "yEXTERNAL TEXT\n", "{mode}: {}", brief(&d, "a.txt"));
        assert_eq!(doc(&d, "a.txt").map(|v| v["dirty"].clone()), Some(json!(false)));
    }
}

/// Cancel Pending File Operations while a large save is being written. Either the
/// write was stopped at its commit gate — "not saved", the file untouched, nothing left in
/// the folder — or it was past its point of no return and is reported as saved. Never "not
/// saved" with the text on disk; the next Save works without a false "changed on disk".
#[test]
fn cancel_during_a_write_is_exact() {
    for wait in [0u64, 2, 10, 40] {
        let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
        let a = e.ws.join("a.txt");
        std::fs::write(&a, big(600_000)).unwrap();
        let d3 = e.root.join("d3.json");
        let s = format!(
            "settle\nwait-for 30000 /active/loaded == true\ntype WORK_\n{FLUSH}\nkey ctrl+s\nwait {wait}\ncmd workbench.action.files.cancelPendingOperations\nsettle\nwait 3000\nsettle\ndump-state {}\nkey ctrl+s\nsettle\nwait 3000\nsettle\nDUMP\ncrash\n",
            d3.display()
        );
        let (_code, _err, d) = run(&e, &s, &[a.to_str().unwrap()]);
        let x = rd(&d3);
        let told_not_saved = toasts(&x).iter().any(|t| t.contains("not saved"));
        let dirty = x["active"]["dirty"] == json!(true);
        // (The second Save has run by now; the first dump tells what the cancel did.)
        assert_eq!(told_not_saved, dirty, "wait {wait}: 'not saved' said = {told_not_saved}, document dirty = {dirty}: {:?}", toasts(&x));
        assert!(modals(&x).is_empty(), "wait {wait}: {:?}", modals(&x));
        // The second Save: everything saved, nothing asked, nothing left behind.
        assert!(std::fs::read_to_string(&a).unwrap().starts_with("WORK_a fairly"), "wait {wait}");
        assert_eq!(d["active"]["dirty"], json!(false), "wait {wait}: {:?} {:?}", modals(&d), toasts(&d));
        assert!(modals(&d).is_empty(), "wait {wait}: a false 'changed on disk': {:?}", modals(&d));
        assert_eq!(e.ls(), ["a.txt"], "wait {wait}: nothing is left in the folder");
    }
}

/// Cancel during a write, type, save again at once: the newest text ends on disk,
/// the document clean, no question, no file left behind.
#[test]
fn cancel_then_type_and_save_at_once() {
    for i in 0..6usize {
        let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
        let a = e.ws.join("a.txt");
        std::fs::write(&a, big(300_000 + 100_000 * (i % 4))).unwrap();
        let s = format!("settle\nwait-for 30000 /active/loaded == true\ntype ONE_\n{FLUSH}\nkey ctrl+s\nwait {}\ncmd workbench.action.files.cancelPendingOperations\ntype TWO_\nkey ctrl+s\nsettle\nwait 5000\nsettle\nDUMP\ncrash\n", 5 * i);
        let (_code, _err, d) = run(&e, &s, &[a.to_str().unwrap()]);
        let disk = std::fs::read_to_string(&a).unwrap();
        assert!(disk.starts_with("ONE_TWO_a fairly"), "run {i}: the newest text is on disk, got {:?}; {:?} {:?}", short(&disk, 16), modals(&d), toasts(&d));
        assert_eq!(d["active"]["dirty"], json!(false), "run {i}");
        assert!(modals(&d).is_empty(), "run {i}: {:?}", modals(&d));
        assert_eq!(e.ls(), ["a.txt"], "run {i}: no kept file, no temp file");
    }
}

/// Ctrl+S is pending (held in its Prepare phase, like a slow format on save); the user
/// deletes the file through Ferrum and confirms: the save never brings the file back.
#[test]
fn delete_through_ferrum_while_a_save_is_pending() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100, "files.enableTrash": false}));
    let a = e.ws.join("a.txt");
    std::fs::write(&a, "base\n").unwrap();
    let d1 = e.root.join("d1.json");
    let s = format!(
        "settle\nwait 800\nsettle\nwait-for 10000 /active/loaded == true\ntype WORK_\n{FLUSH}\ncmd workbench.test.holdSaves\nkey ctrl+s\ncmd deleteFile {{\"path\": \"{}\"}}\nsettle\nwait 300\nadvance 1000\ndump-state {}\nkey left\nkey enter\nsettle\nwait 800\nsettle\ncmd workbench.test.resumeSaves\nsettle\nwait 1200\nsettle\nDUMP\ncrash\n",
        a.display(),
        d1.display()
    );
    let (_code, _err, d) = run(&e, &s, &[e.ws.to_str().unwrap(), a.to_str().unwrap()]);
    let x = rd(&d1);
    assert!(modals(&x).iter().any(|m| m.contains("permanently delete")), "the delete asks: {:?}", modals(&x));
    assert!(!a.exists(), "the file the user deleted is back: {:?}; {}", std::fs::read_to_string(&a).ok(), brief(&d, "a.txt"));
    let v = doc(&d, "a.txt").expect("the editor stays open");
    assert_eq!(v["deleted"], json!(true), "{}", brief(&d, "a.txt"));
    assert_eq!(v["text"].as_str(), Some("WORK_base\n"), "its text is kept");
    assert_eq!(e.ls(), Vec::<String>::new());
}

/// Another program writes the file while a large save is being written: the file is not
/// replaced, and NOTHING is left in the workspace folder (no `.ferrum-kept`): the text is
/// the document's own, unsaved, in the recovery data.
#[test]
fn a_refused_save_leaves_nothing_in_the_workspace() {
    for wait in [20u64, 60, 150] {
        let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
        let a = e.ws.join("a.txt");
        std::fs::write(&a, big(1_000_000)).unwrap();
        let s = format!("settle\nwait-for 30000 /active/loaded == true\ntype WORK_\n{FLUSH}\nkey ctrl+s\nwait {wait}\nwrite-file {a} EXTERNAL\\n\nsettle\nwait 4000\nsettle\nDUMP\ncrash\n", a = a.display());
        let (_code, _err, d) = run(&e, &s, &[a.to_str().unwrap()]);
        assert_eq!(e.ls(), ["a.txt"], "wait {wait}: nothing but the file is in the folder");
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "EXTERNAL\n", "wait {wait}: the other program's text is not replaced");
        let v = doc(&d, "a.txt").expect("a.txt");
        if v["dirty"] == json!(true) {
            assert!(e.journals_contain("WORK_"), "wait {wait}: and its recovery data holds it");
            assert!(toasts(&d).iter().any(|t| t.contains("changed on disk")), "wait {wait}: the user is told: {:?}", toasts(&d));
        } else {
            // (The save had landed first: the external write then replaced a clean document.)
            assert_eq!(v["text"].as_str(), Some("EXTERNAL\n"), "wait {wait}");
        }
        assert!(modals(&d).is_empty(), "wait {wait}: no dialog without a user action: {:?}", modals(&d));
    }
}

/// A.txt -> b.txt waits behind a held save; another program creates a b.txt; the user
/// renames THAT b.txt to c.txt. Ferrum must rename the file the user named — never a.txt
/// to c.txt.
#[test]
fn a_rename_of_another_file_named_like_a_waiting_target() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let (a, b, c) = (e.ws.join("a.txt"), e.ws.join("b.txt"), e.ws.join("c.txt"));
    std::fs::write(&a, "the document\n").unwrap();
    let s = format!(
        "settle\nwait-for 10000 /active/loaded == true\ntype WORK_\n{FLUSH}\ncmd workbench.test.holdSaves\nkey ctrl+s\nexplorer-move {a} {b}\nwrite-file {b} ANOTHER FILE NAMED B\\n\nexplorer-move {b} {c}\ncmd workbench.test.resumeSaves\nsettle\nwait 1200\nsettle\nDUMP\ncrash\n",
        a = a.display(),
        b = b.display(),
        c = c.display()
    );
    let (_code, _err, d) = run(&e, &s, &[a.to_str().unwrap()]);
    assert_eq!(std::fs::read_to_string(&c).ok().as_deref(), Some("ANOTHER FILE NAMED B\n"), "the file the user renamed to c.txt is the other program's: {:?}", e.ls());
    assert_eq!(std::fs::read_to_string(&b).ok().as_deref(), Some("WORK_the document\n"), "the document was saved and renamed to b.txt: {:?} {}", e.ls(), brief(&d, ".txt"));
    assert_eq!(e.ls(), ["b.txt", "c.txt"]);
    let v = doc(&d, "b.txt").expect("the document is bound to b.txt");
    assert_eq!(v["dirty"], json!(false));
}

/// Another program changes the file of a document with unsaved changes while the user
/// types: no keystroke is lost, no dialog appears until the user saves.
#[test]
fn typing_through_an_external_change() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let a = e.ws.join("a.txt");
    std::fs::write(&a, "base\n").unwrap();
    let d1 = e.root.join("d1.json");
    let s = format!(
        "settle\nwait-for 10000 /active/loaded == true\ntype AAA_\nwrite-file {a} EXTERNAL\\n\n{}type BBB_\nkey enter\ntype CCC_\nsettle\ndump-state {}\nkey ctrl+s\nsettle\nwait 600\nsettle\nDUMP\ncrash\n",
        conflict_wait(),
        d1.display(),
        a = a.display()
    );
    let (_code, _err, d) = run(&e, &s, &[a.to_str().unwrap()]);
    let x = rd(&d1);
    assert!(modals(&x).is_empty(), "no dialog without a user action: {:?}", modals(&x));
    assert_eq!(doc(&x, "a.txt").and_then(|v| v["text"].as_str()), Some("AAA_BBB_\nCCC_base\n"), "every keystroke landed");
    assert!(toasts(&x).iter().any(|t| t.contains("has changed on disk")), "{:?}", toasts(&x));
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "EXTERNAL\n");
    // The blocking question comes at save time.
    assert!(modals(&d).iter().any(|m| m.contains("has changed on disk since you opened it")), "{:?}", modals(&d));
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "EXTERNAL\n", "nothing is replaced before the answer");
}

/// Don't Save at quit while a write of another document is in flight: the window is
/// quitting and takes no more edits — nothing typed then is journaled, and the next start
/// offers nothing.
#[test]
fn no_edits_are_taken_after_dont_save_at_quit() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let (a, b) = (e.ws.join("a.txt"), e.ws.join("b.txt"));
    std::fs::write(&a, big(1_500_000)).unwrap();
    std::fs::write(&b, "small\n").unwrap();
    let (d1, d2) = (e.root.join("d1.json"), e.root.join("d2.json"));
    // b.txt is the active editor (opened last); a.txt is being saved when the user quits.
    let s = format!(
        "settle\nwait 800\nsettle\ncmd workbench.action.previousEditor\nwait-for 30000 /active/loaded == true\ntype BIGWORK_\ncmd workbench.action.nextEditor\ntype DISCARD_ME_\n{FLUSH}\nsettle\ncmd workbench.action.previousEditor\nkey ctrl+s\ncmd workbench.action.nextEditor\ncmd workbench.action.quit\nadvance 600\nkey right\nkey enter\ndump-state {}\ntype TYPED_WHILE_QUITTING_\ndump-state {}\nwait 20000\n",
        d1.display(),
        d2.display()
    );
    let (_code, _err, _d) = run(&e, &s, &[a.to_str().unwrap(), b.to_str().unwrap()]);
    let (x, y) = (rd(&d1), rd(&d2));
    if x["pendingQuit"] == json!(true) {
        // The quit was waiting for the write of a.txt when the user typed.
        assert_eq!(doc(&y, "b.txt").and_then(|v| v["text"].as_str()), Some("DISCARD_ME_small\n"), "no edit is taken while quitting: {}", brief(&y, "b.txt"));
        assert!(x["statusById"]["status.quitting"].is_object() || x["statusById"]["status.quitting"].is_string(), "the window says it is quitting: {}", x["statusById"]);
    }
    assert!(std::fs::read_to_string(&a).unwrap().starts_with("BIGWORK_"), "the save that was on its way landed");
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "small\n");
    assert!(!e.journals_contain("TYPED_WHILE_QUITTING_"), "nothing typed after the decision is journaled");
    let (_, _, d3) = run(&e, &format!("{RECOVER}DUMP\ncrash\n"), &[b.to_str().unwrap()]);
    let v = doc(&d3, "b.txt").expect("b.txt");
    assert_eq!((v["text"].as_str(), &v["dirty"]), (Some("small\n"), &json!(false)), "the next start offers nothing: {}", brief(&d3, "b.txt"));
    assert!(!toasts(&d3).iter().any(|t| t.contains("Restored") || t.contains("recover")), "{:?}", toasts(&d3));
}
