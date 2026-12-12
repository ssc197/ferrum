//! End-to-end tests: run the `ferrum` binary in scripted headless mode (`--no-render`)
//! against temporary workspaces and check files / dumped state.

mod common;

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
}

fn env() -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().to_path_buf();
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    // These tests run in Restricted Mode (decision recorded: no trust prompt).
    record_trust(&cfg, &ws, false);
    Env { _dir: dir, root, ws, cfg }
}

/// Record a workspace-trust decision for `ws` (a folder with no decision gets the trust
/// prompt on first open).
fn record_trust(cfg: &Path, ws: &Path, trusted: bool) {
    // Decisions carry the folder's identity (device + inode); written by the app's own code.
    let store = cfg.join("workspace-trust.json");
    let _ = std::fs::remove_file(&store);
    ferrum::trust::record_to(&store, ws, trusted).unwrap();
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

/// Run `script` (a `dump-state` step is appended) and return (exit code, stderr, state).
fn run(e: &Env, script: &str, args: &[&str]) -> (i32, String, Value) {
    let state = e.root.join(format!("state-{}.json", rand_suffix()));
    let script_path = e.root.join(format!("script-{}.txt", rand_suffix()));
    std::fs::write(&script_path, format!("{}\ndump-state {}\n", deliberate(script), state.display())).unwrap();
    let out = common::output(Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .arg("--no-render")
        .arg("--script")
        .arg(&script_path)
        .args(args)
        .env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", std::path::Path::new(&e.cfg).join("state"))
        .env("FERRUM_LOG", "warn")
        );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let v = std::fs::read_to_string(&state)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), stderr, v)
}

fn rand_suffix() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::SeqCst) * 1000 + std::process::id() as u64 % 1000
}

fn p(path: &Path) -> String {
    // Windows: `ws.join("src/main.rs")` keeps the `/`; the app reports native separators.
    let s = path.to_string_lossy().into_owned();
    if cfg!(windows) { s.replace('/', "\\") } else { s }
}

#[test]
fn typing_undo_redo() {
    let e = env();
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "hello\n").unwrap();
    let (code, err, st) = run(
        &e,
        "settle\nkey ctrl+end\ntype world\nassert-text hello\\nworld\nkey ctrl+z\nassert-no-text world\nkey ctrl+y\nassert-text world",
        &[&p(&e.ws), &p(&f)],
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["active"]["dirty"], Value::Bool(true));
    assert_eq!(st["active"]["cursors"][0]["line"], 2);
}

#[test]
fn multi_cursor_ctrl_d_and_escape() {
    let e = env();
    let f = e.ws.join("m.rs");
    std::fs::write(&f, "let foo = 1;\nlet bar = foo + foo;\n").unwrap();
    let script = "settle\nkey ctrl+right\nkey right\nkey ctrl+d\nkey ctrl+d\nkey ctrl+d\ntype qux\nassert-text let qux = 1;\\nlet bar = qux + qux;";
    let (code, err, st) = run(&e, script, &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["active"]["cursors"].as_array().map(|a| a.len()), Some(3));
    let (code, err, st) = run(&e, "settle\nkey ctrl+shift+l\nkey escape\nkey escape", &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["active"]["cursors"].as_array().map(|a| a.len()), Some(1));
}

#[test]
fn save_preserves_crlf_and_untitled_save_as() {
    let e = env();
    let f = e.ws.join("crlf.txt");
    std::fs::write(&f, "one\r\ntwo\r\n").unwrap();
    let (code, err, _) = run(&e, "settle\nkey ctrl+end\ntype three\nkey ctrl+s\nsettle", &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "one\r\ntwo\r\nthree");
    // Untitled -> Save As prompt.
    let target = e.ws.join("new.txt");
    let script = format!("settle\nkey ctrl+n\ntype fresh\nkey ctrl+s\ndialog pick {}\nsettle", p(&target));
    let (code, err, st) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "fresh");
    assert_eq!(st["active"]["dirty"], Value::Bool(false));
}

#[test]
fn find_and_replace() {
    let e = env();
    let f = e.ws.join("f.txt");
    std::fs::write(&f, "apple banana apple cherry apple\n").unwrap();
    let script = "settle\nkey ctrl+f\ntype apple\nassert-state /active/find/matches 3\nassert-state /active/find/label \"1 of 3\"\nkey enter\nassert-state /active/find/label \"2 of 3\"\nkey shift+enter\nassert-state /active/find/label \"1 of 3\"\ncmd editor.action.toggleFindReplace\ntype pear\ncmd editor.action.replaceAll\nassert-text pear banana pear cherry pear\nkey escape";
    let (code, err, st) = run(&e, script, &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["active"]["find"]["visible"], Value::Bool(false));
}

#[test]
fn quick_open_opens_file_at_line() {
    let e = env();
    std::fs::write(e.ws.join("src/target_file.rs"), "fn a() {}\nfn b() {}\nfn c() {}\n").unwrap();
    std::fs::write(e.ws.join("other.txt"), "x").unwrap();
    let (code, err, st) = run(&e, "settle\nkey ctrl+p\ntype target_file:3\nsettle\nkey enter\nsettle", &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert!(st["active"]["path"].as_str().unwrap_or("").ends_with("target_file.rs"), "{st}");
    assert_eq!(st["active"]["cursors"][0]["line"], 3);
    assert_eq!(st["active"]["language"], "rust");
}

#[test]
fn palette_runs_command_and_goto_line() {
    let e = env();
    let f = e.ws.join("g.txt");
    std::fs::write(&f, "1\n2\n3\n4\n5\n6\n").unwrap();
    let (code, err, st) = run(&e, "settle\nkey ctrl+shift+p\ntype toggle panel visibility\nkey enter", &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["panelVisible"], Value::Bool(true));
    assert_eq!(st["quickInput"], Value::Null);
    let (code, err, st) = run(&e, "settle\nkey ctrl+g\ntype 5\nkey enter", &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["active"]["cursors"][0]["line"], 5);
}

#[test]
fn chords_when_contexts_and_user_keybindings() {
    let e = env();
    let f = e.ws.join("k.txt");
    std::fs::write(&f, "abc\n").unwrap();
    std::fs::write(
        e.cfg.join("keybindings.json"),
        r#"// user overrides
        [
          { "key": "ctrl+b", "command": "-workbench.action.toggleSidebarVisibility" },
          { "key": "ctrl+k ctrl+k", "command": "workbench.action.toggleSidebarVisibility" },
          { "key": "ctrl+shift+d", "command": "editor.action.deleteLines", "when": "editorTextFocus" },
        ]"#,
    )
    .unwrap();
    let (code, err, st) = run(&e, "settle\nkey ctrl+b\nkey ctrl+shift+d", &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["sidebarVisible"], Value::Bool(true), "ctrl+b was removed");
    let (code, err, st) = run(&e, "settle\nkey ctrl+k ctrl+k\nassert-text abc", &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["sidebarVisible"], Value::Bool(false));
    // `when`: editor-only binding does nothing while the quick input has focus.
    let (code, err, _) = run(&e, "settle\nkey ctrl+p\nkey ctrl+shift+d\nkey escape\nassert-text abc", &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    // Chord opening the keybindings file.
    let (code, err, st) = run(&e, "settle\nkey ctrl+k ctrl+s\nsettle", &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert!(st["active"]["path"].as_str().unwrap_or("").ends_with("keybindings.json"));
}

#[test]
fn session_restore() {
    let e = env();
    let f = e.ws.join("s.txt");
    std::fs::write(&f, "a\nb\nc\nd\n").unwrap();
    let ws = p(&e.ws);
    let script = "settle\nkey ctrl+p\ntype s.txt\nsettle\nkey enter\nsettle\nkey down\nkey down\nkey right\ncmd workbench.action.togglePanel".to_string();
    let (code, err, _) = run(&e, &script, &[&ws]);
    assert_eq!(code, 0, "{err}");
    std::thread::sleep(std::time::Duration::from_millis(200));
    let (code, err, st) = run(&e, "settle", &[&ws]);
    assert_eq!(code, 0, "{err}");
    assert!(st["active"]["path"].as_str().unwrap_or("").ends_with("s.txt"), "{st}");
    assert_eq!(st["active"]["cursors"][0]["line"], 3);
    assert_eq!(st["active"]["cursors"][0]["col"], 2);
    assert_eq!(st["panelVisible"], Value::Bool(true));
}

#[test]
fn external_change_reloads_clean_buffer() {
    let e = env();
    let f = e.ws.join("ext.txt");
    std::fs::write(&f, "original\n").unwrap();
    let script = format!(
        "settle\nassert-text original\nwait 300\nwrite-file {} changed on disk\\n\nwait 800\nsettle\nassert-text changed on disk",
        p(&f)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["active"]["dirty"], Value::Bool(false));
}

#[test]
fn unsaved_close_prompts() {
    let e = env();
    let f = e.ws.join("u.txt");
    std::fs::write(&f, "x\n").unwrap();
    let (code, err, st) = run(&e, "settle\ntype y\nkey ctrl+w", &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert!(st["modal"]["message"].as_str().unwrap_or("").contains("save the changes"), "{st}");
    let (code, err, st) = run(&e, "settle\ntype y\nkey ctrl+w\nkey escape", &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["tabs"].as_array().map(|t| t.len()), Some(1));
    // Don't Save closes without writing.
    let (code, err, st) = run(&e, "settle\ntype y\nkey ctrl+w\nkey tab\nkey enter", &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["tabs"].as_array().map(|t| t.len()), Some(0));
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "x\n");
}

#[test]
fn explorer_keyboard_and_preview_tabs() {
    let e = env();
    std::fs::write(e.ws.join("b.txt"), "bbb").unwrap();
    std::fs::write(e.ws.join("c.txt"), "ccc").unwrap();
    // Focus explorer, move down past `src` to b.txt, open with Enter (pinned).
    let (code, err, st) = run(&e, "settle\nkey ctrl+shift+e\nkey home\nkey down\nkey enter\nsettle", &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert!(st["active"]["path"].as_str().unwrap_or("").ends_with("b.txt"), "{st}");
    assert_eq!(st["tabs"][0]["preview"], Value::Bool(false));
}

#[test]
fn line_commands() {
    let e = env();
    let f = e.ws.join("l.rs");
    std::fs::write(&f, "a\nb\nc\n").unwrap();
    let script = "settle\nkey alt+down\nassert-text b\\na\\nc\nkey shift+alt+down\nassert-text b\\na\\na\\nc\nkey ctrl+shift+k\nassert-text b\\na\\nc\nkey ctrl+home\nkey ctrl+/\nassert-text // b\nkey ctrl+/\nassert-no-text //\nkey ctrl+enter\ntype z\nassert-text b\\nz\\na\\nc";
    let (code, err, _) = run(&e, script, &[&p(&f)]);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn settings_live_reload_and_save_transforms() {
    let e = env();
    let f = e.ws.join("t.txt");
    std::fs::write(&f, "a  \nb\t").unwrap();
    std::fs::write(
        e.cfg.join("settings.json"),
        "{ \"files.trimTrailingWhitespace\": true, \"files.insertFinalNewline\": true }",
    )
    .unwrap();
    let settings = p(&e.cfg.join("settings.json"));
    let script = format!(
        "settle\nkey ctrl+end\ntype c\nkey ctrl+s\nsettle\nwait 200\nwrite-file {settings} {{ \"editor.fontSize\": 20, \"workbench.colorTheme\": \"Ferrum Light\" }}\nwait 900\nsettle"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "a\nb\tc\n");
    assert_eq!(st["editorFontSize"], 20.0);
    assert_eq!(st["theme"], "Ferrum Light");
}

#[test]
fn autosave_after_delay_and_eol_toggle() {
    let e = env();
    let f = e.ws.join("auto.txt");
    std::fs::write(&f, "x\n").unwrap();
    std::fs::write(e.cfg.join("settings.json"), r#"{ "files.autoSave": "afterDelay", "files.autoSaveDelay": 100 }"#).unwrap();
    let (code, err, st) = run(&e, "settle\ntype y\nwait 400\nsettle\ncmd ferrum.toggleEOL\nkey ctrl+s\nsettle", &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "yx\r\n");
    assert_eq!(st["active"]["eol"], "Crlf");
}

#[test]
fn reopen_closed_and_mru_switch() {
    let e = env();
    let a = e.ws.join("a1.txt");
    let b = e.ws.join("b1.txt");
    std::fs::write(&a, "A").unwrap();
    std::fs::write(&b, "B").unwrap();
    let (code, err, st) = run(&e, "settle\nkey ctrl+tab\nassert-text A\nkey ctrl+w\nassert-text B\nkey ctrl+shift+t\nsettle\nassert-text A", &[&p(&e.ws), &p(&a), &p(&b)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["tabs"].as_array().map(|t| t.len()), Some(2));
}

#[test]
fn binary_and_missing_files_do_not_crash() {
    let e = env();
    let bin = e.ws.join("x.bin");
    std::fs::write(&bin, [0u8, 1, 2, 3, 0, 255]).unwrap();
    let missing = e.ws.join("nope/new.txt");
    let (code, err, st) = run(&e, "settle\ntype hello", &[&p(&e.ws), &p(&bin)]);
    assert_eq!(code, 0, "{err}");
    assert!(st["active"]["readOnly"].is_string(), "{st}");
    let (code, err, st) = run(&e, "settle\ntype hi\nkey ctrl+s\nsettle", &[&p(&missing)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&missing).unwrap(), "hi");
    assert_eq!(st["active"]["dirty"], Value::Bool(false));
}

#[test]
fn a_dialog_appearing_mid_drag_clears_the_drag_and_the_autoscroll_timer() {
    let e = env();
    let f = e.ws.join("long.txt");
    std::fs::write(&f, "line\n".repeat(300)).unwrap();
    // Hold the button, pull the pointer below the text (arms the autoscroll timer), open a
    // dialog (quit with a dirty buffer): the mouse-up goes to the dialog.
    let script = "settle\ntype x\nmousedown 600 300\nmousemove 600 790\nassert-state /drag true\n\
         cmd workbench.action.quit\nassert-state /modal/buttons [\"Save All\",\"Don't Save\",\"Cancel\"]\n\
         mouseup 600 790\nassert-state /drag false\nassert-state /autoscrollTimer false\nkey escape";
    let (code, err, _) = run(&e, script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn window_focus_loss_clears_a_drag() {
    let e = env();
    let f = e.ws.join("long.txt");
    std::fs::write(&f, "line\n".repeat(300)).unwrap();
    let script = "settle\nmousedown 600 300\nmousemove 600 790\nassert-state /drag true\nblur\nassert-state /drag false\nassert-state /autoscrollTimer false";
    let (code, err, _) = run(&e, script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn autoscroll_stops_when_the_scroll_position_cannot_change() {
    let e = env();
    let f = e.ws.join("short.txt");
    std::fs::write(&f, "a\nb\nc\n").unwrap();
    // Nothing to scroll: the timer fires once and is not re-armed (it used to live forever).
    let script = "settle\nmousedown 600 100\nmousemove 600 790\nassert-state /autoscrollTimer true\nwait-for 2000 /autoscrollTimer == false\nmouseup 600 790";
    let (code, err, _) = run(&e, script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn find_matches_follow_edits_and_replace_one_never_acts_on_a_stale_list() {
    let e = env();
    let f = e.ws.join("n.txt");
    std::fs::write(&f, "needle one\nneedle two\nneedle three\n").unwrap();
    // After select-all + delete + typing the widget kept "2 of 3".
    let script = "settle\nkey ctrl+f\ntype needle\nkey enter\nkey escape\nkey ctrl+a\nkey backspace\ntype x\nassert-state /active/find/matches 0\n\
         key ctrl+f\nkey ctrl+a\ntype x\nassert-state /active/find/matches 1\nkey ctrl+h";
    let (code, err, st) = run(&e, script, &[&p(&e.ws), &f.to_string_lossy()]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["active"]["find"]["label"], "1 of 1");
}

#[test]
fn external_bom_change_is_picked_up_by_reload() {
    let e = env();
    let f = e.ws.join("bom.txt");
    std::fs::write(&f, "original\n").unwrap();
    // The external writer adds a UTF-8 BOM (U+FEFF at the start of the text).
    let script = format!(
        "settle\nassert-state /active/encoding \"Utf8\"\nwrite-file {} \u{feff}changed\\n\nwait-for 5000 /active/encoding == \"Utf8Bom\"\nassert-text changed\nassert-state /active/dirty false",
        p(&f)
    );
    let (code, err, _) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
}

#[cfg(target_os = "linux")]
#[test]
fn the_app_owns_a_single_inotify_instance() {
    // The language-server integration used to create a second watcher of its own.
    let e = env();
    let marker = e.root.join("marker");
    let script = e.root.join("hold.txt");
    std::fs::write(&script, format!("settle\nwrite-file {} up\nwait 4000\n", marker.display())).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .arg("--no-render")
        .arg("--script")
        .arg(&script)
        .arg(&e.ws)
        .env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", std::path::Path::new(&e.cfg).join("state"))
        .env("FERRUM_LOG", "error")
        .spawn()
        .expect("spawn ferrum");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !marker.exists() {
        assert!(std::time::Instant::now() < deadline, "app never reached the script");
        std::thread::yield_now();
    }
    let fds = std::fs::read_dir(format!("/proc/{}/fd", child.id())).unwrap();
    let inotify = fds
        .filter_map(|f| f.ok())
        .filter(|f| std::fs::read_link(f.path()).is_ok_and(|l| l.to_string_lossy().contains("inotify")))
        .count();
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(inotify, 1, "expected one inotify instance");
}

/// Like `run`, with a hard deadline (a hang is a failure, not a stuck test run).
fn run_deadline(e: &Env, script: &str, args: &[&str], secs: u64) -> (i32, String, Value) {
    let state = e.root.join(format!("state-{}.json", rand_suffix()));
    let script_path = e.root.join(format!("script-{}.txt", rand_suffix()));
    std::fs::write(&script_path, format!("{}\ndump-state {}\n", deliberate(script), state.display())).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .arg("--no-render")
        .arg("--script")
        .arg(&script_path)
        .args(args)
        .env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", std::path::Path::new(&e.cfg).join("state"))
        .env("FERRUM_LOG", "warn")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("run ferrum");
    let pid = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    let out = match rx.recv_timeout(std::time::Duration::from_secs(secs)) {
        Ok(o) => o.expect("wait"),
        Err(_) => {
            let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
            panic!("ferrum hung (no exit within {secs} s)");
        }
    };
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let v = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), stderr, v)
}

#[cfg(unix)]
fn mkfifo(p: &Path) {
    let ok = Command::new("mkfifo").arg(p).status().expect("mkfifo").success();
    assert!(ok, "mkfifo {}", p.display());
}

/// FIFOs / devices / endless files at every workspace- or
/// config-controlled path the app reads — workspace settings, keybindings, a theme, UI
/// state, trust decisions, `.gitignore` — never hang the UI thread or a worker; opening a
/// FIFO from the command line is refused with a notification.
#[cfg(unix)]
#[test]
fn fifos_and_devices_at_controlled_paths_never_hang() {
    let e = env();
    std::fs::create_dir_all(e.ws.join(".vscode")).unwrap();
    std::fs::create_dir_all(e.cfg.join("themes")).unwrap();
    mkfifo(&e.ws.join(".vscode/settings.json"));
    mkfifo(&e.cfg.join("keybindings.json"));
    mkfifo(&e.cfg.join("themes/evil.json"));
    mkfifo(&e.cfg.join("ui-state.json"));
    mkfifo(&e.ws.join(".gitignore"));
    mkfifo(&e.ws.join("pipe.txt"));
    std::fs::write(e.ws.join("a.txt"), "a\n").unwrap();
    std::fs::write(e.cfg.join("settings.json"), r#"{ "workbench.colorTheme": "Evil" }"#).unwrap();
    let script = "settle\nwait-for 5000 /notifications contains \"not a regular file\"\n\
                  cmd workbench.action.quickOpen\ntype a.txt\nsettle\nwait-for 5000 /quickInput/items contains \"a.txt\"\nkey escape\n\
                  cmd workbench.action.selectTheme\nsettle\nkey escape\nsettle";
    let (code, err, st) = run_deadline(&e, script, &[&p(&e.ws), &p(&e.ws.join("pipe.txt"))], 60);
    assert_eq!(code, 0, "{err}\n{}", st["notifications"]);
    let notes = st["notifications"].to_string();
    assert!(notes.contains("pipe.txt") && notes.contains("FIFO"), "opening a FIFO is refused with a notification: {notes}");
    assert!(st["docs"].as_array().unwrap().iter().all(|d| d["title"] != "pipe.txt"), "{}", st["docs"]);
    // A symlink to /dev/zero as the workspace settings (outside the workspace): refused, and
    // the trust store itself as a FIFO: the folder is simply undecided.
    let e = env();
    std::fs::create_dir_all(e.ws.join(".vscode")).unwrap();
    std::os::unix::fs::symlink("/dev/zero", e.ws.join(".vscode/settings.json")).unwrap();
    let _ = std::fs::remove_file(e.cfg.join("workspace-trust.json"));
    mkfifo(&e.cfg.join("workspace-trust.json"));
    let (code, err, st) = run_deadline(&e, "settle\nwait-for 5000 /notifications contains \"settings\"\nassert-state /trust/decided false\nkey escape", &[&p(&e.ws)], 60);
    assert_eq!(code, 0, "{err}\n{}", st["notifications"]);
}

/// Horizontal autoscroll stops at the widest line (the timer stops re-arming
/// while the pointer is still held right of the text).
#[test]
fn horizontal_autoscroll_stops_at_the_end_of_the_line() {
    let e = env();
    let f = e.ws.join("wide.txt");
    std::fs::write(&f, format!("{}\n", "x".repeat(180)).repeat(80)).unwrap();
    let script = "settle\nmousedown 600 300\nmousemove 1279 300\nwait-for 3000 /autoscrollTimer == true\n\
                  wait-for 15000 /autoscrollTimer == false\nassert-state /drag true\nmouseup 1279 300";
    let (code, err, st) = run_deadline(&e, script, &[&p(&f)], 60);
    assert_eq!(code, 0, "{err}");
    assert!(st["active"]["scrollX"].as_f64().unwrap_or(0.0) > 0.0, "it did scroll: {}", st["active"]["scrollX"]);
}

/// Review gap: a dialog that appears during a BACKGROUND wake mid-drag (the
/// question of a Save whose worker found the file changed on disk) clears the drag and stops
/// the autoscroll timer at once, not at the next input event.
#[test]
fn a_dialog_appearing_during_a_wake_clears_the_drag() {
    let e = env();
    let f = e.ws.join("long.txt");
    std::fs::write(&f, "line\n".repeat(300)).unwrap();
    let script = format!(
        "settle\ntype x\nwrite-file {} external\\n\nkey ctrl+s\nmousedown 600 300\nmousemove 600 790\nassert-state /drag true\nassert-state /autoscrollTimer true\n\
         wait-for 5000 /modal/message contains \"changed on disk\"\n\
         assert-state /drag false\nassert-state /autoscrollTimer false\nmouseup 600 790\nkey escape",
        p(&f)
    );
    let (code, err, _) = run_deadline(&e, &script, &[&p(&e.ws), &p(&f)], 60);
    assert_eq!(code, 0, "{err}");
}

/// Review gap: the caret blink timer is armed while typing, stops after the idle period
/// and at once on focus loss, and comes back with focus.
#[test]
fn caret_blink_timer_stops_when_idle_and_on_blur() {
    let e = env();
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "hello\n").unwrap();
    let script = "settle\ncmd workbench.test.caretBlink {\"enabled\": true, \"idleMs\": 500}\nassert-state /blink/armed true\n\
                  wait-for 5000 /blink/armed == false\nassert-state /blink/on true\n\
                  type x\nassert-state /blink/armed true\nblur\nassert-state /blink/armed false\nassert-state /blink/on true\n\
                  settle\nassert-state /blink/armed false\nfocus\nassert-state /blink/armed true\nwait-for 5000 /blink/armed == false";
    let (code, err, _) = run_deadline(&e, script, &[&p(&f)], 60);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn find_in_a_huge_file_searches_all_of_it_in_the_background() {
    // 40 MB (over the 16 MB large-file mark): needles at the start, in the middle and at the
    // very end, far from the caret; the old search looked only 2 MB around the caret
    let e = env();
    let f = e.ws.join("big.txt");
    let line = "abcdefghij klmnopqrstuvwxyz 0123456789 abcdefghij klmnopqrstuvwxyz 0123456789\n";
    let n = 40 * 1024 * 1024 / line.len();
    let mut text = String::with_capacity(n * line.len() + 64);
    for i in 0..n {
        if i == 3 || i == n / 2 || i == n - 1 {
            text.push_str("needle here and a needle there\n");
        } else {
            text.push_str(line);
        }
    }
    std::fs::write(&f, &text).unwrap();
    drop(text);
    let script = "wait-for 60000 /active/loaded == true\nsettle\nkey ctrl+f\ntype needle\n\
         wait-for 60000 /active/find/searching == false\nassert-state /active/find/matches 6\nassert-state /active/find/total 6\n\
         key enter\nkey enter\nkey enter\nkey enter\nkey enter\nassert-state /active/find/label \"6 of 6\"\n\
         key alt+r\nkey ctrl+a\ntype ^needle\nwait-for 60000 /active/find/searching == false\nassert-state /active/find/total 3";
    let (code, err, st) = run(&e, script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["active"]["find"]["searching"], false, "{}", st["active"]["find"]);
}
