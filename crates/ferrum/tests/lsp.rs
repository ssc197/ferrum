//! LSP integration tests: the real `ferrum` binary in scripted headless mode against
//! the deterministic `ferrum-fake-lsp` server (see `src/bin/ferrum-fake-lsp.rs`).
//! Waits use `wait-for <deadline>` steps, never fixed sleeps.

mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
    docs: PathBuf,
    log: PathBuf,
    fake_cfg: PathBuf,
}

const FAKE: &str = env!("CARGO_BIN_EXE_ferrum-fake-lsp");

/// A workspace whose Rust server is the fake, configured by `fake` (merged with
/// `doc_dir` / `log`) and extra user `settings`.
fn env_with(fake: Value, settings: Value) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    // Canonical (Windows: %TEMP% may be an 8.3 short path (`NAME~1`)).
    let root = ferrum_platform::paths::canonicalize(dir.path()).expect("tempdir");
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    let docs = root.join("docs");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&docs).unwrap();
    let log = root.join("fake.jsonl");
    let mut fake = fake;
    fake["doc_dir"] = json!(docs.to_string_lossy());
    fake["log"] = json!(log.to_string_lossy());
    let fake_cfg = root.join("fake.json");
    std::fs::write(&fake_cfg, fake.to_string()).unwrap();
    let mut s = json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } });
    if let Value::Object(extra) = settings {
        for (k, v) in extra {
            s[k] = v;
        }
    }
    std::fs::write(cfg.join("settings.json"), s.to_string()).unwrap();
    // Language servers only run in trusted folders.
    record_trust(&cfg, &ws, true);
    Env { _dir: dir, root, ws, cfg, docs, log, fake_cfg }
}

/// Record a workspace-trust decision for `ws` (a folder with no decision gets the trust
/// prompt on first open).
fn record_trust(cfg: &Path, ws: &Path, trusted: bool) {
    // Decisions carry the folder's identity (device + inode); written by the app's own code.
    let store = cfg.join("workspace-trust.json");
    let _ = std::fs::remove_file(&store);
    ferrum::trust::record_to(&store, ws, trusted).unwrap();
}

fn env(fake: Value) -> Env {
    env_with(fake, json!({}))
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

fn uri(path: &Path) -> String {
    // Windows: `file:///c%3A/...` (the app's own conversion); Unix: the plain spelling.
    if cfg!(windows) { ferrum_lsp::uri::path_to_uri(path).unwrap().as_str().to_string() } else { format!("file://{}", path.to_string_lossy()) }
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

/// Run `script` (+ a final `dump-state`) and return (exit code, stderr, state).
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
        .env("FERRUM_LOG", "warn")
        .env("FERRUM_FAKE_LSP", &e.fake_cfg)
        .env("RUST_BACKTRACE", "1")
        );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let v = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), stderr, v)
}

/// Every message the fake server received.
fn received(e: &Env) -> Vec<Value> {
    std::fs::read_to_string(&e.log)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn methods<'a>(msgs: &'a [Value], m: &str) -> Vec<&'a Value> {
    msgs.iter().filter(|x| x["method"] == m).collect()
}

const READY: &str = "wait-for 10000 /lsp/servers/0/status == \"Ready\"";

fn doc_text<'a>(st: &'a Value, name: &str) -> &'a str {
    st["lsp"]["docs"]
        .as_array()
        .and_then(|a| a.iter().find(|d| d["uri"].as_str().is_some_and(|u| u.ends_with(name))))
        .and_then(|d| d["text"].as_str())
        .unwrap_or("")
}

// ---------------------------------------------------------------------------- sync

/// The critical invariant: the server's document, rebuilt from every incremental
/// `didChange`, equals the editor buffer after a long random edit script with
/// multi-cursor edits, line moves, undo / redo and non-ASCII text.
#[test]
fn did_change_is_incremental_and_reconstructs_buffer() {
    let e = env(json!({}));
    let f = e.ws.join("src/main.rs");
    std::fs::write(&f, "fn main() {\n    let alpha = 1;\n    let beta = alpha + 2;\n}\n// é ü 😀 tail\n").unwrap();
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut rnd = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let words = ["x", "foo", "é", "😀", "ab cd", "{", "(", ";", "alpha", "日本"];
    let mut script = vec!["settle".to_string(), READY.to_string()];
    for _ in 0..260 {
        let step = match rnd(22) {
            0..=4 => format!("text {}", words[rnd(words.len() as u64) as usize]),
            5 => "key enter".into(),
            6 => "key backspace".into(),
            7 => "key delete".into(),
            8 => "key ctrl+d".into(),
            9 => "key ctrl+alt+down".into(),
            10 => "key ctrl+z".into(),
            11 => "key ctrl+y".into(),
            12 => "key alt+up".into(),
            13 => "key alt+down".into(),
            14 => "key ctrl+shift+k".into(),
            15 => "key ctrl+/".into(),
            16 => ["key up", "key down", "key left", "key right", "key home", "key end"][rnd(6) as usize].to_string(),
            17 => "key ctrl+home".into(),
            18 => "key escape".into(),
            19 => "key shift+right shift+right".into(),
            20 => "key ctrl+backspace".into(),
            _ => "type ok".into(),
        };
        script.push(step);
    }
    let (code, err, st) = run(&e, &script.join("\n"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    let buffer = doc_text(&st, "main.rs").to_string();
    assert!(!buffer.is_empty(), "{st}");
    let server = std::fs::read_to_string(e.docs.join("main.rs")).unwrap();
    assert_eq!(server, buffer, "server-side document diverged from the buffer");
    let msgs = received(&e);
    assert!(msgs.iter().all(|m| m.get("fake_error").is_none()), "fake server errors: {:?}", msgs.iter().filter(|m| m.get("fake_error").is_some()).collect::<Vec<_>>());
    let changes = methods(&msgs, "textDocument/didChange");
    assert!(changes.len() > 50, "only {} didChange", changes.len());
    // Incremental: every change carries a range (no full-text resync).
    for c in &changes {
        for ch in c["params"]["contentChanges"].as_array().unwrap() {
            assert!(ch.get("range").is_some(), "full-text change sent: {c}");
        }
    }
    let opens = methods(&msgs, "textDocument/didOpen");
    assert_eq!(opens.len(), 1);
    assert_eq!(opens[0]["params"]["textDocument"]["languageId"], "rust");
}

/// Replays the fake server's log: every didOpen is followed by a didClose before the next
/// didOpen of the same URI, and returns the URIs still open at the server.
fn open_close_pairing(msgs: &[Value]) -> std::collections::BTreeSet<String> {
    let mut open = std::collections::BTreeSet::new();
    for m in msgs {
        let u = m["params"]["textDocument"]["uri"].as_str().unwrap_or("").to_string();
        match m["method"].as_str() {
            Some("textDocument/didOpen") => assert!(open.insert(u.clone()), "second didOpen without didClose for {u}"),
            Some("textDocument/didClose") => assert!(open.remove(&u), "didClose without didOpen for {u}"),
            _ => {}
        }
    }
    open
}

fn git_in(dir: &Path, args: &[&str]) -> String {

    // Windows: Git for Windows usually has core.autocrlf=true globally; test repos use LF.

    if cfg!(windows) && args.first() == Some(&"init") && !args.contains(&"--bare") {

        let _ = std::process::Command::new("git").arg("-C").arg(dir).args(args).output();

        let _ = std::process::Command::new("git").arg("-C").arg(dir).args(["config", "core.autocrlf", "false"]).output();

    }
    let out = Command::new("git").args(args).current_dir(dir).output().expect("git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The invariant behind this test: after ANY sequence of operations — typing,
/// undo / redo, format document, format on save with trim + final newline, rename (a
/// versioned `documentChanges` reply), code action edits, search Replace All on open
/// documents, git revert hunk, preview-tab replacement, explorer rename of an open file,
/// Save As, close / reopen — every server's copy of every open document equals the
/// buffer, each URI is opened / closed in strict pairs, and the git gutter equals a
/// fresh diff against HEAD.
#[test]
fn random_operations_keep_every_mirror_and_the_gutter_exact() {
    let ins = |t: &str| json!([ { "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": t } ]);
    let fake = json!({ "responses": {
        "textDocument/formatting": { "result": ins("// f\n") },
        "textDocument/prepareRename": { "result": { "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "placeholder": "nm" } },
        "textDocument/rename": { "result": { "documentChanges": [ { "textDocument": { "uri": "$URI", "version": "$VERSION" }, "edits": ins("r") } ] } },
        "textDocument/codeAction": { "result": [ { "title": "Insert", "kind": "quickfix", "edit": { "changes": { "$URI": ins("// ca\n") } } } ] }
    } });
    let e = env_with(fake, json!({ "editor.formatOnSave": true, "files.trimTrailingWhitespace": true, "files.insertFinalNewline": true }));
    git_in(&e.ws, &["init", "-q", "-b", "master"]);
    git_in(&e.ws, &["config", "user.name", "T"]);
    git_in(&e.ws, &["config", "user.email", "t@example.com"]);
    let main = e.ws.join("main.rs");
    std::fs::write(&main, "fn main() {\n    let alpha = 1;   \n    let beta = alpha + 2;\n}\n// é ü 😀 tail").unwrap();
    std::fs::write(e.ws.join("a_p1.rs"), "// preview one alpha\n").unwrap();
    std::fs::write(e.ws.join("a_p2.rs"), "// preview two\n").unwrap();
    std::fs::write(e.ws.join("b_ren_0.rs"), "fn ren() { alpha }\n").unwrap();
    std::fs::write(e.ws.join("other.rs"), "pub fn other() -> i32 { alpha() }\n").unwrap();
    git_in(&e.ws, &["add", "-A"]);
    git_in(&e.ws, &["commit", "-q", "-m", "i"]);
    std::fs::write(&main, "fn main() {\n    let alpha = 10;   \n    let beta = alpha + 2;\n    extra();\n}\n// é ü 😀 tail").unwrap();
    let ws = p(&e.ws);
    // The same, escaped for a JSON string (Windows backslashes).
    let wsj = ws.replace('\\', "\\\\");
    // And for `type` (the script's escapes would eat backslashes).
    let wst = ws.replace('\\', "/");
    let s_view = "/sidebarViews/1/state";
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut rnd = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let words = ["x", "foo", "é", "😀", "ab cd", "{", "(", ";", "alpha", "日本", "  "];
    let back = "key escape\ncmd workbench.action.focusActiveEditorGroup";
    // Rename / code action menus need the previous replies in (a reply landing after the
    // prepareRename / codeAction request makes that request stale and it is dropped).
    let tracked = "wait-for 5000 /lsp/activeTracked == true\nwait-for 5000 /lsp/pendingRequests == 0";
    let mut script = vec![
        "settle".to_string(),
        READY.to_string(),
        "cmd workbench.action.quickOpen\ntype other.rs\nsettle\nkey enter\nsettle\ncmd workbench.action.quickOpen\ntype b_ren_0.rs\nsettle\nkey enter\nsettle\ncmd workbench.action.quickOpen\ntype main.rs\nsettle\nkey enter\nsettle".to_string(),
    ];
    let (mut ren, mut saved) = (0u32, 0u32);
    for _ in 0..220 {
        let step = match rnd(30) {
            0..=6 => format!("text {}", words[rnd(words.len() as u64) as usize]),
            7 => "key enter".into(),
            8 => "key backspace".into(),
            9 => "key ctrl+d".into(),
            10 => "key ctrl+z".into(),
            11 => "key ctrl+y".into(),
            12 => "key alt+down".into(),
            13 => ["key up", "key down", "key home", "key end", "key ctrl+end", "key ctrl+home"][rnd(6) as usize].to_string(),
            14 => format!("{tracked}\ncmd editor.action.formatDocument"),
            15 => "key ctrl+s\nsettle".into(),
            16 => format!("{tracked}\nkey ctrl+home\nkey f2\nwait-for 3000 /lsp/rename != null\ntype zz\nkey enter\n{back}"),
            17 => format!("{tracked}\ncmd editor.action.quickFix\nwait-for 3000 /contextMenu != null\nkey enter\n{back}"),
            18 => format!(
                "cmd workbench.action.replaceInFiles\nkey ctrl+a\ntype alpha\nwait-for 5000 {s_view}/results >= 1\nkey tab\nkey ctrl+a\ntype alpha2\n\
                 cmd search.action.replaceAllNoConfirm\nwait-for 5000 {s_view}/replacing == 0\n{back}"
            ),
            19 => "key ctrl+a\ncmd git.revertSelectedRanges\nkey ctrl+home".into(),
            20 => format!("cmd workbench.view.explorer\nclick 120 120\nsettle\nclick 120 142\nsettle\n{back}"),
            21 => {
                ren += 1;
                format!(
                    "cmd workbench.view.explorer\ncmd renameFile {{\"path\":\"{wsj}/b_ren_{}.rs\"}}\nkey ctrl+a\ntype b_ren_{ren}.rs\nkey enter\nsettle\n{back}",
                    ren - 1
                )
            }
            22 => {
                saved += 1;
                format!("cmd workbench.action.files.saveAs\ndialog pick {wst}/zz_saved_{saved}.rs\nsettle\n{back}")
            }
            23 => format!("cmd workbench.action.closeActiveEditor\nkey enter\nsettle\ncmd workbench.action.reopenClosedEditor\nsettle\n{back}"),
            24 => "cmd workbench.action.nextEditor".into(),
            25 => "key ctrl+shift+k".into(),
            26 => "key ctrl+/".into(),
            _ => "type ok".into(),
        };
        script.push(step);
    }
    script.push("settle\nwait-for 10000 /lsp/pendingRequests == 0\nwait-for 5000 /lsp/pendingSaves == 0\nwait-for 5000 /lsp/editJobs == 0\nsettle".into());
    script.push("wait-for 5000 /scm/allFresh == true\nsettle".into());
    if let Ok(dir) = std::env::var("FERRUM_TEST_DUMP") {
        let _ = std::fs::write(format!("{dir}/random.txt"), script.join("\n"));
    }
    let (code, err, st) = run(&e, &script.join("\n"), &[&p(&e.ws), &p(&main)]);
    assert_eq!(code, 0, "{err}\n{}", serde_json::to_string_pretty(&st["lsp"]["log"]).unwrap_or_default());
    assert!(!err.contains("Rename failed"), "an explorer rename step failed: {err}");
    assert!(e.ws.join(format!("b_ren_{ren}.rs")).exists(), "explorer renames did not all happen");
    let msgs = received(&e);
    assert!(msgs.iter().all(|m| m.get("fake_error").is_none()), "fake server errors: {:?}", msgs.iter().filter(|m| m.get("fake_error").is_some()).collect::<Vec<_>>());
    let still_open = open_close_pairing(&msgs);
    let docs = st["lsp"]["docs"].as_array().unwrap();
    let tracked_uris: std::collections::BTreeSet<String> = docs.iter().map(|d| d["uri"].as_str().unwrap().to_string()).collect();
    assert_eq!(still_open, tracked_uris, "server's open documents differ from the editor's");
    assert!(docs.len() >= 2, "{docs:?}");
    for d in docs {
        let name = d["uri"].as_str().unwrap().rsplit('/').next().unwrap();
        let server = std::fs::read_to_string(e.docs.join(name)).unwrap_or_else(|_| panic!("no server copy of {name}"));
        assert_eq!(server, d["text"].as_str().unwrap(), "server copy of {name} diverged from the buffer");
    }
    // Every kind of operation actually happened.
    for m in ["textDocument/formatting", "textDocument/rename", "textDocument/codeAction", "textDocument/didSave", "textDocument/didClose"] {
        assert!(!methods(&msgs, m).is_empty(), "no {m} in the run");
    }
    let ev = st["docEvents"].as_array().unwrap();
    assert!(ev.iter().any(|x| x.as_str().unwrap().contains("Search")) || !methods(&msgs, "textDocument/didChange").is_empty());
    // Git gutter == a fresh diff against HEAD for every open file.
    for g in st["scm"]["gutter"].as_array().unwrap() {
        let path = g["path"].as_str().unwrap();
        let uri = format!("file://{path}");
        let Some(text) = docs.iter().find(|d| d["uri"] == uri).and_then(|d| d["text"].as_str()) else { continue };
        let rel = Path::new(path).strip_prefix(&e.ws).unwrap().to_string_lossy().into_owned();
        let head = Command::new("git").args(["show", &format!("HEAD:{rel}")]).current_dir(&e.ws).output().unwrap();
        let expect: Vec<Value> = if head.status.success() {
            ferrum_workspace::git::diff_hunks(&String::from_utf8_lossy(&head.stdout), text)
                .iter()
                .map(|h| json!({ "kind": format!("{:?}", h.kind), "newStart": h.new_start, "newLines": h.new_lines, "oldStart": h.old_start, "oldLines": h.old_lines }))
                .collect()
        } else {
            Vec::new()
        };
        assert_eq!(g["hunks"], json!(expect), "gutter of {rel} differs from a fresh diff");
    }
}

/// Format on save with trim trailing whitespace + final newline (review repro lsp/t1):
/// the save-time transforms reach the server too.
#[test]
fn format_on_save_with_save_transforms_keeps_the_server_in_sync() {
    let e = env_with(json!({ "responses": { "textDocument/formatting": { "result": [] } } }), json!({ "editor.formatOnSave": true, "files.trimTrailingWhitespace": true, "files.insertFinalNewline": true }));
    let f = e.ws.join("main.rs");
    std::fs::write(&f, "fn main() {\n    let x = 1;   \n}").unwrap();
    let (code, err, st) = run(&e, &format!("settle\n{READY}\nkey ctrl+end\ntype z\nkey ctrl+s\nwait-for 3000 /active/dirty == false\nsettle\nkey ctrl+home\ntype //\nsettle"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "fn main() {\n    let x = 1;\n}z\n");
    assert_eq!(std::fs::read_to_string(e.docs.join("main.rs")).unwrap(), doc_text(&st, "main.rs"));
    assert!(received(&e).iter().all(|m| m.get("fake_error").is_none()));
}

/// Format on save runs for every save kind: Save All, autosave and
/// the close prompt's Save all format first.
#[test]
fn format_on_save_runs_for_save_all_autosave_and_the_close_prompt() {
    let fmt = json!([ { "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "// formatted\n" } ]);
    let e = env_with(json!({ "responses": { "textDocument/formatting": { "result": fmt } } }), json!({ "editor.formatOnSave": true, "files.autoSave": "onFocusChange" }));
    let f = e.ws.join("f.rs");
    std::fs::write(&f, "fn a() {}\n").unwrap();
    let count = || std::fs::read_to_string(&f).unwrap().matches("// formatted").count();
    let (code, err, _) = run(&e, &format!("settle\n{READY}\nkey ctrl+end\ntype x\ncmd workbench.action.files.saveAll\nwait-for 3000 /active/dirty == false\nsettle"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(count(), 1, "Save All did not format");
    let (code, err, _) = run(&e, &format!("settle\n{READY}\nkey ctrl+end\ntype y\nblur\nwait-for 3000 /active/dirty == false\nsettle"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(count(), 2, "autosave did not format");
    let (code, err, _) = run(&e, &format!("settle\n{READY}\nkey ctrl+end\ntype z\ncmd workbench.action.closeActiveEditor\nkey enter\nwait-for 3000 /tabs == []\nsettle"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(count(), 3, "the close prompt's Save did not format");
}

/// A rename reply computed for an older version is dropped (review repro lsp/t2): typing
/// while the server works must not get the edit applied at stale offsets.
#[test]
fn stale_rename_reply_is_dropped() {
    let e = env(json!({ "caps": { "renameProvider": true }, "responses": { "textDocument/rename": { "delay_ms": 600, "result": { "changes": { "$URI": [
        { "range": {"start": {"line": 1, "character": 8}, "end": {"line": 1, "character": 13}}, "newText": "beta" } ] } } } } }));
    let f = e.ws.join("main.rs");
    std::fs::write(&f, "fn main() {\n    let alpha = 1;\n}\n").unwrap();
    let script = format!(
        "settle\n{READY}\nkey ctrl+home down right right right right right right right right right\nkey f2\ntype beta\nkey enter\nkey home\ntype XYZ\n\
         wait-for 5000 /notifications contains \"Rename was not applied\"\nsettle"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["notifications"]);
    assert_eq!(doc_text(&st, "main.rs"), "fn main() {\n    XYZlet alpha = 1;\n}\n", "the stale rename must not be applied");
    assert_eq!(std::fs::read_to_string(e.docs.join("main.rs")).unwrap(), doc_text(&st, "main.rs"));
}

/// `documentChanges` wins over `changes`; a versioned edit for a version the
/// server has not seen is answered `applied: false` and changes nothing.
#[test]
fn document_changes_win_and_version_mismatch_is_refused() {
    let ins = |t: &str| json!([ { "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": t } ]);
    let send = |edit: Value| json!({ "send": { "jsonrpc": "2.0", "id": "auto", "method": "workspace/applyEdit", "params": { "edit": edit } } });
    let fake = json!({ "on": { "textDocument/didOpen": [
        send(json!({ "changes": { "$URI": ins("// changes\n") }, "documentChanges": [ { "textDocument": { "uri": "$URI", "version": "$VERSION" }, "edits": ins("// dc\n") } ] })),
        send(json!({ "documentChanges": [ { "textDocument": { "uri": "$URI", "version": 999 }, "edits": ins("// stale\n") } ] }))
    ] } });
    let e = env(fake);
    let f = e.ws.join("a.rs");
    std::fs::write(&f, "fn a() {}\n").unwrap();
    let (code, err, st) = run(&e, &format!("settle\n{READY}\nwait-for 5000 /lsp/docs/0/text contains \"// dc\"\nsettle"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(doc_text(&st, "a.rs"), "// dc\nfn a() {}\n");
    let replies: Vec<Value> = received(&e).into_iter().filter(|m| m["id"].as_i64().is_some_and(|i| i >= 10_000) && m.get("result").is_some()).collect();
    assert_eq!(replies.len(), 2, "{replies:?}");
    assert_eq!(replies[0]["result"]["applied"], true);
    assert_eq!(replies[1]["result"]["applied"], false);
    assert_eq!(std::fs::read_to_string(e.docs.join("a.rs")).unwrap(), doc_text(&st, "a.rs"));
}

/// `additionalTextEdits` from a resolve that lands after the accept are mapped through
/// the accept — and dropped if the document changed again meanwhile.
#[test]
fn late_resolve_additional_edits_are_mapped_or_dropped() {
    let fake = |delay: u64| json!({ "responses": {
        "textDocument/completion": { "result": { "isIncomplete": false, "items": [ { "label": "foobar", "kind": 3 } ] } },
        "completionItem/resolve": { "delay_ms": delay, "result": { "label": "foobar", "additionalTextEdits": [
            { "range": {"start": {"line": 2, "character": 0}, "end": {"line": 2, "character": 0}}, "newText": "// import\n" } ] } }
    } });
    let e = env(fake(400));
    let f = e.ws.join("c.rs");
    std::fs::write(&f, "fn main() {\n    f\n}\n").unwrap();
    // Accept while the resolve is in flight: the import lands on the original line 3.
    let script = format!(
        "settle\n{READY}\nkey ctrl+home\nkey down\nkey end\ntype o\nwait-for 3000 /lsp/completion/visible == true\nkey enter\n\
         wait-for 3000 /lsp/docs/0/text contains \"// import\"\nsettle"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]["log"]);
    assert_eq!(doc_text(&st, "c.rs"), "fn main() {\n    foobar\n// import\n}\n");
    // Typing after the accept: the late edits are stale and dropped.
    let script = format!(
        "settle\n{READY}\nkey ctrl+home\nkey down\nkey end\ntype o\nwait-for 3000 /lsp/completion/visible == true\nkey enter\nkey ctrl+home\ntype X\n\
         wait-for 3000 /lsp/log contains \"late additionalTextEdits dropped\"\nsettle"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]["log"]);
    assert_eq!(doc_text(&st, "c.rs"), "Xfn main() {\n    foobar\n}\n");
    assert_eq!(std::fs::read_to_string(e.docs.join("c.rs")).unwrap(), doc_text(&st, "c.rs"));
}

/// The SCM diff view is a virtual document: the language server never sees it,
/// and reopening the same diff refreshes it through the edit path.
#[test]
fn diff_view_is_virtual_for_the_language_server() {
    let e = env(json!({}));
    git_in(&e.ws, &["init", "-q", "-b", "master"]);
    git_in(&e.ws, &["config", "user.name", "T"]);
    git_in(&e.ws, &["config", "user.email", "t@example.com"]);
    let f = e.ws.join("d.rs");
    std::fs::write(&f, "a\nb\n").unwrap();
    git_in(&e.ws, &["add", "-A"]);
    git_in(&e.ws, &["commit", "-q", "-m", "i"]);
    std::fs::write(&f, "a\nB\n").unwrap();
    let open = format!("cmd git.openChange {{\"path\":{}}}\nwait-for 5000 /active/title == \"d.rs (Working Tree)\"", js(&f));
    let script = format!("settle\n{READY}\n{open}\nassert-state /active/virtual true\nassert-state /active/path null\nwrite-file {} a\\nBB\\n\nsettle\n{open}\nwait-for 5000 /active/text == \"a\\nb\\nBB\\n\"\nsettle", p(&f));
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["active"]);
    let msgs = received(&e);
    assert!(methods(&msgs, "textDocument/didOpen").iter().all(|m| !m["params"]["textDocument"]["uri"].as_str().unwrap().contains("Working")), "diff view sent to the server");
    assert_eq!(st["lsp"]["docs"].as_array().unwrap().len(), 1);
    assert_eq!(st["scm"]["diffDocs"], 1);
}

/// Servers asking for full sync get the whole text.
#[test]
fn full_sync_sends_whole_text() {
    let e = env(json!({ "caps": { "textDocumentSync": { "openClose": true, "change": 1, "save": true } } }));
    let f = e.ws.join("a.rs");
    std::fs::write(&f, "one\n").unwrap();
    let (code, err, st) = run(&e, &format!("settle\n{READY}\nkey ctrl+end\ntype two\nkey ctrl+s\nsettle"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    let msgs = received(&e);
    let ch = methods(&msgs, "textDocument/didChange");
    assert!(!ch.is_empty());
    let last = ch.last().unwrap();
    assert!(last["params"]["contentChanges"][0].get("range").is_none());
    assert_eq!(last["params"]["contentChanges"][0]["text"], "one\ntwo");
    assert_eq!(std::fs::read_to_string(e.docs.join("a.rs")).unwrap(), doc_text(&st, "a.rs"));
    // didSave and didClose-on-exit ordering: save was sent.
    assert_eq!(methods(&msgs, "textDocument/didSave").len(), 1);
}

// ---------------------------------------------------------------------------- diagnostics

fn diag_fake(uri_b: &str) -> Value {
    json!({
        "on": { "textDocument/didOpen": [ { "send": { "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {
            "uri": "$URI",
            "diagnostics": [
                { "range": {"start": {"line": 1, "character": 8}, "end": {"line": 1, "character": 13}}, "severity": 1,
                  "message": "mismatched types\nexpected `i32`, found `&str`", "source": "rustc", "code": "E0308" },
                { "range": {"start": {"line": 3, "character": 4}, "end": {"line": 3, "character": 10}}, "severity": 2,
                  "message": "unused variable: `unused`", "source": "rustc", "tags": [1] }
            ] } } },
            { "send": { "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {
            "uri": uri_b,
            "diagnostics": [ { "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 2}}, "severity": 1, "message": "error in other file", "source": "rustc" } ] } } }
        ] }
    })
}

/// The Problems panel (and the status counts) are cached on `problems_version`: showing the
/// panel for many frames rebuilds the rows once, not once per frame.
#[test]
fn problems_panel_rows_are_cached_between_frames() {
    let e = env(json!({}));
    let b = e.ws.join("b.rs");
    let mut fake = diag_fake(&uri(&b));
    fake["doc_dir"] = json!(p(&e.docs));
    fake["log"] = json!(p(&e.log));
    std::fs::write(&e.fake_cfg, fake.to_string()).unwrap();
    std::fs::write(&b, "zz\n").unwrap();
    let f = e.ws.join("a.rs");
    std::fs::write(&f, "fn main() {\n    let x: i32 = \"a\";\n    let y = 2;\n    unused();\n}\n").unwrap();
    let script = format!(
        "settle\n{READY}\nwait-for 5000 /lsp/diagnostics/errors == 2\ncmd workbench.actions.view.problems\n\
         wait-for 3000 /panelViews/2/state/rows >= 4\nmove 100 100\nmove 120 120\nmove 140 140\nwait 300\n"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    let rebuilds = st["panelViews"][2]["state"]["rebuilds"].as_u64().unwrap();
    assert!(rebuilds <= 3, "rows were rebuilt {rebuilds} times for a static diagnostic set");
}

#[test]
fn diagnostics_problems_panel_and_f8() {
    let e = env(json!({}));
    let b = e.ws.join("b.rs");
    let mut fake = diag_fake(&uri(&b));
    fake["doc_dir"] = json!(p(&e.docs));
    fake["log"] = json!(p(&e.log));
    std::fs::write(&e.fake_cfg, fake.to_string()).unwrap();
    std::fs::write(&b, "zz\n").unwrap();
    let f = e.ws.join("a.rs");
    std::fs::write(&f, "fn main() {\n    let x: i32 = \"a\";\n    let y = 2;\n    unused();\n}\n").unwrap();
    let script = format!(
        "settle\n{READY}\nwait-for 5000 /lsp/diagnostics/errors == 2\n\
         assert-state /lsp/diagnostics/warnings 1\n\
         key ctrl+home\nkey f8\nassert-state /active/cursors/0/line 2\nassert-state /active/cursors/0/col 9\n\
         wait-for 2000 /lsp/hover/text contains \"mismatched types\"\n\
         wait-for 100 /lsp/hover/text contains \"rustc(E0308)\"\n\
         key escape\nkey f8\nassert-state /active/cursors/0/line 4\n\
         key shift+f8\nassert-state /active/cursors/0/line 2\n\
         cmd workbench.actions.view.problems\nassert-state /panelActive \"workbench.panel.markers\"\n\
         wait-for 100 /status contains \"2\"\n\
         key down\nkey down\nkey enter\nassert-state /active/cursors/0/line 4\nassert-state /focus \"editor\""
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", serde_json::to_string_pretty(&st["lsp"]).unwrap_or_default());
    let probs = st["lsp"]["problems"].as_array().unwrap();
    assert_eq!(probs.len(), 3, "{probs:?}");
    let a: Vec<&Value> = probs.iter().filter(|x| x["file"] == "a.rs").collect();
    assert_eq!(a[0]["line"], 2);
    assert_eq!(a[0]["col"], 9);
    assert_eq!(a[0]["source"], "rustc(E0308)");
    assert_eq!(a[1]["severity"], 2);
    assert!(probs.iter().any(|x| x["file"] == "b.rs" && x["message"] == "error in other file"));
}

// ---------------------------------------------------------------------------- completion

fn completion_fake(delay: u64) -> Value {
    json!({
        "responses": {
            "textDocument/completion": { "delay_ms": delay, "result": { "isIncomplete": false, "items": [
                { "label": "foobar", "kind": 3, "detail": "fn foobar(x: i32, y: i32)",
                  "documentation": { "kind": "markdown", "value": "Adds **two** numbers.\n\n```rust\nfoobar(1, 2)\n```" },
                  "insertTextFormat": 2,
                  "textEdit": { "range": {"start": {"line": 1, "character": 4}, "end": {"line": 1, "character": 6}}, "newText": "foobar(${1:x}, ${2:y})$0" },
                  "additionalTextEdits": [ { "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "use foo::foobar;\n" } ] },
                { "label": "format", "kind": 14 },
                { "label": "forget", "kind": 6, "sortText": "zz" }
            ] } },
            "completionItem/resolve": { "result": { "label": "foobar" } }
        }
    })
}

#[test]
fn completion_accept_text_edit_additional_edits_and_snippet() {
    let e = env(completion_fake(0));
    let f = e.ws.join("c.rs");
    std::fs::write(&f, "fn main() {\n    f\n}\n").unwrap();
    let script = format!(
        "settle\n{READY}\nkey ctrl+home\nkey down\nkey end\ntype o\n\
         wait-for 3000 /lsp/completion/visible == true\n\
         assert-state /lsp/completion/items/0 \"foobar\"\n\
         key enter\n\
         assert-text use foo::foobar;\\nfn main() {{\\n    foobar(x, y)\\n}}\n\
         assert-state /active/selections [\"x\"]\n\
         assert-state /context/0 \"editorFocus\"\n\
         type aa\nkey tab\nassert-state /active/selections [\"y\"]\ntype bb\nkey shift+tab\nassert-state /active/selections [\"aa\"]\nkey tab\nkey tab\n\
         assert-state /lsp/snippet null\n\
         assert-text     foobar(aa, bb)\\n}}\n\
         assert-state /active/cursors/0/col 19"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", serde_json::to_string_pretty(&st["lsp"]).unwrap_or_default());
    // The accepted completion (main edit + import) is a single undo step.
    let script = format!(
        "settle\n{READY}\nkey ctrl+home\nkey down\nkey end\ntype o\nwait-for 3000 /lsp/completion/visible == true\nkey down\nkey up\nkey enter\nkey escape\n\
         assert-text use foo::foobar;\nkey ctrl+z\nassert-no-text use foo\nassert-text     fo\\n"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", serde_json::to_string_pretty(&st["lsp"]).unwrap_or_default());
    // Client-side filtering while typing (no new request for a complete list).
    let script = format!(
        "settle\n{READY}\nkey ctrl+home\nkey down\nkey end\ntype o\nwait-for 3000 /lsp/completion/visible == true\n\
         assert-state /lsp/completion/count 3\ntype r\nassert-state /lsp/completion/count 3\nassert-state /lsp/completion/items/0 \"format\"\n\
         type m\nassert-state /lsp/completion/items [\"format\"]\nkey tab\nassert-text     format\\n}}"
    );
    let (code, err, _) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    let n = methods(&received(&e), "textDocument/completion").len();
    assert_eq!(n, 3, "one request per run expected, got {n}");
}

#[test]
fn stale_completion_response_is_ignored() {
    // The server edits the document (workspace/applyEdit above the word) while its
    // completion answer is in flight: the answer is for an old version and is dropped.
    let mut fake = completion_fake(700);
    fake["on"] = json!({ "textDocument/completion": [ { "send": { "jsonrpc": "2.0", "id": "auto", "method": "workspace/applyEdit", "params": {
        "edit": { "changes": { "$URI": [ { "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "// edited\n" } ] } } } } } ] });
    let e = env(fake);
    let f = e.ws.join("s.rs");
    std::fs::write(&f, "fn main() {\n    fo\n}\n").unwrap();
    let script = format!(
        "settle\n{READY}\nkey ctrl+home\nkey down\nkey end\ntype o\n\
         wait-for 3000 /lsp/log contains \"stale\"\n\
         assert-state /lsp/completion null\nassert-text // edited\\nfn main() {{\\n    foo\\n}}"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", serde_json::to_string_pretty(&st["lsp"]).unwrap_or_default());
    assert_eq!(std::fs::read_to_string(e.docs.join("s.rs")).unwrap(), doc_text(&st, "s.rs"));
    let msgs = received(&e);
    // The client answered the applyEdit request.
    assert!(msgs.iter().any(|m| m["result"]["applied"] == true), "applyEdit not acknowledged");
}

// ---------------------------------------------------------------------------- hover / signature

#[test]
fn hover_and_signature_help() {
    let e = env(json!({ "responses": {
        "textDocument/hover": { "result": { "contents": { "kind": "markdown", "value": "```rust\nfn main()\n```\n---\nThe **entry** point." } } },
        "textDocument/signatureHelp": { "result": { "signatures": [ { "label": "fn add(a: i32, b: i32) -> i32", "parameters": [ {"label": "a: i32"}, {"label": [15, 21]} ] } ], "activeSignature": 0, "activeParameter": 1 } }
    } }));
    let f = e.ws.join("h.rs");
    std::fs::write(&f, "fn main() {\n    add\n}\n").unwrap();
    let script = format!(
        "settle\n{READY}\nkey ctrl+right\nkey ctrl+k ctrl+i\n\
         wait-for 3000 /lsp/hover/text contains \"fn main()\"\nwait-for 10 /lsp/hover/text contains \"The entry point.\"\n\
         key escape\nassert-state /lsp/hover null\n\
         key down\nkey end\ntype (\nwait-for 3000 /lsp/signature/activeParameter == \"b: i32\"\n\
         assert-state /lsp/signature/label \"fn add(a: i32, b: i32) -> i32\"\nkey escape\nassert-state /lsp/signature null"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", serde_json::to_string_pretty(&st["lsp"]).unwrap_or_default());
}

// ---------------------------------------------------------------------------- navigation

#[test]
fn goto_definition_across_files_and_back() {
    let dir_e = env(json!({}));
    let target = dir_e.ws.join("src/lib.rs");
    let mut fake = json!({ "responses": {
        "textDocument/definition": { "result": [ { "uri": uri(&target), "range": {"start": {"line": 2, "character": 7}, "end": {"line": 2, "character": 11}} } ] },
        "textDocument/references": { "result": [
            { "uri": uri(&target), "range": {"start": {"line": 2, "character": 7}, "end": {"line": 2, "character": 11}} },
            { "uri": uri(&dir_e.ws.join("src/main.rs")), "range": {"start": {"line": 1, "character": 4}, "end": {"line": 1, "character": 8}} }
        ] }
    } });
    fake["doc_dir"] = json!(p(&dir_e.docs));
    fake["log"] = json!(p(&dir_e.log));
    std::fs::write(&dir_e.fake_cfg, fake.to_string()).unwrap();
    let e = dir_e;
    std::fs::write(&target, "// lib\n\npub fn util() {}\n").unwrap();
    let f = e.ws.join("src/main.rs");
    std::fs::write(&f, "fn main() {\n    util();\n}\n").unwrap();
    let script = format!("settle\n{READY}\nkey down\nkey end\nkey left left left\n\
         key f12\nwait-for 3000 /active/path contains \"lib.rs\"\nwait-for 2000 /active/cursors/0/line == 3\nassert-state /active/cursors/0/col 8\n\
         key ctrl+alt+-\nassert-state /active/path {}\nassert-state /active/cursors/0/line 2\nassert-state /active/cursors/0/col 9\n\
         key ctrl+shift+-\nassert-state /active/cursors/0/line 3\nkey ctrl+alt+-\n\
         key shift+f12\nwait-for 3000 /quickInput/items/1 contains \"util();\"\nkey escape\n\
         key ctrl+g\ntype 3\nkey enter\nassert-state /active/cursors/0/line 3\nkey ctrl+alt+-\nassert-state /active/cursors/0/line 2",
        js(&f)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", serde_json::to_string_pretty(&st).unwrap_or_default());
}

#[test]
fn document_and_workspace_symbols() {
    let e0 = env(json!({}));
    let f = e0.ws.join("sym.rs");
    let mut fake = json!({ "responses": {
        "textDocument/documentSymbol": { "result": [
            { "name": "Point", "kind": 23, "range": {"start": {"line": 0, "character": 0}, "end": {"line": 3, "character": 1}},
              "selectionRange": {"start": {"line": 0, "character": 7}, "end": {"line": 0, "character": 12}},
              "children": [ { "name": "x", "kind": 8, "detail": "i32", "range": {"start": {"line": 1, "character": 4}, "end": {"line": 1, "character": 10}}, "selectionRange": {"start": {"line": 1, "character": 4}, "end": {"line": 1, "character": 5}} } ] },
            { "name": "main", "kind": 12, "detail": "fn()", "range": {"start": {"line": 4, "character": 0}, "end": {"line": 4, "character": 12}}, "selectionRange": {"start": {"line": 4, "character": 3}, "end": {"line": 4, "character": 7}} }
        ] },
        "workspace/symbol": { "result": [ { "name": "main", "kind": 12, "location": { "uri": uri(&f), "range": {"start": {"line": 4, "character": 3}, "end": {"line": 4, "character": 7}} } } ] }
    } });
    fake["doc_dir"] = json!(p(&e0.docs));
    fake["log"] = json!(p(&e0.log));
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    std::fs::write(&f, "struct Point {\n    x: i32,\n    y: i32,\n}\nfn main() {}\n").unwrap();
    let script = format!(
        "settle\n{READY}\nkey ctrl+shift+o\nwait-for 3000 /quickInput/items == [\"Point\", \"x\", \"main\"]\n\
         assert-state /active/selections [\"Point\"]\nkey down\nassert-state /active/selections [\"x\"]\n\
         key escape\nassert-state /active/cursors/0/line 1\nassert-state /active/selections []\n\
         key ctrl+shift+o\nwait-for 3000 /quickInput/items/0 == \"Point\"\ntype mai\nkey enter\nassert-state /active/cursors/0/line 5\nassert-state /active/selections [\"main\"]\n\
         key ctrl+alt+-\nassert-state /active/cursors/0/line 1\n\
         key ctrl+t\ntype main\nwait-for 3000 /quickInput/items == [\"main\"]\nkey enter\nassert-state /active/cursors/0/line 5"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", serde_json::to_string_pretty(&st).unwrap_or_default());
}

/// Once the server has answered documentSymbol (Go to Symbol), the
/// breadcrumbs follow the caret between functions; they never request symbols themselves.
#[test]
fn breadcrumbs_follow_the_caret_between_functions() {
    let e0 = env(json!({}));
    let f = e0.ws.join("two.rs");
    let r = |a: u32, b: u32, c: u32| json!({"start": {"line": a, "character": 0}, "end": {"line": b, "character": c}});
    let mut fake = json!({ "responses": {
        "textDocument/documentSymbol": { "result": [
            { "name": "alpha", "kind": 12, "range": r(0, 2, 1), "selectionRange": r(0, 0, 8),
              "children": [ { "name": "inner", "kind": 13, "range": r(1, 1, 14), "selectionRange": r(1, 1, 9) } ] },
            { "name": "beta", "kind": 12, "range": r(4, 6, 1), "selectionRange": r(4, 4, 7) }
        ] }
    } });
    fake["doc_dir"] = json!(p(&e0.docs));
    fake["log"] = json!(p(&e0.log));
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    std::fs::write(&f, "fn alpha() {\n    let inner = 1;\n}\n\nfn beta() {\n    let y = 2;\n}\n").unwrap();
    let script = format!(
        "settle\n{READY}\nassert-state /breadcrumbs [\"two.rs\"]\n\
         key ctrl+shift+o\nwait-for 3000 /quickInput/items == [\"alpha\", \"inner\", \"beta\"]\nkey escape\n\
         assert-state /active/cursors/0/line 1\nassert-state /breadcrumbs [\"two.rs\", \"alpha\"]\n\
         key down\nassert-state /breadcrumbs [\"two.rs\", \"alpha\", \"inner\"]\n\
         key ctrl+g\ntype 6\nkey enter\nassert-state /breadcrumbs [\"two.rs\", \"beta\"]\n\
         key ctrl+g\ntype 4\nkey enter\nassert-state /breadcrumbs [\"two.rs\"]"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["breadcrumbs"]);
    // Only the one Go to Symbol asked for symbols.
    assert_eq!(methods(&received(&e), "textDocument/documentSymbol").len(), 1);
}

// ---------------------------------------------------------------------------- edits

/// A rename reply is applied during a background wake; the edit arms autosave without any
/// further input (the bookkeeping used to wait for the next key / mouse event).
#[test]
fn edits_applied_during_a_wake_are_autosaved_without_further_input() {
    let e0 = env_with(json!({}), json!({ "files.autoSave": "afterDelay", "files.autoSaveDelay": 100 }));
    let a = e0.ws.join("a.rs");
    let mut fake = json!({ "responses": {
        "textDocument/prepareRename": { "result": { "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6}}, "placeholder": "foo" } },
        "textDocument/rename": { "result": { "changes": {
            uri(&a): [ { "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6}}, "newText": "bar" } ]
        } } }
    } });
    fake["doc_dir"] = json!(p(&e0.docs));
    fake["log"] = json!(p(&e0.log));
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    std::fs::write(&a, "fn foo() {}\n").unwrap();
    let script = format!(
        "settle\n{READY}\nkey ctrl+right\nkey f2\nwait-for 3000 /lsp/rename/text == \"foo\"\ntype bar\nkey enter\n\
         wait-for 5000 /active/text contains \"fn bar\"\nwait-for 8000 /active/dirty == false"
    );
    let (code, err, _) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "fn bar() {}\n");
}

#[test]
fn rename_across_two_files() {
    let e0 = env(json!({}));
    let a = e0.ws.join("a.rs");
    let b = e0.ws.join("b.rs");
    let mut fake = json!({ "responses": {
        "textDocument/prepareRename": { "result": { "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6}}, "placeholder": "foo" } },
        "textDocument/rename": { "result": { "changes": {
            uri(&a): [ { "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6}}, "newText": "bar" },
                       { "range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 3}}, "newText": "bar" } ],
            uri(&b): [ { "range": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 7}}, "newText": "bar" } ]
        } } }
    } });
    fake["doc_dir"] = json!(p(&e0.docs));
    fake["log"] = json!(p(&e0.log));
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    std::fs::write(&a, "fn foo() {}\nfoo();\n").unwrap();
    std::fs::write(&b, "use foo;\n").unwrap();
    let script = format!("settle\n{READY}\nkey ctrl+right\nkey f2\nwait-for 3000 /lsp/rename/text == \"foo\"\ntype bar\nkey enter\n\
         wait-for 3000 /tabs/1/dirty == true\nassert-text fn bar() {{}}\\nbar();\nassert-state /active/path {}\n\
         wait-for 3000 /lsp/docs/1/text == \"use bar;\\n\"\n\
         key ctrl+z\nassert-text fn foo() {{}}\\nfoo();",
        js(&a)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{}", serde_json::to_string_pretty(&st).unwrap_or_default());
    // b.rs was opened as a dirty editor and not saved.
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "use foo;\n");
    assert_eq!(doc_text(&st, "b.rs"), "use bar;\n");
    // The server saw every edit (rename + undo) for both files.
    assert_eq!(std::fs::read_to_string(e.docs.join("a.rs")).unwrap(), doc_text(&st, "a.rs"));
    assert_eq!(std::fs::read_to_string(e.docs.join("b.rs")).unwrap(), "use bar;\n");
}

#[test]
fn format_on_save_with_slow_server_times_out_and_saves() {
    let fmt_edit = json!([ { "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "// formatted\n" } ]);
    // Slow server: formatting answers after 3 s; the save happens after ~750 ms anyway.
    let e = env_with(json!({ "responses": { "textDocument/formatting": { "delay_ms": 3000, "result": fmt_edit } } }), json!({ "editor.formatOnSave": true }));
    let f = e.ws.join("f.rs");
    std::fs::write(&f, "fn a() {}\n").unwrap();
    let t0 = std::time::Instant::now();
    let script = format!(
        "settle\n{READY}\nkey ctrl+end\ntype x\nkey ctrl+s\nassert-state /lsp/pendingSaves 1\nassert-state /active/dirty true\n\
         wait-for 2500 /active/dirty == false\nassert-state /lsp/pendingSaves 0\nwait-for 100 /lsp/log contains \"too slow\""
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", serde_json::to_string_pretty(&st["lsp"]).unwrap_or_default());
    assert!(t0.elapsed() < std::time::Duration::from_secs(8));
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "fn a() {}\nx");
    // Fast server: the edits are applied, then the file is saved.
    let e = env_with(json!({ "responses": { "textDocument/formatting": { "result": fmt_edit } } }), json!({ "editor.formatOnSave": true }));
    let f = e.ws.join("f.rs");
    std::fs::write(&f, "fn a() {}\n").unwrap();
    let (code, err, st) = run(&e, &format!("settle\n{READY}\nkey ctrl+s\nwait-for 3000 /active/dirty == false\nsettle"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "// formatted\nfn a() {}\n");
    assert_eq!(std::fs::read_to_string(e.docs.join("f.rs")).unwrap(), doc_text(&st, "f.rs"));
}

#[test]
fn code_actions_menu_and_apply() {
    let e0 = env(json!({}));
    let f = e0.ws.join("q.rs");
    let mut fake = json!({ "responses": {
        "textDocument/codeAction": { "result": [
            { "title": "Add missing import", "kind": "quickfix", "isPreferred": true,
              "edit": { "changes": { uri(&f): [ { "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "use std::fmt;\n" } ] } } },
            { "title": "Extract into function", "kind": "refactor.extract", "data": 7 }
        ] },
        "codeAction/resolve": { "result": { "title": "Extract into function", "edit": { "changes": { uri(&f): [ { "range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 2}}, "newText": "FN" } ] } } } }
    } });
    fake["doc_dir"] = json!(p(&e0.docs));
    fake["log"] = json!(p(&e0.log));
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    std::fs::write(&f, "fn main() {}\n").unwrap();
    let script = format!(
        "settle\n{READY}\nwait-for 3000 /lsp/lightbulb == 1\nkey ctrl+.\nwait-for 3000 /contextMenu == [\"Add missing import\", \"Extract into function\"]\n\
         key down\nkey enter\nassert-text use std::fmt;\\nfn main\n\
         key ctrl+.\nwait-for 3000 /contextMenu/1 == \"Extract into function\"\nkey down\nkey down\nkey enter\nwait-for 3000 /lsp/docs/0/text contains \"FN main\""
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", serde_json::to_string_pretty(&st).unwrap_or_default());
    assert_eq!(std::fs::read_to_string(e.docs.join("q.rs")).unwrap(), doc_text(&st, "q.rs"));
}

#[test]
fn code_action_menu_down_reaches_every_item() {
    let e0 = env(json!({}));
    let f = e0.ws.join("q.rs");
    let acts: Vec<Value> = (1..=7)
        .map(|i| json!({ "title": format!("Action {i}"), "kind": "quickfix",
            "edit": { "changes": { uri(&f): [ { "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": format!("A{i};") } ] } } }))
        .collect();
    let mut fake = json!({ "responses": { "textDocument/codeAction": { "result": acts } } });
    fake["doc_dir"] = json!(p(&e0.docs));
    fake["log"] = json!(p(&e0.log));
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    std::fs::write(&f, "fn main() {}\n").unwrap();
    let mut downs = String::new();
    for i in 0..7 {
        downs += &format!("key down\nwait-for 3000 /contextMenuSelected == {i}\n");
    }
    let script = format!(
        "settle\n{READY}\nwait-for 3000 /lsp/lightbulb == 1\nkey ctrl+.\nwait-for 3000 /contextMenu/6 == \"Action 7\"\n{downs}\
         key up\nkey up\nkey enter\nwait-for 3000 /lsp/docs/0/text contains \"A5;\""
    );
    let (code, err, _) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn completion_does_not_hear_keys_meant_for_the_find_widget() {
    let e = env(completion_fake(0));
    let f = e.ws.join("c.rs");
    std::fs::write(&f, "fn main() {\n    f\n}\n").unwrap();
    // Completion visible, ctrl+f, Enter in the find box used to
    // insert the completion into the document.
    let script = format!(
        "settle\n{READY}\nkey ctrl+home\nkey down\nkey end\ntype o\nwait-for 3000 /lsp/completion/visible == true\n\
         key ctrl+f\ntype fn\nkey enter\nassert-state /lsp/completion null\nassert-no-text foobar\nassert-text     fo\\n"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", serde_json::to_string_pretty(&st["lsp"]).unwrap_or_default());
}

#[test]
fn rename_box_follows_its_document_and_lets_workbench_chords_through() {
    let e0 = env(json!({}));
    let a = e0.ws.join("a.rs");
    let b = e0.ws.join("b.rs");
    let mut fake = json!({ "responses": {
        "textDocument/prepareRename": { "result": { "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6}}, "placeholder": "foo" } }
    } });
    fake["doc_dir"] = json!(p(&e0.docs));
    fake["log"] = json!(p(&e0.log));
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    std::fs::write(&a, "fn foo() {}\n").unwrap();
    std::fs::write(&b, "fn bar() {}\n").unwrap();
    // F2 in a.rs, switch to b.rs: typing must not go to the invisible rename box, and
    // Enter must not rename in a.rs.
    let script = format!(
        "settle\n{READY}\nkey ctrl+right\nkey f2\nwait-for 3000 /lsp/rename/text == \"foo\"\n\
         key ctrl+pagedown\nassert-state /lsp/rename null\ntype zz\nassert-text zzfn\n\
         key ctrl+pageup\ntype q\nkey f2\nwait-for 3000 /lsp/rename/text == \"foo\"\n\
         key ctrl+s\nwait-for 3000 /active/dirty == false\nkey escape"
    );
    let (code, err, _) = run(&e, &script, &[&p(&e.ws), &p(&a), &p(&b)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "fn foo() {}\n");
}

// ---------------------------------------------------------------------------- lifecycle

#[test]
fn server_crash_restarts_and_reopens_documents() {
    let e0 = env(json!({}));
    let marker = e0.root.join("crashed");
    let mut fake = json!({ "on": { "textDocument/didChange": [ { "exit_once": 3, "marker": p(&marker) } ] } });
    fake["doc_dir"] = json!(p(&e0.docs));
    fake["log"] = json!(p(&e0.log));
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    let f = e.ws.join("r.rs");
    std::fs::write(&f, "start\n").unwrap();
    let script = format!(
        "settle\n{READY}\nkey ctrl+end\ntype A\n\
         wait-for 5000 /lsp/log contains \"restart\"\n{READY}\nwait-for 5000 /lsp/log contains \"server started (restart)\"\n\
         type B"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", serde_json::to_string_pretty(&st["lsp"]).unwrap_or_default());
    assert!(marker.exists());
    let msgs = received(&e);
    let opens = methods(&msgs, "textDocument/didOpen");
    assert_eq!(opens.len(), 2, "document must be re-opened after the restart");
    assert_eq!(opens[1]["params"]["textDocument"]["text"], "start\nA");
    assert_eq!(methods(&msgs, "initialize").len(), 2);
    assert_eq!(std::fs::read_to_string(e.docs.join("r.rs")).unwrap(), "start\nAB");
}

#[test]
fn missing_server_notifies_once() {
    let e = env_with(json!({}), json!({ "ferrum.lsp.servers": { "rust": { "command": if cfg!(windows) { r"C:\nonexistent\ferrum-no-such-language-server.exe" } else { "/nonexistent/ferrum-no-such-language-server" } } } }));
    let a = e.ws.join("a.rs");
    let b = e.ws.join("b.rs");
    std::fs::write(&a, "fn a() {}\n").unwrap();
    std::fs::write(&b, "fn b() {}\n").unwrap();
    let (code, err, st) = run(&e, "settle\nwait-for 3000 /notifications contains \"ferrum-no-such-language-server\"\nwait 200\nsettle", &[&p(&e.ws), &p(&a), &p(&b)]);
    assert_eq!(code, 0, "{err}");
    let n = st["notifications"].as_array().unwrap().iter().filter(|m| m.as_str().unwrap_or("").contains("ferrum-no-such-language-server")).count();
    assert_eq!(n, 1, "{st}");
    assert!(st["status"].as_array().unwrap().iter().any(|s| s.as_str().unwrap_or("").contains("not installed")), "{}", st["status"]);
}

#[test]
fn workspace_configuration_answered_from_settings() {
    let e = env_with(
        json!({ "on": { "initialized": [ { "send": { "jsonrpc": "2.0", "id": "auto", "method": "workspace/configuration", "params": { "items": [ { "section": "rust-analyzer" }, { "section": "editor.tabSize" } ] } } } ] } }),
        json!({ "rust-analyzer.cargo.features": ["a"], "editor.tabSize": 7 }),
    );
    let f = e.ws.join("w.rs");
    std::fs::write(&f, "x\n").unwrap();
    let (code, err, _) = run(&e, &format!("settle\n{READY}\nwait 200"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    let msgs = received(&e);
    let reply = msgs.iter().find(|m| m["id"] == 10000 && m.get("result").is_some()).expect("configuration reply");
    assert_eq!(reply["result"][0]["cargo"]["features"], json!(["a"]));
    assert_eq!(reply["result"][1], 7);
}

// ---------------------------------------------------------------------------- real server

/// End-to-end against rust-analyzer (run manually: `cargo test -p ferrum --test lsp -- --ignored`).
#[test]
#[ignore]
fn rust_analyzer_end_to_end() {
    let e = env_with(json!({}), json!({ "ferrum.lsp.servers": { "rust": { "command": "rust-analyzer" } } }));
    std::fs::write(e.ws.join("Cargo.toml"), "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n").unwrap();
    let f = e.ws.join("src/main.rs");
    std::fs::write(
        &f,
        "struct Point {\n    x: i32,\n    y: i32,\n}\n\nfn make() -> Point {\n    Point { x: 1, y: 2 }\n}\n\nfn main() {\n    let n: i32 = \"oops\";\n    let p = make();\n    let _ = n + p.y;\n    \n}\n",
    )
    .unwrap();
    let script = "settle\nwait-for 60000 /lsp/servers/0/status == \"Ready\"\nwait-for 120000 /lsp/diagnostics/errors >= 1\n\
         wait-for 1000 /lsp/problems contains \"mismatched types\"\n\
         key ctrl+g\ntype 14:5\nkey enter\ntype p.\nwait-for 30000 /lsp/completion/items contains \"x\"\nkey escape\n\
         key ctrl+g\ntype 12:14\nkey enter\nkey f12\nwait-for 20000 /active/cursors/0/line == 6\nassert-state /active/cursors/0/col 4";
    let (code, err, st) = run(&e, script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", serde_json::to_string_pretty(&st["lsp"]).unwrap_or_default());
}

// ------------------------------------------------- navigation history (VS Code semantics)

/// 60 numbered lines.
fn long_text(tag: &str) -> String {
    (1..=60).map(|i| format!("// {tag} {i}\n")).collect()
}

/// A workspace with `a.rs`, `b.rs`, `c.rs` (60 lines each) at the root.
fn nav_env() -> (Env, PathBuf) {
    let e = env(json!({}));
    for n in ["a", "b", "c"] {
        std::fs::write(e.ws.join(format!("{n}.rs")), long_text(n)).unwrap();
    }
    let a = e.ws.join("a.rs");
    (e, a)
}

/// The explorer row of `name` in a dump-state.
fn explorer_row(st: &Value, name: &str) -> usize {
    st["sidebarViews"][0]["state"]["rows"].as_array().and_then(|r| r.iter().position(|x| x["name"] == name)).unwrap_or_else(|| panic!("no row {name}: {}", st["sidebarViews"][0]["state"]["rows"]))
}

const QUICK_C: &str = "cmd workbench.action.quickOpen\ntype c.rs\nwait-for 10000 /quickInput/items contains \"c.rs\"\nkey enter\nwait-for 3000 /active/path contains \"c.rs\"";

/// Opening a file from the explorer and from Quick Open records where we were; Back walks
/// them in reverse, Forward again, and a file whose preview tab was replaced (closed) is
/// reopened by Back.
#[test]
fn history_records_explorer_and_quick_open() {
    let (e, a) = nav_env();
    let (code, err, st) = run(&e, "settle", &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}");
    let b = explorer_row(&st, "b.rs");
    let script = format!(
        "settle\nassert-state /titleBar/back/enabled false\nclick-at /sidebarViews/0/state/rows/{b}/rect\nwait-for 3000 /active/path contains \"b.rs\"\nsettle\n\
         assert-state /titleBar/back/enabled true\n{QUICK_C}\nsettle\n\
         key ctrl+alt+-\nwait-for 3000 /active/path contains \"b.rs\"\nkey ctrl+alt+-\nwait-for 3000 /active/path contains \"a.rs\"\nsettle\n\
         assert-state /titleBar/back/enabled false\nassert-state /titleBar/forward/enabled true\n\
         key ctrl+shift+-\nwait-for 3000 /active/path contains \"b.rs\"\nkey ctrl+shift+-\nwait-for 3000 /active/path contains \"c.rs\"\nsettle\n\
         assert-state /titleBar/forward/enabled false"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{}\n{}", st["titleBar"], st["lsp"]["nav"]);
}

/// A jump of more than 10 lines in one go (Ctrl+End, Ctrl+Home, go to line) is recorded;
/// moving a line at a time and typing are not.
#[test]
fn history_records_far_jumps_but_not_keystrokes() {
    let (e, a) = nav_env();
    let script = "settle\nkey down\nkey down\nkey down\nkey end\nsettle\nassert-state /titleBar/back/enabled false\n\
         type x\\n\\n\\n\ntext \\n\\n\\n\\n\\n\\n\\n\\n\\n\\n\\n\\nyz\nsettle\nassert-state /active/cursors/0/line 19\nassert-state /titleBar/back/enabled false\n\
         key ctrl+end\nsettle\nassert-state /titleBar/back/enabled true\n\
         key ctrl+alt+-\nassert-state /active/cursors/0/line 19\nassert-state /active/cursors/0/col 3\n\
         key ctrl+shift+-\nassert-state /active/cursors/0/line 76\n\
         key ctrl+home\nkey ctrl+alt+-\nassert-state /active/cursors/0/line 76";
    let (code, err, st) = run(&e, script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{}\n{}", st["active"]["cursors"], st["lsp"]["nav"]);
}

/// Going back to a file whose tab was closed reopens it, at the position it had.
#[test]
fn going_back_reopens_a_closed_file() {
    let (e, a) = nav_env();
    let script = format!(
        "settle\n{QUICK_C}\nsettle\nkey ctrl+g\ntype 30\nkey enter\nsettle\nkey ctrl+w\nwait-for 3000 /active/path contains \"a.rs\"\n\
         key ctrl+alt+-\nwait-for 3000 /active/path contains \"c.rs\"\nwait-for 3000 /active/cursors/0/line == 30\n\
         key ctrl+alt+-\nassert-state /active/cursors/0/line 1\nkey ctrl+alt+-\nwait-for 3000 /active/path contains \"a.rs\""
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{}\n{}", st["tabs"], st["lsp"]["nav"]);
}

/// Moving between editor groups is recorded; Back returns to the group it left.
#[test]
fn history_crosses_editor_groups() {
    let (e, a) = nav_env();
    let script = "settle\nkey ctrl+g\ntype 30\nkey enter\nkey ctrl+\\\nsettle\nassert-state /groups 2\nassert-state /activeGroup 1\n\
         key ctrl+home\nkey ctrl+1\nsettle\nassert-state /activeGroup 0\nassert-state /active/cursors/0/line 30\n\
         key ctrl+alt+-\nsettle\nassert-state /activeGroup 1\nassert-state /active/cursors/0/line 1\n\
         key ctrl+alt+-\nsettle\nassert-state /activeGroup 1\nassert-state /active/cursors/0/line 30\n\
         key ctrl+shift+-\nkey ctrl+shift+-\nsettle\nassert-state /activeGroup 0";
    let (code, err, st) = run(&e, script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]["nav"]);
}

/// file → go to definition (another file) → the title bar's Back → its Forward.
#[test]
fn definition_then_title_bar_back_and_forward() {
    let e = env(json!({}));
    let target = e.ws.join("src/lib.rs");
    let mut fake = json!({ "responses": {
        "textDocument/definition": { "result": [ { "uri": uri(&target), "range": {"start": {"line": 2, "character": 7}, "end": {"line": 2, "character": 11}} } ] }
    } });
    fake["doc_dir"] = json!(p(&e.docs));
    fake["log"] = json!(p(&e.log));
    std::fs::write(&e.fake_cfg, fake.to_string()).unwrap();
    std::fs::write(&target, "// lib\n\npub fn util() {}\n").unwrap();
    let f = e.ws.join("src/main.rs");
    std::fs::write(&f, "fn main() {\n    util();\n}\n").unwrap();
    let script = format!(
        "settle\n{READY}\nassert-state /titleBar/back/enabled false\nkey down\nkey end\nkey left left left\n\
         key f12\nwait-for 3000 /active/path contains \"lib.rs\"\nwait-for 2000 /active/cursors/0/line == 3\nsettle\n\
         assert-state /titleBar/back/enabled true\nassert-state /titleBar/forward/enabled false\n\
         click-at /titleBar/back/rect\nwait-for 3000 /active/path == {}\nassert-state /active/cursors/0/line 2\nassert-state /active/cursors/0/col 9\nsettle\n\
         assert-state /titleBar/back/enabled false\nassert-state /titleBar/forward/enabled true\n\
         click-at /titleBar/forward/rect\nwait-for 3000 /active/path contains \"lib.rs\"\nassert-state /active/cursors/0/line 3\nsettle\n\
         assert-state /titleBar/forward/enabled false",
        js(&f)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}\n{}", st["titleBar"], st["lsp"]["nav"]);
}

/// ctrl+hover underlines the word as a link, ctrl+click goes to its definition.
#[test]
fn ctrl_hover_link_and_ctrl_click_definition() {
    let e0 = env(json!({}));
    let f = e0.ws.join("k.rs");
    let mut fake = json!({ "responses": {
        "textDocument/definition": { "result": { "uri": uri(&f), "range": {"start": {"line": 3, "character": 3}, "end": {"line": 3, "character": 7}} } }
    } });
    fake["doc_dir"] = json!(p(&e0.docs));
    fake["log"] = json!(p(&e0.log));
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    std::fs::write(&f, "fn main() {\n    help();\n}\nfn help() {}\n").unwrap();
    // The text area, line height and advance come from dump-state: the middle of "help" on
    // line 2 (column 6.5).
    let (code, err, st) = run(&e, &format!("settle\n{READY}"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    let d = &st["active"]["display"];
    let (tx, ty) = (d["text"][0].as_f64().unwrap(), d["text"][1].as_f64().unwrap());
    let (lh, adv) = (d["lineH"].as_f64().unwrap(), d["adv"].as_f64().unwrap());
    let (x, y) = (tx + 6.5 * adv, ty + 1.5 * lh);
    let script = format!(
        "settle\n{READY}\nctrlmove {x} {y}\nassert-state /lsp/link \"help\"\nmove {x} {y}\nassert-state /lsp/link null\n\
         ctrlclick {x} {y}\nwait-for 3000 /active/cursors/0/line == 4\nassert-state /active/cursors/0/col 4\nkey ctrl+alt+-\nassert-state /active/cursors/0/line 2"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", serde_json::to_string_pretty(&st["lsp"]).unwrap_or_default());
}

// ------------------------------------------- Ctrl+click without (or past) a language server

/// The window point of (1-based line, 1-based column + 0.5) in `file` opened in `e.ws`.
fn point_of(e: &Env, file: &Path, line: u32, col: u32) -> (f64, f64) {
    let (code, err, st) = run(e, "settle", &[&p(&e.ws), &p(file)]);
    assert_eq!(code, 0, "{err}");
    let d = &st["active"]["display"];
    let (tx, ty) = (d["text"][0].as_f64().unwrap(), d["text"][1].as_f64().unwrap());
    let (lh, adv) = (d["lineH"].as_f64().unwrap(), d["adv"].as_f64().unwrap());
    (tx + (col as f64 - 0.5) * adv, ty + (line as f64 - 0.5) * lh)
}

/// A workspace whose only configured server is the fake Rust one: TypeScript, Python,
/// JSON and Markdown files have none.
#[cfg(feature = "bundled-grammars")]
fn click_env() -> Env {
    env(json!({}))
}

/// Ctrl+hover underlines an import specifier and Ctrl+click opens the imported file (no
/// server: Ferrum's own resolver); Back returns.
// the fallback without a server finds definitions and import paths with the grammar (none is
// installed as a component in this test)
#[cfg(feature = "bundled-grammars")]
#[test]
fn ctrl_click_on_an_import_opens_the_file_without_a_server() {
    let e = click_env();
    std::fs::write(e.ws.join("src/util.ts"), "export function util() {}\n").unwrap();
    let f = e.ws.join("src/app.ts");
    std::fs::write(&f, "import { util } from './util';\nutil();\n").unwrap();
    // `./util` is columns 23-28 of line 1
    let (x, y) = point_of(&e, &f, 1, 25);
    let script = format!(
        "settle\nctrlmove {x} {y}\nassert-state /lsp/link \"'./util'\"\nctrlclick {x} {y}\nwait-for 5000 /active/path contains \"util.ts\"\n\
         key ctrl+alt+-\nwait-for 3000 /active/path contains \"app.ts\""
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
}

/// Python: `from .models import User` opens models.py; a path in package.json and in a
/// Markdown link open the file they name.
// the fallback without a server finds definitions and import paths with the grammar (none is
// installed as a component in this test)
#[cfg(feature = "bundled-grammars")]
#[test]
fn ctrl_click_on_python_imports_and_paths_in_json_and_markdown() {
    let e = click_env();
    std::fs::create_dir_all(e.ws.join("app")).unwrap();
    std::fs::write(e.ws.join("app/models.py"), "class User:\n    pass\n").unwrap();
    let f = e.ws.join("app/views.py");
    std::fs::write(&f, "from .models import User\n").unwrap();
    let (x, y) = point_of(&e, &f, 1, 9);
    let (code, err, st) = run(&e, &format!("settle\nctrlclick {x} {y}\nwait-for 5000 /active/path contains \"models.py\""), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
    std::fs::write(e.ws.join("src/index.js"), "module.exports = 1;\n").unwrap();
    let pj = e.ws.join("package.json");
    std::fs::write(&pj, "{\n  \"main\": \"./src/index.js\"\n}\n").unwrap();
    let (x, y) = point_of(&e, &pj, 2, 16);
    let (code, err, st) = run(&e, &format!("settle\nctrlclick {x} {y}\nwait-for 5000 /active/path contains \"index.js\""), &[&p(&e.ws), &p(&pj)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
    let md = e.ws.join("README.md");
    std::fs::write(&md, "See [models](app/models.py) and https://example.com/docs.\n").unwrap();
    let (x, y) = point_of(&e, &md, 1, 17);
    let (code, err, st) = run(&e, &format!("settle\nctrlclick {x} {y}\nwait-for 5000 /active/path contains \"models.py\""), &[&p(&e.ws), &p(&md)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
    // a URL goes to the browser (recorded instead in scripted runs)
    let (x, y) = point_of(&e, &md, 1, 40);
    let (code, err, st) = run(&e, &format!("settle\nctrlclick {x} {y}\nsettle\nassert-state /lsp/openedUrl \"https://example.com/docs\""), &[&p(&e.ws), &p(&md)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
}

/// No server: Ctrl+click on a call jumps to the definition in the same file; one defined
/// in two other files offers both in a picker; none says so in the status bar.
// the fallback without a server finds definitions and import paths with the grammar (none is
// installed as a component in this test)
#[cfg(feature = "bundled-grammars")]
#[test]
fn ctrl_click_without_a_server_falls_back_to_definitions() {
    let e = click_env();
    let f = e.ws.join("main.py");
    std::fs::write(&f, "def helper():\n    pass\n\nhelper()\nshared()\nnowhere()\n").unwrap();
    std::fs::write(e.ws.join("a.py"), "def shared():\n    pass\n").unwrap();
    std::fs::write(e.ws.join("b.py"), "x = 1\n\ndef shared():\n    pass\n").unwrap();
    let (x, y) = point_of(&e, &f, 4, 3);
    let (code, err, st) = run(&e, &format!("settle\nctrlclick {x} {y}\nwait-for 3000 /active/cursors/0/line == 1\nassert-state /active/cursors/0/col 5\nkey ctrl+alt+-\nassert-state /active/cursors/0/line 4"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
    let (x, y) = point_of(&e, &f, 5, 3);
    let (code, err, st) = run(&e, &format!("settle\nctrlclick {x} {y}\nwait-for 5000 /quickInput/items/1 != null\nassert-state /quickInput/items/2 null\nkey enter\nwait-for 3000 /active/path contains \".py\"\nsettle"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["quickInput"]);
    assert!(st["active"]["path"].as_str().is_some_and(|s| s.ends_with("a.py") || s.ends_with("b.py")), "{}", st["active"]["path"]);
    let (x, y) = point_of(&e, &f, 6, 3);
    let (code, err, st) = run(&e, &format!("settle\nctrlclick {x} {y}\nwait-for 5000 /status contains \"No definition found for 'nowhere'\""), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["status"]);
}

/// A server that answers no definition: the same-file fallback, then the status message.
// the fallback without a server finds definitions and import paths with the grammar (none is
// installed as a component in this test)
#[cfg(feature = "bundled-grammars")]
#[test]
fn ctrl_click_when_the_server_finds_nothing() {
    let e = env(json!({ "responses": { "textDocument/definition": { "result": [] } } }));
    let f = e.ws.join("src/main.rs");
    std::fs::write(&f, "fn local() {}\nfn main() {\n    local();\n    missing();\n}\n").unwrap();
    let (x, y) = point_of(&e, &f, 3, 6);
    let (code, err, st) = run(&e, &format!("settle\n{READY}\nctrlclick {x} {y}\nwait-for 3000 /active/cursors/0/line == 1\nassert-state /active/cursors/0/col 4"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
    let (x, y) = point_of(&e, &f, 4, 6);
    let (code, err, st) = run(&e, &format!("settle\n{READY}\nctrlclick {x} {y}\nwait-for 5000 /status contains \"No definition found for 'missing'\""), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["status"]);
}

/// End to end with the real rust-analyzer (when installed; slow, so ignored by default):
/// Ctrl+click on a call into another file jumps to its definition, Ctrl+click on `mod`
/// opens the module, and Back returns each time.
/// `cargo test -p ferrum --test lsp -- --ignored real_rust_analyzer`
#[test]
#[ignore]
fn real_rust_analyzer_ctrl_click() {
    let Some(ra) = std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join("rust-analyzer")).find(|f| f.is_file())) else {
        eprintln!("rust-analyzer not installed: skipped");
        return;
    };
    let e = env_with(json!({}), json!({ "ferrum.lsp.servers": { "rust": { "command": ra.to_string_lossy(), "args": [] } } }));
    std::fs::write(e.ws.join("Cargo.toml"), "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n").unwrap();
    std::fs::write(e.ws.join("src/util.rs"), "pub fn helper() {\n    println!(\"hi\");\n}\n").unwrap();
    let f = e.ws.join("src/main.rs");
    std::fs::write(&f, "mod util;\n\nfn main() {\n    util::helper();\n}\n").unwrap();
    let (x, y) = point_of(&e, &f, 4, 13);
    let (mx, my) = point_of(&e, &f, 1, 6);
    // rust-analyzer answers once it has loaded the crate: retry the click until it does
    let script = format!(
        "settle\nwait-for 60000 /lsp/servers/0/status == \"Ready\"\nwait 8000\nctrlclick {x} {y}\nwait-for 60000 /active/path contains \"util.rs\"\nassert-state /active/cursors/0/line 1\nassert-state /active/cursors/0/col 8\n\
         key ctrl+alt+-\nwait-for 3000 /active/path contains \"main.rs\"\nassert-state /active/cursors/0/line 4\n\
         ctrlclick {mx} {my}\nwait-for 20000 /active/path contains \"util.rs\"\nkey ctrl+alt+-\nwait-for 3000 /active/path contains \"main.rs\""
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["lsp"]);
}

/// Restricted Mode says that language servers are off (and the server-less fallback
/// still works); a missing server's notice names the install command.
// the fallback without a server finds definitions and import paths with the grammar (none is
// installed as a component in this test)
#[cfg(feature = "bundled-grammars")]
#[test]
fn ctrl_click_in_restricted_mode_and_missing_server_notice() {
    let e = click_env();
    record_trust(&e.cfg, &e.ws, false);
    let f = e.ws.join("main.py");
    std::fs::write(&f, "def helper():\n    pass\n\nhelper()\n").unwrap();
    let (x, y) = point_of(&e, &f, 4, 3);
    let (code, err, st) = run(&e, &format!("settle\nctrlclick {x} {y}\nwait-for 3000 /active/cursors/0/line == 1\nwait-for 3000 /toasts contains \"Restricted Mode\""), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["toasts"]);
    let e = env_with(json!({}), json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] }, "python": { "command": "pyright-langserver", "args": ["--stdio"] } } }));
    let f = e.ws.join("main.py");
    std::fs::write(&f, "x = 1\n").unwrap();
    let (code, err, st) = run(&e, "settle\nwait-for 10000 /toasts contains \"pyright\"\nsettle", &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["toasts"]);
    let msg = st["toasts"].to_string();
    assert!(msg.contains("npm install -g pyright"), "{msg}");
}

/// `$/progress` shows in the status bar item; `window/logMessage` lands in the log.
#[test]
fn progress_in_status_bar_and_log_messages() {
    let e = env(json!({ "on": { "initialized": [
        { "send": { "jsonrpc": "2.0", "method": "$/progress", "params": { "token": "idx", "value": { "kind": "begin", "title": "Indexing", "percentage": 0 } } } },
        { "send": { "jsonrpc": "2.0", "method": "$/progress", "params": { "token": "idx", "value": { "kind": "report", "percentage": 42 } } } },
        { "send": { "jsonrpc": "2.0", "method": "window/logMessage", "params": { "type": 3, "message": "hello from the server" } } }
    ], "textDocument/didSave": [
        { "send": { "jsonrpc": "2.0", "method": "$/progress", "params": { "token": "idx", "value": { "kind": "end" } } } }
    ] } }));
    let f = e.ws.join("g.rs");
    std::fs::write(&f, "x\n").unwrap();
    let script = format!(
        "settle\n{READY}\nwait-for 3000 /status contains \"ferrum-fake-lsp: Indexing 42%\"\nwait-for 3000 /lsp/log contains \"hello from the server\"\n\
         key ctrl+s\nwait-for 3000 /status contains \"ferrum-fake-lsp\"\nwait-for 3000 /lsp/servers/0/progress == []"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", serde_json::to_string_pretty(&st).unwrap_or_default());
    assert!(st["status"].as_array().unwrap().iter().any(|s| s == "ferrum-fake-lsp"), "{}", st["status"]);
}

/// Snippet mirrors (`${1:v}` twice) are edited together; choices open a list.
#[test]
fn snippet_mirrors_and_choices() {
    let e = env(json!({ "responses": {
        "textDocument/completion": [
            { "result": [ { "label": "letv", "kind": 15, "insertTextFormat": 2, "insertText": "let ${1:v} = ${1:v} + ${2|one,two,three|};$0" } ] }
        ]
    } }));
    let f = e.ws.join("m.rs");
    std::fs::write(&f, "fn main() {\n    le\n}\n").unwrap();
    let script = format!(
        "settle\n{READY}\nkey ctrl+home\nkey down\nkey end\ntype t\nwait-for 3000 /lsp/completion/visible == true\nkey enter\n\
         assert-text     let v = v + one;\nassert-state /active/selections [\"v\", \"v\"]\ntype total\nassert-text     let total = total + one;\n\
         key tab\nassert-state /lsp/completion/items [\"one\", \"two\", \"three\"]\nkey down\nkey enter\nassert-text     let total = total + two;\n\
         key tab\nassert-state /lsp/snippet null"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", serde_json::to_string_pretty(&st["lsp"]).unwrap_or_default());
    assert_eq!(std::fs::read_to_string(e.docs.join("m.rs")).unwrap(), doc_text(&st, "m.rs"));
}

/// `workspace/didChangeWatchedFiles` is sent for saves matching registered globs.
#[test]
fn watched_files_notifications() {
    let e = env(json!({ "on": { "initialized": [ { "send": { "jsonrpc": "2.0", "id": "auto", "method": "client/registerCapability", "params": { "registrations": [
        { "id": "w1", "method": "workspace/didChangeWatchedFiles", "registerOptions": { "watchers": [ { "globPattern": "**/*.rs" } ] } } ] } } } ] } }));
    let f = e.ws.join("src/w.rs");
    std::fs::write(&f, "x\n").unwrap();
    let (code, err, _) = run(&e, &format!("settle\n{READY}\nwait 200\nkey ctrl+end\ntype y\nkey ctrl+s\nsettle\nwait 200"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    let msgs = received(&e);
    let w = methods(&msgs, "workspace/didChangeWatchedFiles");
    assert!(!w.is_empty(), "no didChangeWatchedFiles");
    assert!(w.iter().any(|m| m["params"]["changes"][0]["uri"].as_str().is_some_and(|u| u.ends_with("src/w.rs"))));
}

/// "Restart Language Server" starts a new process and re-opens the documents.
#[test]
fn restart_command_reopens_documents() {
    let e = env(json!({}));
    let f = e.ws.join("r.rs");
    std::fs::write(&f, "a\n").unwrap();
    let (code, err, _) = run(&e, &format!("settle\n{READY}\ncmd ferrum.lsp.restartServer\nwait-for 5000 /lsp/docs/0/version >= 1\n{READY}\nkey ctrl+end\ntype b"), &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    let msgs = received(&e);
    assert_eq!(methods(&msgs, "initialize").len(), 2);
    assert_eq!(methods(&msgs, "textDocument/didOpen").len(), 2);
    assert_eq!(std::fs::read_to_string(e.docs.join("r.rs")).unwrap(), "a\nb");
}

// ---------------------------------------------------------------------------- atomic workspace edits

fn ins_at(line: u32, ch: u32, t: &str) -> Value {
    json!({ "range": {"start": {"line": line, "character": ch}, "end": {"line": line, "character": ch}}, "newText": t })
}

/// A rename across several files is all-or-nothing.
/// Typing in ANY document the edit names while the server computes it refuses the whole
/// edit (nothing applied, the message names the document); a document the edit had to open
/// is closed again. Without typing, every file is edited (unopened ones open dirty).
#[test]
fn multi_file_rename_is_all_or_nothing() {
    let e0 = env(json!({}));
    let (main, b, c) = (e0.ws.join("main.rs"), e0.ws.join("b.rs"), e0.ws.join("c_unopened.rs"));
    std::fs::write(&main, "fn main() {\n    let alpha = 1;\n}\n").unwrap();
    std::fs::write(&b, "fn alpha() {}\n").unwrap();
    std::fs::write(&c, "// alpha\n").unwrap();
    let fake = |delay: u64| {
        json!({ "caps": { "renameProvider": true }, "doc_dir": p(&e0.docs), "log": p(&e0.log), "responses": {
            "textDocument/rename": { "delay_ms": delay, "result": { "changes": {
                uri(&main): [ { "range": {"start": {"line": 1, "character": 8}, "end": {"line": 1, "character": 13}}, "newText": "beta" } ],
                uri(&b): [ { "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 8}}, "newText": "beta" } ],
                uri(&c): [ { "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 8}}, "newText": "beta" } ]
            } } }
        } })
    };
    std::fs::write(&e0.fake_cfg, fake(600).to_string()).unwrap();
    let e = e0;
    let rename = "key ctrl+home down right right right right right right right right right\nkey f2\ntype beta\nkey enter";
    // f9b: type in b.rs (another participant) while the server works.
    let script = format!(
        "settle\n{READY}\ncmd workbench.action.quickOpen\ntype b.rs\nsettle\nkey enter\nsettle\ncmd workbench.action.previousEditor\nsettle\n\
         {rename}\ncmd workbench.action.nextEditor\nkey ctrl+home\ntype XYZ\n\
         wait-for 5000 /notifications contains \"Nothing was changed\"\nwait-for 5000 /lsp/editJobs == 0\nsettle"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&main)]);
    assert_eq!(code, 0, "{err}\n{}", st["notifications"]);
    let note = st["notifications"].to_string();
    assert!(note.contains("b.rs changed"), "{note}");
    assert_eq!(doc_text(&st, "main.rs"), "fn main() {\n    let alpha = 1;\n}\n", "main.rs half-applied");
    assert_eq!(doc_text(&st, "b.rs"), "XYZfn alpha() {}\n", "b.rs got the edit on top of the typing");
    assert!(!st["tabs"].to_string().contains("c_unopened.rs"), "the document opened for the refused edit stayed open: {}", st["tabs"]);
    for name in ["main.rs", "b.rs"] {
        assert_eq!(std::fs::read_to_string(e.docs.join(name)).unwrap(), doc_text(&st, name), "server mirror of {name}");
    }
    // No typing: all three files are edited (c_unopened.rs opens as a dirty tab).
    let script = format!(
        "settle\n{READY}\ncmd workbench.action.quickOpen\ntype b.rs\nsettle\nkey enter\nsettle\ncmd workbench.action.previousEditor\nsettle\n\
         {rename}\nwait-for 5000 /tabs contains \"c_unopened.rs\"\nwait-for 5000 /lsp/editJobs == 0\nwait-for 5000 /lsp/docs/1/text == \"// beta\\n\"\nsettle"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&main)]);
    assert_eq!(code, 0, "{err}\n{}\n{}", st["notifications"], st["lsp"]["docs"]);
    assert_eq!(doc_text(&st, "main.rs"), "fn main() {\n    let beta = 1;\n}\n");
    assert_eq!(doc_text(&st, "b.rs"), "fn beta() {}\n");
    assert_eq!(doc_text(&st, "c_unopened.rs"), "// beta\n");
}

/// The requesting document typed into while the edit waits for another
/// file to load: nothing at all is applied (the loaded file is closed again).
#[test]
fn rename_waiting_for_a_load_applies_nothing_when_a_participant_moved_on() {
    let e0 = env(json!({}));
    let (main, big) = (e0.ws.join("main.rs"), e0.ws.join("a_big.rs"));
    std::fs::write(&main, "fn main() {\n    let alpha = 1;\n}\n").unwrap();
    let mut big_text = String::from("fn alpha() {}\n");
    for i in 0..60_000 {
        big_text.push_str(&format!("// filler line {i}\n"));
    }
    std::fs::write(&big, &big_text).unwrap();
    let other = e0.ws.join("other.rs");
    std::fs::write(&other, "// other\n").unwrap();
    let fake = json!({ "caps": { "renameProvider": true }, "doc_dir": p(&e0.docs), "log": p(&e0.log), "responses": {
        "textDocument/rename": { "delay_ms": 300, "result": { "changes": {
            uri(&main): [ { "range": {"start": {"line": 1, "character": 8}, "end": {"line": 1, "character": 13}}, "newText": "beta" } ],
            uri(&big): [ { "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 8}}, "newText": "beta" } ],
            uri(&other): [ ins_at(0, 0, "") ]
        } } }
    } });
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    let script = format!(
        "settle\n{READY}\ncmd workbench.action.quickOpen\ntype other.rs\nsettle\nkey enter\nsettle\ncmd workbench.action.previousEditor\nsettle\n\
         key ctrl+home down right right right right right right right right right\nkey f2\ntype beta\nkey enter\n\
         cmd workbench.action.nextEditor\nkey ctrl+end\ntype TYPED\n\
         wait-for 8000 /notifications contains \"Nothing was changed\"\nwait-for 5000 /lsp/editJobs == 0\nsettle"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&main)]);
    assert_eq!(code, 0, "{err}\n{}", st["notifications"]);
    assert_eq!(doc_text(&st, "main.rs"), "fn main() {\n    let alpha = 1;\n}\n");
    assert!(!st["tabs"].to_string().contains("a_big.rs"), "{}", st["tabs"]);
    assert!(st["docs"].as_array().unwrap().iter().all(|d| d["dirty"] == false || d["title"] == "other.rs"), "{}", st["docs"]);
}

/// Review gap: `window/showDocument` from a server is refused (`success: false`), nothing opens.
#[test]
fn show_document_requests_are_refused() {
    let e0 = env(json!({}));
    let main = e0.ws.join("main.rs");
    std::fs::write(&main, "fn main() {}\n").unwrap();
    let target = e0.ws.join("target.rs");
    std::fs::write(&target, "// t\n").unwrap();
    let fake = json!({ "doc_dir": p(&e0.docs), "log": p(&e0.log), "on": { "textDocument/didOpen": [
        { "send": { "jsonrpc": "2.0", "id": "auto", "method": "window/showDocument", "params": { "uri": uri(&target), "takeFocus": true } } },
        { "send": { "jsonrpc": "2.0", "id": "auto", "method": "window/showDocument", "params": { "uri": "https://example.invalid/x", "external": true } } }
    ] } });
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    let (code, err, st) = run(&e, &format!("settle\n{READY}\nsettle"), &[&p(&e.ws), &p(&main)]);
    assert_eq!(code, 0, "{err}");
    let replies: Vec<Value> = received(&e).into_iter().filter(|m| m["id"].as_i64().is_some_and(|i| i >= 10_000) && m.get("result").is_some()).collect();
    assert_eq!(replies.len(), 2, "{replies:?}");
    assert!(replies.iter().all(|r| r["result"]["success"] == false), "{replies:?}");
    assert_eq!(st["docCount"], 1, "a document was opened for the server: {}", st["docs"]);
    // The client never advertised the capability.
    let init = received(&e).into_iter().find(|m| m["method"] == "initialize").unwrap();
    assert_eq!(init["params"]["capabilities"]["window"]["showDocument"]["support"], false);
}

/// The random-operations invariant with multi-file renames racing typing in
/// every participating file. Each successful rename inserts `R` at the start of the first
/// line of ALL three files, so the three counts of leading `R`s stay equal (every buffer is
/// either fully pre-edit + the user's typing, or fully post-edit), and every server mirror
/// equals its buffer.
#[test]
fn multi_file_renames_racing_typing_stay_atomic() {
    let e0 = env(json!({}));
    let files: Vec<PathBuf> = ["m1.rs", "m2.rs", "m3.rs"].iter().map(|n| e0.ws.join(n)).collect();
    for f in &files {
        std::fs::write(f, "fn x() {}\n// tail\n").unwrap();
    }
    let mut changes = serde_json::Map::new();
    for f in &files {
        changes.insert(uri(f), json!([ins_at(0, 0, "R")]));
    }
    let fake = json!({ "doc_dir": p(&e0.docs), "log": p(&e0.log), "responses": {
        "textDocument/prepareRename": { "result": { "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 4}}, "placeholder": "x" } },
        "textDocument/rename": { "delay_ms": 120, "result": { "changes": changes } }
    } });
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut rnd = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let words = ["a", "zz", "é", "😀", "{}", "日本"];
    let open = |n: &str| format!("cmd workbench.action.quickOpen\ntype {n}\nsettle\nkey enter\nsettle");
    let mut script = vec!["settle".to_string(), READY.to_string(), open("m2.rs"), open("m1.rs")];
    let quiet = "wait-for 5000 /lsp/pendingRequests == 0\nwait-for 5000 /lsp/editJobs == 0";
    let (mut quiet_renames, mut raced) = (0, 0);
    for _ in 0..70 {
        let step = match rnd(10) {
            0..=2 => {
                // F2 on the first line of the active file; then either wait for the reply, or
                // race it: type in the requesting file or in another participant at once
                // (the reply is 120 ms away), which must refuse the WHOLE edit.
                let r = rnd(4);
                if r == 0 {
                    quiet_renames += 1;
                } else {
                    raced += 1;
                }
                let race = match r {
                    0 => quiet.to_string(),
                    1 => format!("key ctrl+end\ntext {}", words[rnd(words.len() as u64) as usize]),
                    2 => format!("cmd workbench.action.nextEditor\nkey ctrl+end\ntext {}", words[rnd(words.len() as u64) as usize]),
                    _ => format!("cmd workbench.action.previousEditor\nkey ctrl+end\nkey enter\ntext {}", words[rnd(words.len() as u64) as usize]),
                };
                format!("wait-for 5000 /lsp/activeTracked == true\n{quiet}\nkey ctrl+home\nkey right right right\nkey f2\nwait-for 3000 /lsp/rename != null\ntype y\nkey enter\n{race}")
            }
            3..=5 => format!("key ctrl+end\ntext {}", words[rnd(words.len() as u64) as usize]),
            6 => "key ctrl+end\nkey enter".into(),
            7 => "cmd workbench.action.nextEditor".into(),
            8 => "cmd workbench.action.previousEditor".into(),
            _ => "settle".into(),
        };
        script.push(step);
    }
    script.push(format!("settle\n{quiet}\nsettle"));
    let (code, err, st) = run(&e, &script.join("\n"), &[&p(&e.ws), &p(&files[0])]);
    assert_eq!(code, 0, "{err}\n{}", serde_json::to_string_pretty(&st["notifications"]).unwrap_or_default());
    assert!(quiet_renames >= 3 && raced >= 3, "{quiet_renames} {raced}");
    // Equal counts of leading R's in all three buffers (unopened ones: the disk text is the
    // buffer; a refused edit closed what it opened).
    let text_of = |f: &Path| -> String {
        let name = f.file_name().unwrap().to_string_lossy().into_owned();
        let t = doc_text(&st, &name);
        if t.is_empty() { std::fs::read_to_string(f).unwrap() } else { t.to_string() }
    };
    let counts: Vec<usize> = files.iter().map(|f| text_of(f).lines().next().unwrap_or("").chars().take_while(|c| *c == 'R').count()).collect();
    assert!(counts.iter().all(|c| *c == counts[0]), "a rename was applied to some files only: {counts:?}\n{}", st["lsp"]["docs"]);
    // Exactly the renames nobody raced were applied: a raced one (typing in any participant
    // while the server computed it) never lands, not even "consistently" in every file.
    assert_eq!(counts[0], quiet_renames, "raced renames were applied: {counts:?} quiet={quiet_renames} raced={raced}\n{err}");
    let msgs = received(&e);
    assert!(msgs.iter().all(|m| m.get("fake_error").is_none()), "{:?}", msgs.iter().filter(|m| m.get("fake_error").is_some()).collect::<Vec<_>>());
    for d in st["lsp"]["docs"].as_array().unwrap() {
        let name = d["uri"].as_str().unwrap().rsplit('/').next().unwrap();
        let server = std::fs::read_to_string(e.docs.join(name)).unwrap_or_else(|_| panic!("no server copy of {name}"));
        assert_eq!(server, d["text"].as_str().unwrap(), "server copy of {name} diverged from the buffer");
    }
}

/// A multi-file workspace edit whose LAST step fails (create of an
/// existing file) after its text edits were applied is rolled back EXACTLY — for every
/// participating document text, dirty flag, undo / redo depth (the server's edit is not in
/// the history: Ctrl+Z never brings it back), the active view's cursors / selections /
/// scroll, every tab's preview flag, the document set (one opened only for the edit is
/// closed again) — and every server mirror equals its buffer. Random user states (typing,
/// undo, redo, saves, editor switches, a preview tab) before each refused edit.
#[test]
fn rolled_back_edits_restore_every_document_exactly() {
    let e0 = env(json!({}));
    let names = ["a.rs", "b.rs", "c.rs"];
    for n in names {
        std::fs::write(e0.ws.join(n), format!("fn {}() {{}}\n", &n[..1])).unwrap();
    }
    std::fs::write(e0.ws.join("exists.txt"), "x\n").unwrap();
    let mut dc: Vec<Value> = names
        .iter()
        .map(|n| json!({ "textDocument": { "uri": uri(&e0.ws.join(n)), "version": null }, "edits": [ins_at(0, 0, &format!("// SERVER {n}\n"))] }))
        .collect();
    dc.push(json!({ "kind": "create", "uri": uri(&e0.ws.join("exists.txt")) }));
    let fake = json!({ "doc_dir": p(&e0.docs), "log": p(&e0.log), "on": { "textDocument/hover": [ { "send": { "jsonrpc": "2.0", "id": "auto", "method": "workspace/applyEdit", "params": { "label": "rb", "edit": { "documentChanges": dc } } } } ] } });
    std::fs::write(&e0.fake_cfg, fake.to_string()).unwrap();
    let e = e0;
    let mut seed: u64 = 0x1234_5678_9abc_def1;
    let mut rnd = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let open = |n: &str, _pin: bool| format!("cmd workbench.action.quickOpen\ntype {n}\nsettle\nkey enter\nsettle");
    let mut script = vec!["settle".to_string(), READY.to_string(), open("b.rs", true), open("a.rs", true)];
    let mut dumps = Vec::new();
    for round in 0..12 {
        for _ in 0..1 + rnd(5) {
            script.push(match rnd(8) {
                0 | 1 => format!("key ctrl+end\ntext u{round}"),
                2 => "key ctrl+z".into(),
                3 => "key ctrl+shift+z".into(),
                4 => "key ctrl+s\nsettle".into(),
                5 => "cmd workbench.action.nextEditor".into(),
                6 => "key ctrl+home\nkey shift+right shift+right".into(),
                _ => "settle".into(),
            });
        }
        let before = e.root.join(format!("before-{round}.json"));
        let after = e.root.join(format!("after-{round}.json"));
        script.push(format!(
            "settle\nwait-for 5000 /lsp/editJobs == 0\ndump-state {}\ncmd editor.action.showHover\nwait-for 5000 /notifications contains \"exists.txt\"\nwait-for 5000 /lsp/editJobs == 0\nsettle\ndump-state {}\ncmd notifications.clearAll",
            before.display(),
            after.display()
        ));
        dumps.push((before, after));
    }
    let (code, err, st) = run(&e, &script.join("\n"), &[&p(&e.ws), &p(&e.ws.join("a.rs"))]);
    assert_eq!(code, 0, "{err}\n{}", serde_json::to_string_pretty(&st["notifications"]).unwrap_or_default());
    let pick = |v: &Value| -> Value {
        let mut docs: Vec<Value> = v["docs"].as_array().unwrap().iter().map(|d| json!([d["title"], d["text"], d["dirty"], d["undo"], d["redo"]])).collect();
        docs.sort_by_key(|d| d.to_string());
        let tabs: Vec<Value> = v["tabs"].as_array().unwrap().iter().map(|t| json!([t["title"], t["dirty"], t["preview"], t["active"]])).collect();
        let a = &v["active"];
        json!({ "docs": docs, "tabs": tabs, "active": [a["title"], a["text"], a["cursors"], a["selections"], a["scrollTop"], a["scrollX"]] })
    };
    let mut refused = 0;
    for (b, a) in &dumps {
        let (vb, va): (Value, Value) = (
            serde_json::from_str(&std::fs::read_to_string(b).unwrap()).unwrap(),
            serde_json::from_str(&std::fs::read_to_string(a).unwrap()).unwrap(),
        );
        assert!(va["notifications"].to_string().contains("Nothing was changed"), "{}", va["notifications"]);
        assert_eq!(pick(&va), pick(&vb), "state after the rolled-back edit differs from before ({})", b.display());
        assert!(!va["docs"].to_string().contains("SERVER"), "server text survived: {}", va["docs"]);
        refused += 1;
    }
    assert_eq!(refused, 12);
    // Mirrors equal buffers (every rollback reached the server as a newer version).
    for d in st["lsp"]["docs"].as_array().unwrap() {
        let name = d["uri"].as_str().unwrap().rsplit('/').next().unwrap();
        let server = std::fs::read_to_string(e.docs.join(name)).unwrap_or_else(|_| panic!("no server copy of {name}"));
        assert_eq!(server, d["text"].as_str().unwrap(), "server copy of {name} diverged from the buffer");
    }
    let msgs = received(&e);
    assert!(msgs.iter().all(|m| m.get("fake_error").is_none()), "{:?}", msgs.iter().filter(|m| m.get("fake_error").is_some()).collect::<Vec<_>>());
    // Ctrl+Z after a rollback never brings the server's text back.
    let undo_all = "key ctrl+z\n".repeat(30);
    let (code, err, st2) = run(
        &e,
        &format!("settle\n{READY}\nkey ctrl+end\ntext mine\ncmd editor.action.showHover\nwait-for 5000 /notifications contains \"exists.txt\"\nsettle\n{undo_all}settle"),
        &[&p(&e.ws), &p(&e.ws.join("a.rs"))],
    );
    assert_eq!(code, 0, "{err}");
    assert!(!st2["docs"].to_string().contains("SERVER"), "{}", st2["docs"]);
}
