//! Save pipeline and file-lifecycle regressions (quit prompts): the real `ferrum` binary in scripted headless mode. Every wait has a
//! deadline (`wait-for`, `settle`); nothing sleeps.

mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
    xdg: PathBuf,
}

fn env_with(settings: Value) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    let xdg = root.join("xdg");
    for d in [&ws, &cfg, &xdg] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(cfg.join("settings.json"), settings.to_string()).unwrap();
    let e = Env { _dir: dir, root, ws, cfg, xdg };
    record_trust(&e, &e.ws, false);
    e
}

fn env() -> Env {
    env_with(json!({}))
}

/// Record a workspace-trust decision (no trust prompt on open).
fn record_trust(e: &Env, ws: &Path, trusted: bool) {
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), ws, trusted).unwrap();
}


/// Existing scripts model a user who pauses before each key / click: the dialog input
/// guard (`modal::INPUT_GUARD`, on the virtual clock) has elapsed by then. Regression tests
/// of the guard itself use `run_raw` (no pause).
fn deliberate(script: &str) -> String {
    const STEPS: &[&str] = &["key", "click", "dblclick", "tripleclick", "rclick", "mclick", "altclick", "shiftclick", "ctrlclick", "mousedown", "mouseup", "tclick"];
    let mut out = String::new();
    for line in script.lines() {
        let op = line.split_whitespace().next().unwrap_or("");
        if STEPS.contains(&op) {
            out.push_str("advance 500\n");
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn run(e: &Env, script: &str, args: &[&str]) -> (i32, String, Value) {
    run_raw(e, &deliberate(script), args)
}

/// Run `script` exactly as written (no pause before keys: input arrives as fast as typed).
fn run_raw(e: &Env, script: &str, args: &[&str]) -> (i32, String, Value) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::SeqCst);
    let state = e.root.join(format!("state-{n}.json"));
    let script_path = e.root.join(format!("script-{n}.txt"));
    std::fs::write(&script_path, format!("{script}\ndump-state {}\n", state.display())).unwrap();
    let out = common::output(Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .arg("--no-render")
        .arg("--script")
        .arg(&script_path)
        .args(args)
        .env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", std::path::Path::new(&e.cfg).join("state"))
        .env("XDG_DATA_HOME", &e.xdg)
        .env("FERRUM_LOG", "warn")
        );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let v = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), stderr, v)
}

/// A JSON string literal (quotes included) for a path in a script (Windows paths have
/// backslashes, which must be escaped there).
fn js(path: &Path) -> String {
    serde_json::to_string(&p(path)).unwrap()
}

fn p(path: &Path) -> String {
    // Windows: `ws.join("src/main.rs")` keeps the `/`; the app reports native separators.
    let s = path.to_string_lossy().into_owned();
    if cfg!(windows) { s.replace('/', "\\") } else { s }
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn git(dir: &Path, args: &[&str]) -> String {

    // Windows: Git for Windows usually has core.autocrlf=true globally; test repos use LF.

    if cfg!(windows) && args.first() == Some(&"init") && !args.contains(&"--bare") {

        let _ = std::process::Command::new("git").arg("-C").arg(dir).args(args).output();

        let _ = std::process::Command::new("git").arg("-C").arg(dir).args(["config", "core.autocrlf", "false"]).output();

    }
    let out = Command::new("git").args(args).current_dir(dir).output().expect("git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn repo(ws: &Path) {
    git(ws, &["init", "-q", "-b", "master"]);
    git(ws, &["config", "user.name", "T"]);
    git(ws, &["config", "user.email", "t@example.com"]);
    git(ws, &["config", "commit.gpgsign", "false"]);
}

/// Switching folders with a dirty buffer goes through the unsaved-changes prompt:
/// Cancel keeps everything, Don't Save switches, Save All saves then switches.
#[test]
fn open_folder_with_dirty_buffer_prompts_and_never_force_closes() {
    let e = env();
    let a = e.ws.join("a.txt");
    std::fs::write(&a, "one\n").unwrap();
    let ws2 = e.root.join("ws2");
    std::fs::create_dir_all(&ws2).unwrap();
    record_trust(&e, &ws2, false);
    let open2 = format!("cmd workbench.action.files.openFolder\ndialog pick {}", p(&ws2));
    // Cancel: the dirty buffer and the workspace stay.
    let script = format!("settle\nkey ctrl+end\ntype DIRTY\n{open2}\nassert-state /modal/buttons [\"Save All\",\"Don't Save\",\"Cancel\"]\n\
         key escape\nassert-state /modal null\nassert-state /active/dirty true\nassert-state /workspace {}",
        js(&e.ws)
    );
    let (code, err, _) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(read(&a), "one\n");
    // Save All: saved, then switched.
    let script = format!("settle\nkey ctrl+end\ntype SAVED\n{open2}\nkey enter\nwait-for 5000 /workspace == {}\nsettle", js(&ws2));
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{st}");
    assert_eq!(read(&a), "one\nSAVED");
    // Don't Save (the user's explicit choice): switched, file untouched.
    let script = format!("settle\nkey ctrl+end\ntype LOST\n{open2}\nkey right\nkey enter\nwait-for 5000 /workspace == {}", js(&ws2));
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(read(&a), "one\nSAVED");
    assert_eq!(st["tabs"], json!([]));
    // Opening a directory as a "file" (a dropped folder) uses the same prompt.
    let script = format!("settle\nkey ctrl+end\ntype X\ndrop {}\nwait-for 3000 /modal != null\nassert-state /active/dirty true", p(&ws2));
    let (code, err, _) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}");
}

/// A buffer whose file changed on disk is never written by autosave or Save All; nothing
/// asks until the user saves (a notification, never a dialog that swallows
/// typing); manual save asks Overwrite / Compare / Cancel; Reload (Revert File) loads the
/// newest disk text.
#[test]
fn conflicted_document_is_not_autosaved_and_manual_save_asks() {
    let e = env_with(json!({ "files.autoSave": "onFocusChange" }));
    let a = e.ws.join("a.txt");
    std::fs::write(&a, "orig\n").unwrap();
    let script = format!(
        "settle\nkey ctrl+end\ntype MINE\nwrite-file {a} EXTERNAL\\n\n\
         wait-for 5000 /active/conflict == true\nassert-state /modal null\ntype _TOO\nassert-text MINE_TOO\n\
         blur\nfocus\ncmd workbench.action.files.saveAll\nsettle\n\
         assert-state /active/dirty true\nassert-state /active/conflict true\nassert-state /modal null",
        a = p(&a)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{st}");
    assert_eq!(read(&a), "EXTERNAL\n", "autosave / save all overwrote the external change");
    // The changes are kept without a question; a manual save asks; Cancel leaves the file
    // alone, Overwrite writes.
    let script = format!(
        "settle\nkey ctrl+end\ntype MINE\nwrite-file {a} EXTERNAL\\n\nwait-for 5000 /active/conflict == true\n\
         assert-state /modal null\nkey ctrl+s\n\
         assert-state /modal/buttons [\"Overwrite\",\"Compare\",\"Cancel\"]\nkey escape\nsettle\nassert-state /active/dirty true\n\
         key ctrl+s\nassert-state /modal/default \"Cancel\"\nkey left\nkey enter\nwait-for 3000 /active/title == \"a.txt (Disk \u{2194} Editor)\"\nassert-state /active/virtual true\n\
         cmd workbench.action.closeActiveEditor\nkey ctrl+s\nassert-state /modal/default \"Cancel\"\nkey tab\nkey enter\nwait-for 3000 /active/dirty == false",
        a = p(&a)
    );
    std::fs::write(&a, "orig\n").unwrap();
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{st}");
    assert_eq!(read(&a), "orig\nMINE");
    // Reload takes the newest disk text and leaves the buffer clean and equal to disk.
    std::fs::write(&a, "orig\n").unwrap();
    let script = format!(
        "settle\nkey ctrl+end\ntype MINE\nwrite-file {a} FIRST\\n\nwait-for 5000 /active/conflict == true\n\
         write-file {a} SECOND\\n\nwait-for 5000 /active/diskBytes == 7\nassert-state /modal null\nassert-state /modalQueue []\ncmd workbench.action.files.revert\nwait-for 3000 /active/dirty == false\nassert-text SECOND",
        a = p(&a)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{st}");
    assert_eq!(read(&a), "SECOND\n");
}

/// Two documents changed on disk under unsaved changes: two notifications, no dialog; Revert File resolves each.
#[test]
fn two_conflicts_are_notifications_and_both_resolve() {
    let e = env();
    let (a, b) = (e.ws.join("a.txt"), e.ws.join("b.txt"));
    std::fs::write(&a, "a\n").unwrap();
    std::fs::write(&b, "b\n").unwrap();
    let script = format!(
        "settle\ncmd workbench.action.quickOpen\ntype a.txt\nsettle\nkey enter\nsettle\nkey ctrl+end\ntype A\n\
         cmd workbench.action.quickOpen\ntype b.txt\nsettle\nkey enter\nsettle\nkey ctrl+end\ntype B\n\
         write-file {a} XA\\n\nwrite-file {b} XB\\n\nwait-for 5000 /active/conflict == true\nwait-for 5000 /toasts/1/message contains \"has changed on disk\"\n\
         assert-state /modal null\nassert-state /modalQueue []\ncmd workbench.action.files.revert\nwait-for 3000 /active/dirty == false\nassert-text XB\n\
         cmd workbench.action.files.revert {{\"doc\": 1}}\nsettle\nwait-for 3000 /docs/0/dirty == false\nassert-state /modal null",
        a = p(&a),
        b = p(&b)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{st}");
}

/// Autosave (afterDelay) never pops a dialog for a file it must not save.
#[test]
fn autosave_skips_lossy_files_without_a_dialog() {
    let e = env_with(json!({ "files.autoSave": "afterDelay", "files.autoSaveDelay": 50 }));
    let a = e.ws.join("bad.txt");
    std::fs::write(&a, b"ok \xff\xfe bytes\n").unwrap();
    let script = "settle\nkey ctrl+end\ntype X\nwait-for 3000 /docEvents contains \"changed\"\nsettle\nassert-state /modal null\nassert-state /active/dirty true";
    let (code, err, st) = run(&e, script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{st}");
    assert_eq!(std::fs::read(&a).unwrap(), b"ok \xff\xfe bytes\n");
}

/// Replace All in a preview tab's document un-previews the tab; a dirty preview tab is
/// never replaced by the next preview.
#[test]
fn dirty_preview_tab_is_never_replaced() {
    let e = env();
    std::fs::write(e.ws.join("a.txt"), "foo\n").unwrap();
    std::fs::write(e.ws.join("b.txt"), "zzz\n").unwrap();
    let s = "/sidebarViews/1/state";
    let script = format!(
        "settle\nclick-at /sidebarViews/0/state/rows/0/rect\nwait-for 3000 /tabs/0/preview == true\n\
         cmd workbench.action.replaceInFiles\ntype foo\nwait-for 5000 {s}/results >= 1\nkey tab\ntype bar\n\
         cmd search.action.replaceAllNoConfirm\nwait-for 3000 /tabs/0/dirty == true\nassert-state /tabs/0/preview false\n\
         cmd workbench.view.explorer\nsettle\nclick-at /sidebarViews/0/state/rows/1/rect\nwait-for 3000 /tabs/1/title == \"b.txt\""
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["tabs"]);
    let tabs = st["tabs"].as_array().unwrap();
    assert_eq!(tabs.len(), 2, "{tabs:?}");
    assert!(tabs.iter().any(|t| t["title"] == "a.txt" && t["dirty"] == true));
}

/// Renaming an open (dirty) file or its folder in the explorer rebinds the document: a
/// later save writes the new path and never resurrects the old one.
#[test]
fn explorer_rename_rebinds_open_documents() {
    let e = env();
    let a = e.ws.join("a.txt");
    std::fs::write(&a, "x\n").unwrap();
    let script = format!("settle\nkey ctrl+end\ntype DIRTY\ncmd renameFile {{\"path\":{}}}\nkey ctrl+a\ntype renamed.txt\nkey enter\n\
         wait-for 3000 /active/title == \"renamed.txt\"\nassert-state /active/dirty true\nkey ctrl+s\nwait-for 3000 /active/dirty == false",
        js(&a)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{st}");
    assert!(!a.exists(), "the old name was recreated");
    assert_eq!(read(&e.ws.join("renamed.txt")), "x\nDIRTY");
    assert!(st["docEvents"].as_array().unwrap().iter().any(|x| x.as_str().unwrap().starts_with("renamed")));
    // Folder rename: documents below it move too.
    let dir = e.ws.join("dir");
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("f.txt");
    std::fs::write(&f, "f\n").unwrap();
    let script = format!("settle\nkey ctrl+end\ntype EDIT\ncmd renameFile {{\"path\":{}}}\nkey ctrl+a\ntype moved\nkey enter\n\
         wait-for 3000 /active/path == {}\nkey ctrl+s\nwait-for 3000 /active/dirty == false",
        js(&dir),
        js(&e.ws.join("moved/f.txt"))
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{st}");
    assert!(!dir.exists(), "old folder resurrected");
    assert_eq!(read(&e.ws.join("moved/f.txt")), "f\nEDIT");
}

/// A dirty document whose file is deleted stays open as an unsaved buffer marked deleted.
#[test]
fn deleting_an_open_dirty_file_keeps_the_buffer() {
    let e = env();
    let a = e.ws.join("a.txt");
    std::fs::write(&a, "keep\n").unwrap();
    let script = format!("settle\nkey ctrl+end\ntype MORE\ncmd deleteFile {{\"path\":{}}}\nassert-state /modal/buttons [\"Move to Trash\",\"Cancel\"]\nkey enter\n\
         wait-for 3000 /active/deleted == true\nassert-state /active/dirty true\nassert-text keep\\nMORE\n\
         cmd workbench.action.closeActiveEditor\nassert-state /modal/buttons [\"Save\",\"Don't Save\",\"Cancel\"]\nkey escape",
        js(&a)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{st}");
    assert!(!a.exists());
    assert_eq!(st["tabs"].as_array().map(|t| t.len()), Some(1));
}

/// Save As onto an existing file confirms the overwrite and merges with the document that
/// was open there (one path <=> one document).
#[test]
fn save_as_to_an_open_existing_path_confirms_and_merges() {
    let e = env();
    let b = e.ws.join("b.txt");
    std::fs::write(&b, "old b\n").unwrap();
    // A system dialog that did not ask "replace?" itself: ours asks.
    let save_as = format!("cmd workbench.action.files.saveAs\ndialog pick-noconfirm {}", p(&b));
    // Cancel: nothing written.
    let script = format!("settle\ncmd workbench.action.files.newUntitledFile\ntype NEW\n{save_as}\nassert-state /modal/buttons [\"Replace\",\"Cancel\"]\nkey escape\nsettle");
    let (code, err, _) = run(&e, &script, &[&p(&e.ws), &p(&b)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(read(&b), "old b\n");
    // Replace: written, and b.txt is represented by exactly one document.
    let script = format!(
        "settle\ncmd workbench.action.files.newUntitledFile\ntype NEW\n{save_as}\nassert-state /modal/default \"Cancel\"\nkey tab\nkey enter\nwait-for 3000 /active/dirty == false\n\
         cmd workbench.action.quickOpen\ntype b.txt\nsettle\nkey enter\nsettle"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&b)]);
    assert_eq!(code, 0, "{err}\n{st}");
    assert_eq!(read(&b), "NEW");
    let docs: Vec<&Value> = st["docs"].as_array().unwrap().iter().filter(|d| d["title"] == "b.txt").collect();
    assert_eq!(docs.len(), 1, "two documents for one path: {}", st["docs"]);
    assert_eq!(st["tabs"].as_array().unwrap().iter().filter(|t| t["title"] == "b.txt").count(), 1, "{}", st["tabs"]);
    assert_eq!(st["active"]["path"], p(&b));
}

// ---------------------------------------------------------------------------- quit

/// Quit with several dirty documents: Cancel keeps running, Save All saves everything
/// (prompting for untitled ones; cancelling that prompt cancels the quit), Don't Save quits.
#[test]
fn quit_with_multiple_dirty_documents() {
    let e = env();
    let a = e.ws.join("a.txt");
    let b = e.ws.join("b.txt");
    std::fs::write(&a, "a\n").unwrap();
    std::fs::write(&b, "b\n").unwrap();
    let dirty_both = "settle\ncmd workbench.action.quickOpen\ntype a.txt\nsettle\nkey enter\nsettle\nkey ctrl+end\ntype A\n\
         cmd workbench.action.quickOpen\ntype b.txt\nsettle\nkey enter\nsettle\nkey ctrl+end\ntype B\nassert-state /tabs/1/dirty true";
    let quit = "cmd workbench.action.quit\nassert-state /modal/buttons [\"Save All\",\"Don't Save\",\"Cancel\"]";
    let (code, err, st) = run(&e, &format!("{dirty_both}\n{quit}\nkey escape\nassert-state /quitRequested false\nassert-state /pendingQuit false"), &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{st}");
    assert_eq!((read(&a), read(&b)), ("a\n".into(), "b\n".into()));
    let (code, err, st) = run(&e, &format!("{dirty_both}\n{quit}\nkey enter\nwait-for 5000 /quitRequested == true"), &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{st}");
    assert_eq!((read(&a), read(&b)), ("a\nA".into(), "b\nB".into()));
    // An untitled buffer: Save All asks for its path; Escape there cancels the quit.
    let script = format!(
        "{dirty_both}\ncmd workbench.action.files.newUntitledFile\ntype U\n{quit}\nkey enter\nwait-for 5000 /dialog/open == true\n\
         dialog cancel\nsettle\nassert-state /quitRequested false\nassert-state /pendingQuit false\nassert-state /modal null"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{st}");
    // The files with a path were saved before the untitled one asked for its path.
    assert_eq!((read(&a), read(&b)), ("a\nAA".into(), "b\nBB".into()));
    // Don't Save quits without writing.
    let (code, err, st) = run(&e, &format!("{dirty_both}\n{quit}\nkey right\nkey enter\nassert-state /quitRequested true"), &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{st}");
    assert_eq!((read(&a), read(&b)), ("a\nAA".into(), "b\nBB".into()), "Don't Save must not write");
}

/// "Changes" discard restores the working tree from the index: a staged-new-then-edited
/// file keeps its staged content, an MM file keeps its staged edit;
/// untracked files go to the trash.
#[test]
fn scm_discard_keeps_staged_content() {
    let e = env();
    repo(&e.ws);
    std::fs::write(e.ws.join("a.txt"), "head\n").unwrap();
    git(&e.ws, &["add", "-A"]);
    git(&e.ws, &["commit", "-q", "-m", "i"]);
    std::fs::write(e.ws.join("a.txt"), "staged\n").unwrap();
    git(&e.ws, &["add", "a.txt"]);
    std::fs::write(e.ws.join("a.txt"), "staged\nunstaged\n").unwrap();
    std::fs::write(e.ws.join("new.txt"), "new staged\n").unwrap();
    git(&e.ws, &["add", "new.txt"]);
    std::fs::write(e.ws.join("new.txt"), "new staged\nnew unstaged\n").unwrap();
    std::fs::write(e.ws.join("u.txt"), "untracked\n").unwrap();
    let scm = "/sidebarViews/2/state";
    let clean = |f: &str| format!("cmd git.clean {{\"path\":{}}}\nassert-state /modal/buttons [\"Discard Changes\",\"Cancel\"]\nkey tab\nkey enter", js(&e.ws.join(f)));
    let script = format!(
        "settle\nwait-for 5000 {scm}/badge >= 3\n{}\nwait-for 5000 {scm}/busy == 0\n{}\nwait-for 5000 {scm}/busy == 0\n{}\nwait-for 5000 {scm}/busy == 0\nsettle",
        clean("new.txt"),
        clean("a.txt"),
        clean("u.txt")
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["sidebarViews"][2]);
    assert_eq!(read(&e.ws.join("new.txt")), "new staged\n", "staged-new file lost");
    assert_eq!(read(&e.ws.join("a.txt")), "staged\n", "staged edit lost");
    assert!(!e.ws.join("u.txt").exists());
    // Untracked file is in the trash (XDG_DATA_HOME points into the temp dir).
    assert!(cfg!(windows) || e.xdg.join("Trash/files/u.txt").exists(), "untracked file not in the trash");
    let status = git(&e.ws, &["status", "--porcelain"]);
    assert!(status.contains("M  a.txt") && status.contains("A  new.txt"), "{status}");
}

/// Save As onto a document that is open AND dirty says so and
/// defaults to Cancel: the repro's Enter keeps the other document's unsaved edits.
#[test]
fn save_as_onto_a_dirty_open_document_defaults_to_cancel() {
    let e = env();
    let b = e.ws.join("b.txt");
    std::fs::write(&b, "disk b\n").unwrap();
    let script = format!(
        "settle\ncmd workbench.action.quickOpen\ntype b.txt\nsettle\nkey enter\nsettle\ntype MYEDITS\n\
         cmd workbench.action.files.newUntitledFile\nsettle\ntype NEWCONTENT\ncmd workbench.action.files.saveAs\nsettle\n\
         dialog pick {}\nsettle\nassert-state /modal/message \"'b.txt' is open with unsaved changes. Replace it and discard those changes?\"\n\
         assert-state /modal/default \"Cancel\"\nkey enter\nsettle\nassert-state /modal null\n\
         cmd workbench.action.quickOpen\ntype b.txt\nsettle\nkey enter\nsettle\nassert-text MYEDITSdisk b\nassert-state /active/dirty true",
        p(&b)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["docs"]);
    assert_eq!(read(&b), "disk b\n");
}

/// A queued dialog about a document that was closed meanwhile is dropped.
#[test]
fn queued_dialog_of_a_closed_document_is_dropped() {
    let e = env();
    let (a, b) = (e.ws.join("a.txt"), e.ws.join("b.txt"));
    std::fs::write(&a, "a\n").unwrap();
    std::fs::write(&b, "b\n").unwrap();
    let script = format!(
        "settle\ncmd workbench.action.quickOpen\ntype a.txt\nsettle\nkey enter\nsettle\nkey ctrl+end\ntype A\n\
         cmd workbench.action.quickOpen\ntype b.txt\nsettle\nkey enter\nsettle\nkey ctrl+end\ntype B\n\
         write-file {b} XB\\n\nkey ctrl+s\nwait-for 5000 /modal/message contains \"b.txt\"\n\
         write-file {a} XA\\n\ncmd workbench.action.files.saveAll\nwait-for 5000 /modalQueue/0 contains \"a.txt\"\n\
         cmd workbench.action.files.revert {{\"doc\": 1}}\nwait-for 5000 /docs/0/dirty == false\ncmd workbench.action.closeOtherEditors\nsettle\nassert-state /docs/1 null\n\
         advance 600\nkey escape\nsettle\nassert-state /modal null\nassert-state /modalQueue []",
        a = p(&a),
        b = p(&b)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}\n{}", st["modal"], st["docs"]);
}

/// Saving a document whose file was deleted on disk recreates the file and the
/// tab is no longer marked deleted.
#[test]
fn saving_a_deleted_document_clears_the_deleted_mark() {
    let e = env();
    let a = e.ws.join("a.txt");
    std::fs::write(&a, "a\n").unwrap();
    let script = format!("settle\ncmd workbench.action.quickOpen\ntype a.txt\nsettle\nkey enter\nsettle\ncmd deleteFile {{\"path\":{}}}\nkey enter\n\
         wait-for 5000 /active/deleted == true\nkey ctrl+s\nwait-for 5000 /active/deleted == false\nassert-state /tabs/0/deleted false\nassert-state /active/dirty false",
        js(&a)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["tabs"]);
    assert_eq!(read(&a), "a\n");
}

/// A read-only file under autosave shows one quiet status hint (no toast) while
/// it stays dirty.
#[test]
fn autosave_of_a_read_only_file_shows_a_status_hint() {
    let e = env_with(json!({ "files.autoSave": "afterDelay", "files.autoSaveDelay": 100 }));
    let a = e.ws.join("ro.txt");
    std::fs::write(&a, "ro\n").unwrap();
    if cfg!(windows) {
        let mut perm = std::fs::metadata(&a).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&a, perm).unwrap();
    } else {
        let _ = Command::new("chmod").args(["444", &p(&a)]).status();
    }
    let script = "settle\nkey ctrl+end\ntype X\nwait-for 5000 /statusById/status.editor.autosaveSkipped == \"Not auto-saved\"\n\
                  type Y\nsettle\nassert-state /active/dirty true";
    let (code, err, st) = run(&e, script, &[&p(&e.ws), &p(&a)]);
    let _ = Command::new("chmod").args(["644", &p(&a)]).status();
    assert_eq!(code, 0, "{err}\n{}", st["statusById"]);
    assert!(!st["notifications"].to_string().contains("read-only"), "no recurring toast: {}", st["notifications"]);
    assert_eq!(read(&a), "ro\n");
}

/// D2 [dlg_conflict2, dlg_conflict3]: keys typed in the editor just as a BACKGROUND dialog
/// pops up never answer it. (The only "changed on disk" dialog is the
/// question of a Save — raised in the background when the save's worker finds the change:
/// another program wrote the file and the user pressed Ctrl+S before the watcher said so.)
/// After the guard Enter takes the highlighted SAFE default (Cancel; the arrow does not
/// wrap), Overwrite needs a focus move.
#[test]
fn keys_typed_as_a_background_dialog_appears_never_answer_it() {
    let e = env();
    let a = e.ws.join("a.txt");
    std::fs::write(&a, "orig\n").unwrap();
    for keys in ["key tab\ntype fn x() {}\nkey enter", "key right\nkey enter", "key left\nkey enter\nkey enter"] {
        std::fs::write(&a, "orig\n").unwrap();
        let script = format!(
            "settle\ntype MY UNSAVED WORK \nsettle\nwrite-file {a} changed on disk\\n\nkey ctrl+s\nwait-for 5000 /modal/message contains \"changed on disk\"\n\
             assert-state /modal/background true\nassert-state /modal/guarded true\n{keys}\n\
             assert-state /modal/message \"'a.txt' has changed on disk since you opened it.\"\nassert-state /modal/selected \"Cancel\"\n\
             assert-text MY UNSAVED WORK\nassert-state /active/dirty true\n\
             advance 500\nassert-state /modal/guarded false\nkey right\nassert-state /modal/selected \"Cancel\"\n\
             key enter\nassert-state /modal null\nassert-text MY UNSAVED WORK\nassert-state /active/dirty true",
            a = p(&a)
        );
        let (code, err, st) = run_raw(&e, &script, &[&p(&e.ws), &p(&a)]);
        assert_eq!(code, 0, "{keys}: {err}\n{}", st["modal"]);
    }
    // A deliberate answer after the guard still works: focus move to Overwrite, Enter.
    std::fs::write(&a, "orig\n").unwrap();
    let script = format!(
        "settle\ntype MINE \nsettle\nwrite-file {a} changed on disk\\n\nkey ctrl+s\nwait-for 5000 /modal/message contains \"changed on disk\"\n\
         advance 450\nkey left\nkey left\nassert-state /modal/selected \"Overwrite\"\nassert-state /modal/primary \"Overwrite\"\nkey enter\n\
         wait-for 3000 /active/dirty == false\nassert-text MINEorig",
        a = p(&a)
    );
    let (code, err, st) = run_raw(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{}", st["modal"]);
}

/// A stray Tab + Enter right after Ctrl+W does not pick "Don't Save" (permanent loss);
/// the focused button is the one that carries the primary style; Don't Save is irreversible.
#[test]
fn close_prompt_ignores_keys_inside_the_guard_and_styles_the_focused_button() {
    let e = env();
    let a = e.ws.join("a.txt");
    std::fs::write(&a, "orig\n").unwrap();
    let script = "settle\nkey ctrl+end\ntype EDIT\nkey ctrl+w\nassert-state /modal/buttons [\"Save\",\"Don't Save\",\"Cancel\"]\n\
                  assert-state /modal/background false\nassert-state /modal/irreversible [\"Don't Save\"]\n\
                  key tab\nkey enter\nassert-state /modal/selected \"Save\"\nassert-state /modal/primary \"Save\"\n\
                  advance 400\nkey tab\nassert-state /modal/primary \"Don't Save\"\nassert-state /modal/default \"Save\"\n\
                  key escape\nassert-state /modal null\nassert-state /active/dirty true\nassert-text EDIT";
    let (code, err, st) = run_raw(&e, script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{}", st["modal"]);
    assert_eq!(read(&a), "orig\n");
}

/// Activation is press AND release on the same button, the press after the guard —
/// the second press of a double-click that lands on a dialog that just appeared does nothing.
#[test]
fn dialog_buttons_activate_on_release_of_a_press_made_after_the_guard() {
    let e = env();
    let a = e.ws.join("a.txt");
    std::fs::write(&a, "orig\n").unwrap();
    // Find the "Don't Save" button by asking the dump for its rectangle.
    let script = "settle\nkey ctrl+end\ntype EDIT\nkey ctrl+w\nassert-state /modal/buttons [\"Save\",\"Don't Save\",\"Cancel\"]";
    let (code, err, st) = run_raw(&e, script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}");
    let r = &st["modal"]["rects"][1];
    let (x, y) = (r[0].as_f64().unwrap() + r[2].as_f64().unwrap() / 2.0, r[1].as_f64().unwrap() + r[3].as_f64().unwrap() / 2.0);
    let script = format!(
        "settle\nkey ctrl+end\ntype EDIT\nkey ctrl+w\ndblclick {x} {y}\nassert-state /modal/buttons [\"Save\",\"Don't Save\",\"Cancel\"]\n\
         mousedown {x} {y}\nadvance 500\nmouseup {x} {y}\nassert-state /modal/buttons [\"Save\",\"Don't Save\",\"Cancel\"]\n\
         mousedown {x} {y}\nmouseup {x} {y}\nassert-state /modal null\nassert-state /docCount 0"
    );
    let (code, err, st) = run_raw(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{}", st["modal"]);
    assert_eq!(read(&a), "orig\n", "Don't Save");
}

/// Ctrl+W, Enter typed immediately saves and closes (the dialog was raised by
/// the user's own command; Enter targets the safe default "Save"); Ctrl+W, Tab, Enter
/// immediately leaves the dialog open and discards nothing.
#[test]
fn fast_enter_after_ctrl_w_saves_but_tab_then_enter_does_not() {
    let e = env();
    let a = e.ws.join("a.txt");
    std::fs::write(&a, "orig\n").unwrap();
    let script = "settle\nkey ctrl+end\ntype EDIT\nkey ctrl+w\nassert-state /modal/guarded true\nassert-state /modal/background false\nkey enter\n\
                  assert-state /modal null\nwait-for 3000 /docCount == 0";
    let (code, err, st) = run_raw(&e, script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{}", st["modal"]);
    assert!(read(&a).contains("EDIT"), "Save wrote the edit: {:?}", read(&a));
    // Tab, Enter immediately: still open, nothing discarded or saved.
    std::fs::write(&a, "orig\n").unwrap();
    let script = "settle\nkey ctrl+end\ntype EDIT\nkey ctrl+w\nkey tab\nkey enter\nassert-state /modal/message \"Do you want to save the changes you made to a.txt?\"\n\
                  assert-state /modal/selected \"Save\"\nassert-state /active/dirty true\nkey escape\nassert-state /modal/guarded true";
    let (code, err, st) = run_raw(&e, script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{}", st["modal"]);
    assert_eq!(read(&a), "orig\n", "nothing saved or discarded");
    // A BACKGROUND dialog ignores an immediate Enter (and a user-raised one takes Escape only
    // after the guard).
    std::fs::write(&a, "orig\n").unwrap();
    let script = format!(
        "settle\ntype MINE \nsettle\nwrite-file {a} changed on disk\\n\nkey ctrl+s\nwait-for 5000 /modal/message contains \"changed on disk\"\n\
         assert-state /modal/background true\nkey enter\nassert-state /modal/guarded true\nassert-state /active/dirty true\nassert-text MINE",
        a = p(&a)
    );
    let (code, err, st) = run_raw(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{}", st["modal"]);
}

/// After the guard, Enter on the highlighted safe default of a background
/// dialog answers it (Cancel: nothing is replaced) instead of being ignored.
#[test]
fn background_dialog_takes_enter_on_its_safe_default_after_the_guard() {
    let e = env();
    let a = e.ws.join("a.txt");
    std::fs::write(&a, "orig\n").unwrap();
    let script = format!(
        "settle\ntype MINE \nsettle\nwrite-file {a} changed on disk\\n\nkey ctrl+s\nwait-for 5000 /modal/message contains \"changed on disk\"\n\
         advance 500\nassert-state /modal/selected \"Cancel\"\nkey enter\nassert-state /modal null\nassert-text MINE\nassert-state /active/dirty true",
        a = p(&a)
    );
    let (code, err, st) = run_raw(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{}", st["modal"]);
}

/// Regaining window focus restarts the guard, so the click (or Enter) that
/// brings the window back cannot answer a dialog that appeared while unfocused.
#[test]
fn regaining_focus_restarts_the_dialog_guard() {
    let e = env();
    let a = e.ws.join("a.txt");
    std::fs::write(&a, "orig\n").unwrap();
    let script = format!(
        "settle\ntype MINE \nsettle\nwrite-file {a} changed on disk\\n\nkey ctrl+s\nblur\nwait-for 5000 /modal/message contains \"changed on disk\"\n\
         advance 5000\nassert-state /modal/guarded false\nfocus\nassert-state /modal/guarded true\nkey tab\nkey enter\n\
         assert-state /modal/message \"'a.txt' has changed on disk since you opened it.\"\nassert-state /modal/selected \"Cancel\"\nassert-text MINE\n\
         advance 500\nassert-state /modal/guarded false\nkey left\nassert-state /modal/selected \"Compare\"",
        a = p(&a)
    );
    let (code, err, st) = run_raw(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{}", st["modal"]);
}
