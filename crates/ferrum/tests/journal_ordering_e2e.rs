//! End-to-end scenarios, written inverted (the real `ferrum` binary in scripted
//! headless mode, private state folders only): each `defect_*` scenario now
//! asserts the fixed behaviour; the `probe_*` scenarios are kept (ignored) as measurements:
//! `cargo test --release -p ferrum --test journal_ordering_e2e -- --ignored --nocapture --test-threads=1`
#![cfg(unix)]

mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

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

/// Text typed AFTER "Revert File" was pressed but before the re-read landed (a large
/// file: the read takes a while) invalidates the revert: nothing is replaced, the document
/// stays dirty, its recovery data keeps the typing, and the user is told once (with Revert
/// Again).
#[test]
fn text_typed_while_revert_reads_is_kept_and_protected() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("big.txt");
    let mut base = String::new();
    for i in 0..400_000 {
        base.push_str(&format!("line {i:07} of a large file to make the re-read take a while\n"));
    }
    std::fs::write(&f, &base).unwrap();
    let fs = f.to_string_lossy().into_owned();
    let s = format!("settle\nwait-for 20000 /active/loaded == true\ntype BEFORE_REVERT_\n{FLUSH}\nsettle\ndump-state {}\ncmd workbench.action.files.revert\ntype TYPED_AFTER_REVERT_PRESS\nDUMP\nsettle\nwait 3000\nsettle\n{FLUSH}\nsettle\nwait 300\ndump-state {}\ncrash\n", e.root.join("before.json").display(), e.root.join("after.json").display());
    let (code, err, d0) = run(&e, &s, &[&fs]);
    assert_eq!(code, CRASH, "{err}");
    let rd = |n: &str| -> Value { serde_json::from_str(&std::fs::read_to_string(e.root.join(n)).unwrap()).unwrap() };
    let (db, d1) = (rd("before.json"), rd("after.json"));
    let g = |d: &Value, k: &str| doc(d, "big.txt").map(|x| x[k].clone()).unwrap_or(Value::Null);
    eprintln!("before revert: dirty={} version={}; right after the press + typing: dirty={} version={}; after the read landed: dirty={} version={} undo={}; toasts {:?}", g(&db, "dirty"), g(&db, "version"), g(&d0, "dirty"), g(&d0, "version"), g(&d1, "dirty"), g(&d1, "version"), g(&d1, "undo"), toasts(&d1));
    let typed = "TYPED_AFTER_REVERT_PRESS".len() as u64;
    assert!(g(&d0, "version").as_u64().unwrap() >= g(&db, "version").as_u64().unwrap() + typed, "typed before the read landed");
    assert_eq!(g(&d1, "dirty"), true, "not reverted over: the typing is kept");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), base, "the file never had it");
    assert!(e.journals_contain("TYPED_AFTER_REVERT_PRESS"), "its recovery data holds it: {:?}", e.journal_files());
    let told: Vec<String> = toasts(&d1).into_iter().filter(|t| t.contains("was edited while it was being reverted; your changes are kept.")).collect();
    assert_eq!(told.len(), 1, "told once: {:?}", toasts(&d1));
    let revert_again = d1["toasts"].as_array().into_iter().flatten().any(|t| t["buttons"].as_array().into_iter().flatten().any(|b| b == "Revert Again"));
    assert!(revert_again, "offers Revert Again: {}", d1["toasts"]);
}

/// Revert pressed, then Save right away (before the re-read landed): there is no interlock
/// between a pending revert and a save. Each iteration: after the race, mark the buffer at
/// the top and save again -> the file then shows what the buffer really held. Counts the
/// outcomes; the defect is "clean while the buffer is not the file" (marker save shows no
/// WORK although the file had WORK right before).
#[test]
#[ignore]
fn probe_revert_then_immediate_save_outcomes() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("big.txt");
    let base: String = (0..400_000).map(|i| format!("line {i:07} of a large file to make the re-read take a while\n")).collect();
    let fs = f.to_string_lossy().into_owned();
    let mut outcomes = std::collections::BTreeMap::new();
    for i in 0..8 {
        std::fs::write(&f, &base).unwrap();
        let mark = e.root.join(format!("m{i}.json"));
        let s = format!("settle\nwait-for 20000 /active/loaded == true\ntype WORK_R6_\n{FLUSH}\nsettle\ncmd workbench.action.files.revert\nkey ctrl+s\nsettle\nwait 3000\nsettle\ndump-state {}\nkey ctrl+home\ntype Z\nkey ctrl+s\nsettle\nwait 2000\nsettle\ncrash\n", mark.display());
        let (sp, _) = script_path(&e, &s);
        let mut child = cmd(&e, &sp, &[&fs]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
        let t0 = Instant::now();
        while !mark.exists() && t0.elapsed().as_secs() < 60 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        let disk_at_dump = std::fs::read_to_string(&f).unwrap_or_default();
        let _ = child.wait();
        let disk_had_work = disk_at_dump.starts_with("WORK_R6_");
        let d: Value = serde_json::from_str(&std::fs::read_to_string(&mark).unwrap_or_default()).unwrap_or(Value::Null);
        let dirty = doc(&d, "big.txt").map(|x| x["dirty"] == true).unwrap_or(true);
        let after = std::fs::read_to_string(&f).unwrap();
        let held_work = after.starts_with("ZWORK_R6_");
        // (the file right before the marker save is unknown here; a clean document must hold the file's text)
        *outcomes.entry(format!("dirty={dirty} disk_had_work={disk_had_work} buffer_had_work={held_work}")).or_insert(0) += 1;
        let _ = std::fs::remove_dir_all(e.journals());
    }
    eprintln!("revert+save outcomes: {outcomes:?}");
}

/// Ordinary sessions, counting prompts / toasts and the recovery files present right
/// before the end (the run crashes after its dump so nothing is cleaned up by the run end).
#[test]
#[ignore]
fn probe_ordinary_sessions_count_prompts_and_leftovers() {
    let mut rows: Vec<String> = Vec::new();
    let mut check = |name: &str, settings: Value, setup: &dyn Fn(&Env) -> Vec<String>, script: &dyn Fn(&Env) -> String| {
        let e = env(settings);
        let args = setup(&e);
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        let t0 = Instant::now();
        let (code, err, d) = run(&e, &script(&e), &a);
        let toasts = toasts(&d);
        let recovery_toasts: Vec<&String> = toasts.iter().filter(|t| t.contains("ecover") || t.contains("previous session") || t.contains("journal")).collect();
        let files = e.journal_files();
        let dirty = d["docs"].as_array().map(|a| a.iter().filter(|x| x["dirty"] == true).count()).unwrap_or(0);
        rows.push(format!("{name}: exit {code} {:?}ms modal={} toasts={} recovery_toasts={recovery_toasts:?} dirty_docs={dirty} journal_files={} segs={} off={}{}", t0.elapsed().as_millis(), !d["modal"].is_null(), toasts.len(), files.len(), d["journal"]["segments"].as_array().map_or(0, Vec::len), d["journal"]["protectionOff"], if d.is_null() { format!(" NO DUMP {}", err.chars().take(300).collect::<String>()) } else { String::new() }));
        if !toasts.is_empty() {
            rows.push(format!("    toasts: {toasts:?}"));
        }
        if !d["modal"].is_null() {
            rows.push(format!("    modal: {}", d["modal"]["message"]));
        }
    };
    let one = |e: &Env| {
        std::fs::write(e.ws.join("a.txt"), "base\n").unwrap();
        vec![e.ws.join("a.txt").to_string_lossy().into_owned()]
    };
    let end = "settle\nwait 1500\nsettle\nDUMP\ncrash\n";
    check("edit-save-close", json!({}), &one, &|_| format!("settle\ntype hello\nkey ctrl+s\nsettle\nwait 500\nsettle\nkey ctrl+w\n{end}"));
    check("edit-save-keepopen", json!({}), &one, &|_| format!("settle\ntype hello\nkey ctrl+s\nsettle\nwait 500\n{end}"));
    check("reopen-after-save", json!({}), &one, &|_| end.to_string());
    for mode in ["afterDelay", "onFocusChange", "onWindowChange"] {
        check(&format!("autosave-{mode}"), json!({"files.autoSave": mode, "files.autoSaveDelay": 200}), &one, &|_| format!("settle\ntype hello\nwait 600\nblur\nwait 300\nfocus\nsettle\nwait 600\n{end}"));
    }
    check("trim+finalNewline-on-save", json!({"files.trimTrailingWhitespace": true, "files.insertFinalNewline": true}), &|e| {
        std::fs::write(e.ws.join("a.txt"), "base   \nno newline").unwrap();
        vec![e.ws.join("a.txt").to_string_lossy().into_owned()]
    }, &|_| format!("settle\nkey ctrl+end\ntype  x   \nkey ctrl+s\nsettle\nwait 600\nkey ctrl+w\n{end}"));
    check("save-as", json!({}), &one, &|e| format!("settle\ntype hello\ncmd workbench.action.files.saveAs\nadvance 2000\ndialog pick {}\nsettle\nwait 600\n{end}", e.ws.join("b.txt").display()));
    check("external-change-clean", json!({}), &one, &|e| format!("settle\nwrite-file {} external\\n\nwait 800\nsettle\n{end}", e.ws.join("a.txt").display()));
    check("external-change-dirty(git checkout)", json!({}), &one, &|e| format!("settle\ntype MINE\n{FLUSH}\nwrite-file {} checkout\\n\nwait 800\nsettle\n{end}", e.ws.join("a.txt").display()));
    check("deleted-while-open-clean", json!({}), &one, &|e| format!("settle\nremove-file {}\nwait 800\nsettle\n{end}", e.ws.join("a.txt").display()));
    check("50-files-edit-save-all", json!({}), &|e| {
        (0..50).map(|i| {
            let p = e.ws.join(format!("f{i}.txt"));
            std::fs::write(&p, format!("file {i}\n")).unwrap();
            p.to_string_lossy().into_owned()
        }).collect()
    }, &|_| format!("settle\nwait 1000\ntype edit\ncmd workbench.action.files.saveAll\nsettle\nwait 800\n{end}"));
    check("untitled-type-then-clear", json!({}), &|_| vec![], &|_| format!("settle\ncmd workbench.action.files.newUntitledFile\ntype temp\nkey ctrl+a\nkey backspace\nsettle\nwait 600\n{end}"));
    check("read-only-file", json!({}), &|e| {
        use std::os::unix::fs::PermissionsExt;
        let p = e.ws.join("ro.txt");
        std::fs::write(&p, "ro\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o444)).unwrap();
        vec![p.to_string_lossy().into_owned()]
    }, &|_| end.to_string());
    check("100MB-file-open-close", json!({}), &|e| {
        let p = e.ws.join("huge.txt");
        let line = "0123456789abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrs\n";
        std::fs::write(&p, line.repeat(1_000_000)).unwrap();
        vec![p.to_string_lossy().into_owned()]
    }, &|_| format!("settle\nwait-for 60000 /active/loaded == true\nsettle\nwait 1000\n{end}"));
    check("100MB-file-edit-save", json!({}), &|e| {
        let p = e.ws.join("huge.txt");
        let line = "0123456789abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrs\n";
        std::fs::write(&p, line.repeat(1_000_000)).unwrap();
        vec![p.to_string_lossy().into_owned()]
    }, &|_| format!("settle\nwait-for 60000 /active/loaded == true\ntype X\n{FLUSH}\nsettle\nkey ctrl+s\nsettle\nwait-for 60000 /active/dirty == false\nsettle\nwait 1000\n{end}"));
    for r in &rows {
        eprintln!("{r}");
    }
}

/// A file whose only journal is damaged so that a later whole version and fragments after it
/// are offered as copies (a fixture). Returns the file.
fn damaged_with_two_copies(e: &Env) -> PathBuf {
    use ferrum_text::oplog::*;
    use ferrum_text::*;
    let f = e.ws.join("a.txt");
    let disk = b"line on disk\n".to_vec();
    std::fs::write(&f, &disk).unwrap();
    let mut b = Buffer::from_loaded(decode_bytes(disk.clone()));
    let mut h = JournalHeader::new(b.document_id(), b.replica(), b.rope(), BaseSource::Disk);
    h.disk = Some(DiskIdentity::of_bytes(&disk));
    h.path = f.to_string_lossy().into_owned();
    let mut file = Vec::new();
    let mut w = JournalWriter::create(&h, &mut file).unwrap();
    let ops = |b: &mut Buffer, w: &mut JournalWriter, file: &mut Vec<u8>, text: &str, at_end: bool| {
        let at = if at_end { b.len_bytes() } else { 0 };
        b.edit(&[(at..at, text)]);
        b.break_undo_group();
        for op in b.take_committed() {
            w.write_op(&op.unwrap(), file).unwrap();
        }
        let t = b.text();
        w.write_checkpoint(&b.committed_frontier(), t.chars().count() as u64, Some(text_hash(&t)), file).unwrap();
    };
    ops(&mut b, &mut w, &mut file, "FIRST_BATCH_", false);
    let damage_at = file.len() - 10;
    ops(&mut b, &mut w, &mut file, "SECOND_BATCH_LONG_PARAGRAPH\n", true);
    w.write_snapshot(&b.committed_frontier(), b.rope(), &mut file).unwrap();
    ops(&mut b, &mut w, &mut file, "FRAGMENT_TYPED_LATER_R6", true);
    file[damage_at] ^= 0x40;
    let dir = e.journals().join(ferrum::journal::dir_key_for_path(&f));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("000000000000000a-0000.fjl"), &file).unwrap();
    f
}

fn copy_token(d: &Value, needle: &str) -> Option<u64> {
    d["toasts"].as_array()?.iter().find(|t| t["key"].as_str().is_some_and(|k| k.starts_with("journal.copy.")) && t["message"].as_str().is_some_and(|m| m.contains(needle))).and_then(|t| t["key"].as_str()?.trim_start_matches("journal.copy.").parse().ok())
}

const RECOVER: &str = "settle\nwait-for 10000 /journal/scanDone == true\nsettle\nwait 800\nsettle\n";

/// Open Recovered Copy of the whole version does not let the original go (the
/// fragments are undecided); a crash with the copy open: the next start reopens the copy and
/// does NOT offer the whole version again (copies are identified by original and kind), the
/// fragments once; a durable save of the copy and a Discard of the fragments decide both:
/// then, and only then, the original goes.
#[test]
fn open_copy_crash_then_save_and_discard_decide_the_original() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = damaged_with_two_copies(&e);
    let fs = f.to_string_lossy().into_owned();
    let (_, _, d1) = run(&e, &format!("{RECOVER}DUMP\ncrash\n"), &[&fs]);
    let whole = copy_token(&d1, "later complete version").expect("whole copy offered");
    let (_, _, d2) = run(&e, &format!("{RECOVER}cmd ferrum.journal.openCopy {{\"token\": {whole}}}\nsettle\n{FLUSH}\nsettle\nDUMP\ncrash\n"), &[&fs]);
    assert!(d2["docs"].as_array().unwrap().iter().any(|x| x["text"].as_str().is_some_and(|t| t.contains("SECOND_BATCH"))), "the copy is open: {}", d2["docs"]);
    assert!(e.journals_contain("FRAGMENT_TYPED_LATER_R6"), "the original stays while the fragments are undecided");
    // Next start (the copy was open at the crash).
    let (_, _, d3) = run(&e, &format!("{RECOVER}DUMP\ncrash\n"), &[&fs]);
    let msgs = toasts(&d3);
    let copies_of_whole = d3["docs"].as_array().unwrap().iter().filter(|x| x["text"].as_str().is_some_and(|t| t.contains("SECOND_BATCH"))).count();
    assert_eq!(copies_of_whole, 1, "the copy is back once: {}", d3["docs"]);
    assert!(!msgs.iter().any(|m| m.contains("later complete version")), "the whole version is not offered again: {msgs:?}");
    assert_eq!(msgs.iter().filter(|m| m.contains("fragments, not a complete version")).count(), 1, "the fragments are offered once: {msgs:?}");
    // Save the copy durably, discard the fragments: everything derived is decided.
    let frag = copy_token(&d3, "fragments").unwrap();
    let saved = e.ws.join("copy.txt");
    // (Save All: the untitled copy asks for a path; the restored a.txt is skipped.)
    let s = format!("{RECOVER}cmd ferrum.journal.discard {{\"token\": {frag}}}\nsettle\ncmd workbench.action.files.saveAll\nadvance 2000\ndialog pick {}\nsettle\nkey escape\nsettle\nwait 500\nsettle\n{FLUSH}\nsettle\nDUMP\ncrash\n", saved.display());
    let (_, err, d4) = run(&e, &s, &[&fs]);
    assert!(std::fs::read_to_string(&saved).is_ok_and(|t| t.contains("SECOND_BATCH")), "the copy was saved: {err} {:?}", toasts(&d4));
    assert!(!e.journals_contain("FRAGMENT_TYPED_LATER_R6"), "every copy decided: the original goes: {:?}", e.journal_files());
}

/// Every copy derived from a damaged original holds it. "Discard" of the whole-version
/// copy while the fragments copy is undecided keeps the original; the next start offers the
/// fragments again (once, not multiplied).
#[test]
fn discarding_the_whole_version_copy_keeps_the_undecided_fragments() {
    use ferrum_text::oplog::*;
    use ferrum_text::*;
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("a.txt");
    let disk = b"line on disk\n".to_vec();
    std::fs::write(&f, &disk).unwrap();
    let mut b = Buffer::from_loaded(decode_bytes(disk.clone()));
    let mut h = JournalHeader::new(b.document_id(), b.replica(), b.rope(), BaseSource::Disk);
    h.disk = Some(DiskIdentity::of_bytes(&disk));
    h.path = f.to_string_lossy().into_owned();
    let mut file = Vec::new();
    let mut w = JournalWriter::create(&h, &mut file).unwrap();
    let ops = |b: &mut Buffer, w: &mut JournalWriter, file: &mut Vec<u8>, text: &str, at_end: bool| {
        let at = if at_end { b.len_bytes() } else { 0 };
        b.edit(&[(at..at, text)]);
        b.break_undo_group();
        for op in b.take_committed() {
            w.write_op(&op.unwrap(), file).unwrap();
        }
        let t = b.text();
        w.write_checkpoint(&b.committed_frontier(), t.chars().count() as u64, Some(text_hash(&t)), file).unwrap();
    };
    ops(&mut b, &mut w, &mut file, "FIRST_BATCH_", false);
    let damage_at = file.len() - 10;
    ops(&mut b, &mut w, &mut file, "SECOND_BATCH_LONG_PARAGRAPH\n", true);
    w.write_snapshot(&b.committed_frontier(), b.rope(), &mut file).unwrap();
    ops(&mut b, &mut w, &mut file, "FRAGMENT_TYPED_LATER_R6", true);
    file[damage_at] ^= 0x40;
    let dir = e.journals().join(ferrum::journal::dir_key_for_path(&f));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("000000000000000a-0000.fjl"), &file).unwrap();
    let fs = f.to_string_lossy().into_owned();
    let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/scanDone == true\nsettle\nwait 800\nsettle\nDUMP\ncrash\n", &[&fs]);
    let ts: Vec<(String, String)> = d["toasts"].as_array().into_iter().flatten().map(|t| (t["key"].as_str().unwrap_or("").to_string(), t["message"].as_str().unwrap_or("").to_string())).collect();
    eprintln!("toasts: {ts:#?}");
    eprintln!("run1: doc {:?} dirty {} segs {} heldOriginals {} ; files after run1 {:?}", doc(&d, "a.txt").map(|x| x["text"].clone()), doc(&d, "a.txt").map(|x| x["dirty"].clone()).unwrap_or(Value::Null), d["journal"]["segments"], d["journal"]["heldOriginals"], e.journal_files());
    let copies: Vec<&(String, String)> = ts.iter().filter(|(k, _)| k.starts_with("journal.copy.")).collect();
    assert!(copies.len() >= 2, "a whole-version copy and a fragments copy: {ts:?}");
    let whole_tok: u64 = copies.iter().find(|(_, m)| m.contains("later complete version")).map(|(k, _)| k.trim_start_matches("journal.copy.").parse().unwrap()).expect("whole copy");
    // Same recovery again; Discard only the whole-version copy.
    let (_, _, d2) = run(&e, &format!("settle\nwait-for 10000 /journal/scanDone == true\nsettle\nwait 800\nsettle\ncmd ferrum.journal.discard {{\"token\": {whole_tok}}}\nsettle\nwait 800\nsettle\nDUMP\ncrash\n"), &[&fs]);
    eprintln!("after Discard of the whole copy: toasts {:?}; journal files {:?}", toasts(&d2), e.journal_files());
    assert!(e.journals_contain("FRAGMENT_TYPED_LATER_R6"), "the original holding the undecided fragments stays: {:?}", e.journal_files());
    let (_, _, d3) = run(&e, "settle\nwait-for 10000 /journal/scanDone == true\nsettle\nwait 800\nsettle\nDUMP\ncrash\n", &[&fs]);
    eprintln!("run2: doc {:?} dirty {} segs {} protectionOff {}", doc(&d2, "a.txt").map(|x| x["text"].clone()), doc(&d2, "a.txt").map(|x| x["dirty"].clone()).unwrap_or(Value::Null), d2["journal"]["segments"], d2["journal"]["protectionOff"]);
    eprintln!("next start: toasts {:?} doc {:?}", toasts(&d3), doc(&d3, "a.txt").map(|x| x["text"].clone()));
    let frag: Vec<String> = toasts(&d3).into_iter().filter(|t| t.contains("fragments, not a complete version")).collect();
    assert_eq!(frag.len(), 1, "the fragments are offered again, once: {:?}", toasts(&d3));
}

/// Startup with 0 / 100 / 5000 leftover journals (each for a different, existing file,
/// with unsaved work): time to the first dump (UI responsive) and to the end of the scan.
#[test]
#[ignore]
fn probe_startup_scan_time_with_many_leftovers() {
    use ferrum_text::oplog::*;
    use ferrum_text::*;
    for n in [0usize, 100, 5000] {
        let e = env(json!({}));
        for i in 0..n {
            let f = e.ws.join(format!("f{i}.txt"));
            let disk = format!("file {i}\n").into_bytes();
            std::fs::write(&f, &disk).unwrap();
            let mut b = Buffer::from_loaded(decode_bytes(disk.clone()));
            let mut h = JournalHeader::new(b.document_id(), b.replica(), b.rope(), BaseSource::Disk);
            h.disk = Some(DiskIdentity::of_bytes(&disk));
            h.path = f.to_string_lossy().into_owned();
            let mut file = Vec::new();
            let mut w = JournalWriter::create(&h, &mut file).unwrap();
            b.edit(&[(0..0, "unsaved ")]);
            b.break_undo_group();
            for op in b.take_committed() {
                w.write_op(&op.unwrap(), &mut file).unwrap();
            }
            let t = b.text();
            w.write_checkpoint(&b.committed_frontier(), t.chars().count() as u64, Some(text_hash(&t)), &mut file).unwrap();
            let dir = e.journals().join(ferrum::journal::dir_key_for_path(&f));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("000000000000000a-0000.fjl"), &file).unwrap();
        }
        let first = e.root.join("first.json");
        let s = format!("dump-state {}\nwait-for 120000 /journal/scanDone == true\nDUMP\ncrash\n", first.display());
        let t0 = Instant::now();
        let (sp, dump) = script_path(&e, &s);
        let mut c = cmd(&e, &sp, &[e.ws.to_str().unwrap()]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
        let mut t_first = None;
        let mut t_scan = None;
        while t0.elapsed().as_secs() < 150 {
            if t_first.is_none() && first.exists() {
                t_first = Some(t0.elapsed());
            }
            if dump.exists() {
                t_scan = Some(t0.elapsed());
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let _ = c.wait();
        let d: Value = serde_json::from_str(&std::fs::read_to_string(&dump).unwrap_or_default()).unwrap_or(Value::Null);
        eprintln!("leftovers {n}: first dump {:?}, scan done {:?}, UI time on scan results {} ms, listed {} toasts {:?}", t_first, t_scan, d["journal"]["scanUiNanos"].as_u64().unwrap_or(0) / 1_000_000, d["journal"]["leftovers"], toasts(&d).iter().map(|t| t.chars().take(90).collect::<String>()).collect::<Vec<_>>());
    }
}

/// An Untitled document typed into and cleared again stays "dirty"; after a crash the
/// next start restores an EMPTY Untitled document and says so.
#[test]
#[ignore]
fn probe_cleared_untitled_after_crash() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let (code, _, _) = run(&e, &format!("settle\ncmd workbench.action.files.newUntitledFile\ntype temp\nkey ctrl+a\nkey backspace\n{FLUSH}\nsettle\nwait 500\ncrash\n"), &[]);
    assert_eq!(code, CRASH);
    let (_, _, d) = run(&e, "settle\nwait-for 10000 /journal/scanDone == true\nsettle\nwait 800\nsettle\nDUMP\ncrash\n", &[]);
    eprintln!("cleared untitled after crash: toasts {:?}; docs {:?}", toasts(&d), d["docs"].as_array().map(|a| a.iter().map(|x| (x["title"].clone(), x["dirty"].clone(), x["text"].clone())).collect::<Vec<_>>()));
}

/// Idle wakes / fsyncs with documents open clean and dirty-but-flushed; per-key cost
/// with the journal on and off; state-dir size after a long session.
#[test]
#[ignore]
fn probe_idle_and_per_key_cost() {
    for enabled in [true, false] {
        let e = env(json!({"ferrum.journal.enabled": enabled}));
        let files: Vec<String> = (0..3).map(|i| {
            let p = e.ws.join(format!("f{i}.txt"));
            std::fs::write(&p, "some text\n".repeat(2000)).unwrap();
            p.to_string_lossy().into_owned()
        }).collect();
        let a: Vec<&str> = files.iter().map(String::as_str).collect();
        let (da, db, dc) = (e.root.join("a.json"), e.root.join("b.json"), e.root.join("c.json"));
        let s = format!("settle\nbench-type 2000\n{FLUSH}\nsettle\nwait 2500\ndump-state {}\nwait 15000\ndump-state {}\nbench-type 20000\nwait 2500\nsettle\ndump-state {}\ncrash\n", da.display(), db.display(), dc.display());
        let (code, err, _) = run(&e, &s, &a);
        let rd = |p: &Path| -> Value { serde_json::from_str(&std::fs::read_to_string(p).unwrap_or_default()).unwrap_or(Value::Null) };
        let (a, b, c) = (rd(&da), rd(&db), rd(&dc));
        let size: u64 = e.journal_files().iter().filter_map(|p| std::fs::metadata(p).ok()).map(|m| m.len()).sum();
        eprintln!(
            "journal {enabled}: exit {code}; idle 15 s with 1 dirty (flushed) + 2 clean docs: wakes {} redraws {} fsyncs {}; per key (2000 keys) {}; after 22000 keys: state dir {} bytes in {} files, fsyncs total {} {}",
            b["wakes"].as_u64().unwrap_or(0) as i64 - a["wakes"].as_u64().unwrap_or(0) as i64,
            b["redraws"].as_u64().unwrap_or(0) as i64 - a["redraws"].as_u64().unwrap_or(0) as i64,
            b["journal"]["fsyncs"].as_u64().unwrap_or(0) as i64 - a["journal"]["fsyncs"].as_u64().unwrap_or(0) as i64,
            a["benchType"],
            size,
            e.journal_files().len(),
            c["journal"]["fsyncs"],
            if a.is_null() { err.chars().take(300).collect::<String>() } else { String::new() }
        );
    }
}

/// The explorer renames a file
/// while its save is being written. The rename of the FILE waits for the save (it is a
/// request on the document's lane): the save finishes writing a.txt, then the file is moved
/// and the document rebound — it ends CLEAN at b.txt, which holds the saved text; nothing
/// is left at the old name and nothing needs to be said. (Before: the file was moved at
/// once, the save recreated a.txt, and the document stayed dirty with a notification.)
#[test]
fn a_rename_during_a_save_waits_for_it_and_moves_the_saved_file() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let a = e.ws.join("a.txt");
    let b = e.ws.join("b.txt");
    let base = "a fairly long line of the file so the save takes a while to write\n".repeat(1_000_000);
    std::fs::write(&a, &base).unwrap();
    let s = format!(
        "settle\nwait-for 30000 /active/loaded == true\ntype WORK_N3_\n{FLUSH}\nkey ctrl+s\nexplorer-move {} {}\ndump-state {}\nsettle\nwait-for 30000 /active/saving == false\nsettle\n{FLUSH}\nsettle\nDUMP\ncrash\n",
        a.display(),
        b.display(),
        e.root.join("moved.json").display()
    );
    let (code, err, d) = run(&e, &s, &[a.to_str().unwrap()]);
    assert_eq!(code, CRASH, "{err}");
    let m: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("moved.json")).unwrap()).unwrap();
    assert_eq!(m["active"]["saving"], true, "the rename was requested while the save was being written: {}", m["active"]["saving"]);
    assert!(m["active"]["path"].as_str().is_some_and(|p| p.ends_with("a.txt")), "still a.txt while the save runs: {}", m["active"]["path"]);
    let x = doc(&d, "b.txt").expect("the document is at the new name");
    assert_eq!(x["dirty"], false, "clean: b.txt holds the saved text");
    assert!(!a.exists(), "nothing is left (or recreated) at the old name");
    assert_eq!(std::fs::read_to_string(&b).unwrap(), format!("WORK_N3_{base}"), "b.txt holds the saved text");
    assert!(!e.journals_contain("WORK_N3_"), "saved: its recovery data is gone");
    assert!(toasts(&d).is_empty(), "nothing to tell: {:?}", toasts(&d));
}

/// Interlock: Revert, then Save right away: the save waits for the revert (command
/// order is kept): the document ends clean with exactly the file's text, never "clean"
/// while the file holds something else.
#[test]
fn revert_then_save_is_ordered_and_never_clean_but_stale() {
    let e = env(json!({"ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("big.txt");
    let base: String = (0..400_000).map(|i| format!("line {i:07} of a large file to make the re-read take a while\n")).collect();
    std::fs::write(&f, &base).unwrap();
    // After the race: the buffer marked at the top and saved again shows what it really held.
    let s = format!("settle\nwait-for 20000 /active/loaded == true\ntype WORK_R6_\n{FLUSH}\nsettle\ncmd workbench.action.files.revert\nkey ctrl+s\nsettle\nwait-for 30000 /active/saving == false\nsettle\nDUMP\nkey ctrl+home\ntype Z\nkey ctrl+s\nsettle\nwait-for 30000 /active/saving == false\nsettle\ncrash\n");
    let (code, err, d) = run(&e, &s, &[f.to_str().unwrap()]);
    assert_eq!(code, CRASH, "{err}");
    let x = doc(&d, "big.txt").unwrap_or_else(|| panic!("no doc: {err} {}", d["docs"]));
    assert_eq!(x["dirty"], false, "reverted, then saved");
    let after = std::fs::read_to_string(&f).unwrap();
    assert!(after == format!("Z{base}"), "Revert came first, then the save of the reverted (clean) text: the buffer was the file's text (starts {:?})", after.chars().take(40).collect::<String>());
}

/// `files.autoSave: onWindowChange` saves when the window loses focus (VS Code); an
/// Untitled document typed into and emptied again is clean: no prompt. Its recovery data STAYS while it has history in this session (the text is one Undo
/// away): after a crash it comes back quietly — no notification, no dialog.
#[test]
fn on_window_change_saves_and_an_emptied_untitled_is_clean() {
    let e = env(json!({"files.autoSave": "onWindowChange", "ferrum.journal.flushIntervalMs": 100}));
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "base\n").unwrap();
    let (code, err, d) = run(&e, &format!("settle\ntype hello\nwait 300\nblur\nsettle\nwait 300\nsettle\ncmd workbench.action.files.newUntitledFile\ntype temp\n{FLUSH}\nkey ctrl+a\nkey backspace\n{FLUSH}\nsettle\nDUMP\ncrash\n"), &[f.to_str().unwrap()]);
    assert_eq!(code, CRASH, "{err}");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "hellobase\n", "saved on window focus loss");
    assert!(d["docs"].as_array().unwrap().iter().all(|x| x["dirty"] == false), "nothing dirty: {}", d["docs"]);
    assert_eq!(e.journal_files().len(), 1, "the emptied Untitled keeps its recovery data while it has history: {:?}", e.journal_files());
    assert!(e.journals_contain("temp"));
    let (_, _, d) = run(&e, &format!("{RECOVER}DUMP\ncrash\n"), &[]);
    assert!(toasts(&d).is_empty() && d["modal"].is_null(), "nothing asked after the crash: {:?}", toasts(&d));
    assert!(d["docs"].as_array().unwrap().iter().all(|x| x["dirty"] == false), "restored quietly, not unsaved: {}", d["docs"]);
}
