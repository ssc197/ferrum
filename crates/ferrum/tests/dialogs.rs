//! File dialogs end to end: the real `ferrum` binary in scripted headless mode, where the
//! system dialog is a fake that blocks on its own thread exactly like a real one until the
//! script answers it (`dialog pick <path>...` / `pick-noconfirm` / `cancel` / `unavailable`).
//! Nothing here can open a window or a real dialog.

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
    trust(&e, &e.ws.clone());
    e
}

fn env() -> Env {
    env_with(json!({}))
}

fn trust(e: &Env, ws: &Path) {
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), ws, false).unwrap();
}

fn p(path: &Path) -> String {
    let s = path.to_string_lossy().into_owned();
    if cfg!(windows) { s.replace('/', "\\") } else { s }
}

fn js(path: &Path) -> String {
    serde_json::to_string(&p(path)).unwrap()
}

/// Pause before keys / clicks (the dialog input guard has elapsed, like a real user).
fn deliberate(script: &str) -> String {
    let mut out = String::new();
    for line in script.lines() {
        let op = line.split_whitespace().next().unwrap_or("");
        if ["key", "click"].contains(&op) {
            out.push_str("advance 500\n");
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn run(e: &Env, script: &str, args: &[&str]) -> (i32, String, Value) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::SeqCst);
    let state = e.root.join(format!("state-{n}.json"));
    let script_path = e.root.join(format!("script-{n}.txt"));
    std::fs::write(&script_path, format!("{}\ndump-state {}\n", deliberate(script), state.display())).unwrap();
    let out = common::output(Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .arg("--no-render")
        .arg("--script")
        .arg(&script_path)
        .args(args)
        .env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", std::path::Path::new(&e.cfg).join("state"))
        .env("XDG_DATA_HOME", &e.xdg)
        .env("HOME", &e.root)
        .env("FERRUM_LOG", "warn")
        );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let v = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), stderr, v)
}

/// A JSON list of quick-input item labels (separators are `\\` on Windows: encode, never splice).
fn items(labels: &[&str]) -> String {
    serde_json::to_string(labels).unwrap()
}

fn read_json(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

/// Open Folder: the dialog starts in the active file's folder; while it is "open" the
/// editor keeps taking keys and repainting (no modal of ours blocks input), the status bar
/// says a dialog is open; the pick switches folders through the usual flow.
#[test]
fn open_folder_keeps_the_ui_responsive_and_routes_the_pick() {
    let e = env();
    let src = e.ws.join("src");
    std::fs::create_dir_all(&src).unwrap();
    let a = src.join("a.txt");
    std::fs::write(&a, "hello\n").unwrap();
    let ws2 = e.root.join("ws2");
    std::fs::create_dir_all(&ws2).unwrap();
    trust(&e, &ws2);
    let mid = e.root.join("mid.json");
    let script = format!(
        "settle\ncmd workbench.action.files.openFolder\nassert-state /dialog/open true\nassert-state /dialog/purpose \"openFolder\"\n\
         assert-state /dialog/request/startDir {}\nassert-state /modal null\nassert-state /quickInput null\n\
         key ctrl+end\ntype typed while open\nassert-text typed while open\nassert-state /statusById/status.fileDialog \"Waiting for the file dialog\"\n\
         dump-state {}\nkey ctrl+s\nsettle\ndialog pick {}\nwait-for 5000 /workspace == {}\n\
         assert-state /dialog/open false\nassert-state /statusById/status.fileDialog null\nassert-state /dialog/last/backend \"fake\"",
        js(&src),
        mid.display(),
        p(&ws2),
        js(&ws2)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{}", st["dialog"]);
    let m = read_json(&mid);
    assert!(m["redraws"].as_u64().unwrap() > 0, "frames were requested while the dialog was open");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "hello\ntyped while open", "saving works while the dialog is open");
    // The folder the dialog ended in is remembered (next start folder without a file / folder).
    let state: Value = read_json(&e.cfg.join("state.json"));
    assert_eq!(state["last_dialog_dir"], json!(p(&ws2)));
}

/// Without a file or folder the start folder is the last dialog folder, else home.
#[test]
fn start_folder_falls_back_to_last_then_home() {
    let e = env();
    let (code, err, st) = run(&e, "settle\ncmd workbench.action.files.openFolder\ndialog cancel", &[]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["dialog"]["last"]["result"], "cancelled");
    let ws2 = e.root.join("ws2");
    std::fs::create_dir_all(&ws2).unwrap();
    // Home first (HOME = the temp root here; Windows takes the profile folder from the
    // known-folder API, which ignores HOME, so there it is the real profile).
    let home = if cfg!(windows) { PathBuf::from(std::env::var_os("USERPROFILE").expect("USERPROFILE")) } else { e.root.clone() };
    let (code, err, _) = run(&e, &format!("settle\ncmd workbench.action.files.openFolder\nassert-state /dialog/request/startDir {}\ndialog cancel", js(&home)), &[]);
    assert_eq!(code, 0, "{err}");
    std::fs::write(e.cfg.join("state.json"), json!({ "last_dialog_dir": p(&ws2) }).to_string()).unwrap();
    let (code, err, _) = run(&e, &format!("settle\ncmd workbench.action.files.openFile\nassert-state /dialog/request/startDir {}\ndialog cancel", js(&ws2)), &[]);
    assert_eq!(code, 0, "{err}");
    // A workspace beats the last folder.
    let (code, err, _) = run(&e, &format!("settle\ncmd workbench.action.files.openFile\nassert-state /dialog/request/startDir {}\ndialog cancel", js(&e.ws)), &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
}

/// A second request while one is open is ignored; cancel leaves everything as it was and
/// leaves no timer or wake behind (energy).
#[test]
fn second_request_ignored_cancel_changes_nothing_and_costs_no_wakes() {
    let e = env();
    let a = e.ws.join("a.txt");
    std::fs::write(&a, "x\n").unwrap();
    let before = e.root.join("before.json");
    let script = format!(
        "settle\ncmd workbench.action.files.openFolder\ncmd workbench.action.files.openFile\nkey ctrl+k ctrl+o\n\
         assert-state /dialog/started 1\nassert-state /dialog/ignored 2\nassert-state /dialog/purpose \"openFolder\"\n\
         dialog cancel\nsettle\nassert-state /dialog/open false\nassert-state /workspace {}\nassert-state /modal null\nassert-state /quickInput null\n\
         assert-state /timers []\ndump-state {}\nwait 1500",
        js(&e.ws),
        before.display()
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{}", st["dialog"]);
    let b = read_json(&before);
    assert_eq!(st["wakes"], b["wakes"], "no wake after the dialog closed");
    assert_eq!(st["redraws"], b["redraws"], "no frame after the dialog closed");
    assert_eq!(st["timers"], json!([]));
    assert_eq!(st["tabs"].as_array().unwrap().len(), 1);
}

/// Open File: picks open as editors; a FIFO or a folder picked as a file is refused.
#[test]
fn open_file_routes_and_validates() {
    let e = env();
    let a = e.ws.join("a.txt");
    let b = e.ws.join("b.txt");
    std::fs::write(&a, "A\n").unwrap();
    std::fs::write(&b, "B\n").unwrap();
    let (code, err, st) = run(&e, &format!("settle\nkey ctrl+o\ndialog pick {} {}\nsettle", p(&a), p(&b)), &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    let titles: Vec<&str> = st["tabs"].as_array().unwrap().iter().filter_map(|t| t["title"].as_str()).collect();
    assert_eq!(titles, ["a.txt", "b.txt"]);
    let e = env();
    let (code, err, st) = run(&e, &format!("settle\nkey ctrl+o\ndialog pick {}\nsettle", p(&e.ws)), &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["tabs"], json!([]));
    assert!(st["notifications"].to_string().contains("is a folder"), "{}", st["notifications"]);
    #[cfg(unix)]
    {
        let fifo = e.ws.join("fifo");
        assert!(Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        let (code, err, st) = run(&e, &format!("settle\nkey ctrl+o\ndialog pick {}\nsettle", p(&fifo)), &[&p(&e.ws)]);
        assert_eq!(code, 0, "{err}");
        assert_eq!(st["tabs"], json!([]));
        assert!(st["notifications"].to_string().contains("not a regular file"), "{}", st["notifications"]);
    }
}

/// Save As: the system dialog's own "replace?" is not asked twice; ours stays for the
/// cases only we know (the target is open with unsaved changes) and for dialogs that did
/// not ask. Cancel keeps the document untitled and dirty.
#[test]
fn save_as_confirmation_combinations() {
    let e = env();
    let t = e.ws.join("t.txt");
    let new_doc = "settle\ncmd workbench.action.files.newUntitledFile\ntype NEW\nkey ctrl+shift+s\nassert-state /dialog/purpose \"saveAs\"";
    // 1. New file, cancelled: nothing written, still dirty.
    let (code, err, st) = run(&e, &format!("{new_doc}\ndialog cancel\nsettle\nassert-state /active/dirty true\nassert-state /modal null"), &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["dialog"]);
    assert!(!t.exists());
    // 2. New file, not existing: written, no question.
    let (code, err, _) = run(&e, &format!("{new_doc}\ndialog pick {}\nwait-for 3000 /active/dirty == false\nassert-state /modal null", p(&t)), &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&t).unwrap(), "NEW");
    // 3. Existing, the system dialog confirmed: no second question.
    std::fs::write(&t, "old").unwrap();
    let (code, err, _) = run(&e, &format!("{new_doc}\ndialog pick {}\nwait-for 3000 /active/dirty == false\nassert-state /modal null", p(&t)), &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&t).unwrap(), "NEW");
    // 4. Existing, the dialog did not confirm: ours asks (Cancel default).
    std::fs::write(&t, "old").unwrap();
    let (code, err, _) = run(&e, &format!("{new_doc}\ndialog pick-noconfirm {}\nassert-state /modal/buttons [\"Replace\",\"Cancel\"]\nassert-state /modal/default \"Cancel\"\nkey escape\nsettle", p(&t)), &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&t).unwrap(), "old");
    // 5. Open in another editor with unsaved changes: asked even after the dialog confirmed.
    let script = format!(
        "settle\ncmd workbench.action.quickOpen\ntype t.txt\nsettle\nkey enter\nsettle\ntype DIRTY\n{new_doc}\ndialog pick {}\n\
         assert-state /modal/message \"'t.txt' is open with unsaved changes. Replace it and discard those changes?\"\nkey escape\nsettle",
        p(&t)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["modal"]);
    assert_eq!(std::fs::read_to_string(&t).unwrap(), "old");
    // 6. Open in a clean editor + confirmed: replaced, one document for the path.
    let script = format!("settle\ncmd workbench.action.quickOpen\ntype t.txt\nsettle\nkey enter\nsettle\n{new_doc}\ndialog pick {}\nwait-for 3000 /active/dirty == false\nassert-state /modal null", p(&t));
    let (code, err, st) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&t).unwrap(), "NEW");
    assert_eq!(st["docs"].as_array().unwrap().iter().filter(|d| d["title"] == "t.txt").count(), 1);
    // 7. A picked folder / device is refused, the document stays untitled.
    let (code, err, st) = run(&e, &format!("{new_doc}\ndialog pick {}\nsettle", p(&e.ws)), &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["active"]["path"], Value::Null);
}

/// Our own dialogs wait while the system dialog is open (none is shown on top of it).
#[test]
fn our_dialogs_wait_behind_the_system_dialog() {
    let e = env();
    let a = e.ws.join("a.txt");
    std::fs::write(&a, "one\n").unwrap();
    let script = format!(
        "settle\nkey ctrl+end\ntype MINE\nwrite-file {} changed on disk\\n\nkey ctrl+s\ncmd workbench.action.files.openFile\nwait 600\nsettle\n\
         assert-state /modal null\nwait-for 3000 /modalQueue != []\ndialog cancel\nsettle\nassert-state /modal/buttons [\"Overwrite\",\"Compare\",\"Cancel\"]",
        p(&a)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{} {}", st["modal"], st["modalQueue"]);
}

/// Unavailable system dialog -> the built-in dialog; `files.simpleDialog.enable` forces it.
#[test]
fn fallback_to_the_simple_dialog() {
    let e = env();
    let ws2 = e.root.join("ws2");
    std::fs::create_dir_all(ws2.join("inner")).unwrap();
    trust(&e, &ws2);
    let sep = std::path::MAIN_SEPARATOR;
    let script = format!(
        "settle\ncmd workbench.action.files.openFolder\ndialog unavailable no helper\nsettle\nassert-state /quickInput/mode \"path\"\n\
         assert-state /dialog/fallbacks 1\nkey ctrl+a\ntype {}{sep}\nsettle\nassert-state /quickInput/items/0 \"Open this folder\"\nkey enter\nwait-for 5000 /workspace == {}",
        p(&ws2).replace('\\', "/"),
        js(&ws2)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["quickInput"]);
    let e2 = env_with(json!({ "files.simpleDialog.enable": true }));
    let (code, err, st) = run(&e2, "settle\ncmd workbench.action.files.openFolder\nsettle\nassert-state /quickInput/mode \"path\"\nassert-state /dialog/started 0", &[&p(&e2.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["dialog"]);
}

/// Simple dialog: live listing, folders with a separator, hidden entries only for a dot,
/// Tab completes, `..`, Enter descends into folders (Open File) and opens files; a huge
/// folder is capped.
#[test]
fn simple_dialog_completion() {
    let e = env_with(json!({ "files.simpleDialog.enable": true }));
    let d = e.ws.join("proj");
    std::fs::create_dir_all(d.join("src")).unwrap();
    std::fs::create_dir_all(d.join(".git")).unwrap();
    std::fs::write(d.join("src").join("main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(d.join("Cargo.toml"), "[package]\n").unwrap();
    std::fs::write(d.join(".env"), "X=1\n").unwrap();
    let s = std::path::MAIN_SEPARATOR;
    let dir = format!("{}{s}", p(&d)).replace('\\', "/");
    let script = format!(
        "settle\ncmd workbench.action.files.openFile\nkey ctrl+a\ntype {dir}\nsettle\n\
         assert-state /quickInput/items {}\n\
         type .\nsettle\nassert-state /quickInput/items {}\nkey backspace\ntype s\nsettle\n\
         key tab\nsettle\nassert-state /quickInput/text {}\nassert-state /quickInput/items {}\n\
         key enter\nsettle\nassert-state /active/title \"main.rs\"",
        items(&[&format!("..{s}"), &format!("src{s}"), "Cargo.toml"]),
        items(&[&format!("..{s}"), &format!(".git{s}"), ".env"]),
        serde_json::to_string(&format!("{dir}src{s}")).unwrap(),
        items(&[&format!("..{s}"), "main.rs"]),
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["quickInput"]);
    // Enter on a folder descends (Open File); `..` goes up; Escape cancels.
    let script = format!(
        "settle\ncmd workbench.action.files.openFile\nkey ctrl+a\ntype {dir}sr\nsettle\nkey enter\nsettle\nassert-state /quickInput/text {}\n\
         key up\nkey enter\nsettle\nassert-state /quickInput/text {}\nkey escape\nassert-state /quickInput null",
        serde_json::to_string(&format!("{dir}src{s}")).unwrap(),
        // `..` rewrites the text from the resolved folder: native separators.
        serde_json::to_string(&format!("{}{s}", p(&d))).unwrap(),
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["quickInput"]);
    // A huge folder: the listing is capped, typing is never blocked.
    let big = e.ws.join("big");
    std::fs::create_dir_all(&big).unwrap();
    for i in 0..5100 {
        std::fs::write(big.join(format!("f{i:05}")), "").unwrap();
    }
    let script = format!(
        "settle\ncmd workbench.action.files.openFile\nkey ctrl+a\ntype {}/\nwait-for 5000 /quickInput/message contains \"first 5000\"\ntype f0001\nsettle\nassert-state /quickInput/items/0 \"f00010\"",
        p(&big).replace('\\', "/")
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["quickInput"]);
}

/// Simple Save As: the typed name is saved (our overwrite question applies).
#[test]
fn simple_dialog_save_as() {
    let e = env_with(json!({ "files.simpleDialog.enable": true }));
    let t = e.ws.join("out.txt");
    let script = format!("settle\ncmd workbench.action.files.newUntitledFile\ntype NEW\nkey ctrl+s\nsettle\nassert-state /quickInput/mode \"path\"\nkey ctrl+a\ntype {}\nsettle\nkey enter\nwait-for 3000 /active/dirty == false", p(&t).replace('\\', "/"));
    let (code, err, st) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["quickInput"]);
    assert_eq!(std::fs::read_to_string(&t).unwrap(), "NEW");
    let script = format!("settle\ncmd workbench.action.files.newUntitledFile\ntype NEWER\nkey ctrl+s\nsettle\nkey ctrl+a\ntype {}\nsettle\nkey enter\nassert-state /modal/buttons [\"Replace\",\"Cancel\"]\nkey escape\nsettle", p(&t).replace('\\', "/"));
    let (code, err, _) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&t).unwrap(), "NEW");
}

/// Quitting with a dialog open closes it (never waits for it) and quits.
#[test]
fn quit_with_a_dialog_open() {
    let e = env();
    let t0 = std::time::Instant::now();
    let (code, err, st) = run(&e, "settle\ncmd workbench.action.files.openFolder\nassert-state /dialog/open true\ncmd workbench.action.quit\nassert-state /quitRequested true\nassert-state /dialog/open false", &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["dialog"]);
    assert_eq!(st["dialog"]["last"]["by"], "app");
    assert!(t0.elapsed() < std::time::Duration::from_secs(20));
    // Save As open, then quit with the untitled document dirty: the save stops, quit asks.
    let (code, err, st) = run(&e, "settle\ncmd workbench.action.files.newUntitledFile\ntype U\nkey ctrl+shift+s\ncmd workbench.action.quit\nassert-state /dialog/open false\nassert-state /modal/buttons [\"Save All\",\"Don't Save\",\"Cancel\"]", &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["modal"]);
}

/// The Explorer's empty state has an "Open Folder" button that opens the dialog.
#[test]
fn explorer_empty_state_button() {
    let e = env();
    let probe = e.root.join("probe.json");
    let (code, err, _) = run(&e, &format!("settle\ncmd workbench.view.explorer\nsettle\ndump-state {}", probe.display()), &[]);
    assert_eq!(code, 0, "{err}");
    let st = read_json(&probe);
    let ex = st["sidebarViews"].as_array().unwrap().iter().find(|v| v["id"] == "workbench.view.explorer").unwrap();
    let r = ex["state"]["openFolderButton"].as_array().expect("button rect").iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
    let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    let (code, err, st) = run(&e, &format!("settle\ncmd workbench.view.explorer\nsettle\nclick {x} {y}\nassert-state /dialog/purpose \"openFolder\"\ndialog cancel"), &[]);
    assert_eq!(code, 0, "{err}\n{}", st["dialog"]);
}

/// File > New Window (Ctrl+Shift+N, VS Code's binding): asks for a new window; a scripted
/// (headless) run records the request instead of starting a process. `--new-window` opens
/// an empty window: the last folder is not restored.
#[test]
fn ctrl_shift_n_requests_a_new_window_and_new_window_starts_empty() {
    let e = env();
    let script = "settle\nkey ctrl+shift+n\nsettle\nassert-state /newWindowsRequested 1\ncmd workbench.action.newWindow\nassert-state /newWindowsRequested 2";
    let (code, err, st) = run(&e, script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["newWindowsRequested"]);
    assert_eq!(st["workspace"], json!(p(&e.ws)), "this window keeps its folder");
    let (code, err, st) = run(&e, "settle", &["--new-window"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["workspace"], Value::Null, "a new window opens without a folder: {}", st["workspace"]);
}
