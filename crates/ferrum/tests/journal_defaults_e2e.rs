//! End-to-end tests with the real binary (private state folders): no file watcher
//! A language server's delete, a parent folder renamed during a save.
#![cfg(unix)]

mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;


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
    /// Every file below the workspace folder (relative names).
    #[allow(dead_code)]
    fn ls(&self) -> Vec<String> {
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
        let mut v = Vec::new();
        walk(&self.ws, &self.ws, &mut v);
        v.sort();
        v
    }
}

static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn run_with(e: &Env, s: &str, args: &[&str], envs: &[(&str, &str)]) -> (String, Value) {
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dump = e.root.join(format!("dump-{n}.json"));
    let sp = e.root.join(format!("script-{n}.txt"));
    std::fs::write(&sp, s.replace("DUMP", &format!("dump-state {}", dump.display()))).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    c.arg("--no-render").arg("--script").arg(&sp).args(args).env_remove("FERRUM_STATE_DIR").env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_LOG", "warn");
    for (k, v) in envs {
        c.env(k, v);
    }
    let out = common::output(&mut c);
    let d = serde_json::from_str(&std::fs::read_to_string(&dump).unwrap_or_default()).unwrap_or(Value::Null);
    (String::from_utf8_lossy(&out.stderr).into_owned(), d)
}

fn rd(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap_or_default()).unwrap_or(Value::Null)
}

fn toasts(d: &Value) -> Vec<String> {
    d["toasts"].as_array().map(|a| a.iter().filter_map(|t| t["message"].as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn modals(d: &Value) -> Vec<String> {
    let mut v: Vec<String> = d["modalQueue"].as_array().map(|a| a.iter().filter_map(|m| m.as_str().map(str::to_string)).collect()).unwrap_or_default();
    if let Some(m) = d["modal"]["message"].as_str() {
        v.insert(0, m.to_string());
    }
    v
}

fn doc<'a>(d: &'a Value, suffix: &str) -> Option<&'a Value> {
    d["docs"].as_array()?.iter().find(|x| x["path"].as_str().is_some_and(|p| p.ends_with(suffix)))
}

/// No file watcher (the system's inotify instances are exhausted — simulated): the user
/// is told once, in VS Code's words; a clean document still learns about an external change
/// when the window regains focus; a later Save of a dirty one asks before replacing it.
#[test]
fn without_a_file_watcher_the_user_is_told_and_files_are_checked_on_focus() {
    let e = env(json!({}));
    let a = e.ws.join("a.txt");
    std::fs::write(&a, "base\n").unwrap();
    let d1 = e.root.join("d1.json");
    let d2 = e.root.join("d2.json");
    let s = format!(
        "settle\nwait-for 10000 /active/loaded == true\nwrite-file {a} EXTERNAL\\n\nsettle\nwait 400\nsettle\ndump-state {d1}\nblur\nfocus\nsettle\nwait-for 5000 /active/text == \"EXTERNAL\\n\"\ndump-state {d2}\nwrite-file {a} SECOND\\n\ntype Y\nkey ctrl+s\nsettle\nwait 500\nsettle\nDUMP\ncrash\n",
        a = a.display(),
        d1 = d1.display(),
        d2 = d2.display()
    );
    // (`FERRUM_TEST_NOINOTIFY=<shim.so>`: the real thing — a library making inotify_init fail.)
    let shim = std::env::var("FERRUM_TEST_NOINOTIFY").ok();
    let envs: Vec<(&str, &str)> = match &shim {
        Some(p) => vec![("LD_PRELOAD", p.as_str())],
        None => vec![("FERRUM_TEST_NO_WATCHER", "1")],
    };
    let (err, d) = run_with(&e, &s, &[e.ws.to_str().unwrap(), a.to_str().unwrap()], &envs);
    let (x1, x2) = (rd(&d1), rd(&d2));
    let told: Vec<String> = toasts(&x1).into_iter().filter(|t| t.contains("Unable to watch for file changes")).collect();
    assert_eq!(told.len(), 1, "told once: {:?} ({err})", toasts(&x1));
    assert_eq!(doc(&x1, "a.txt").and_then(|v| v["text"].as_str()), Some("base\n"), "(not watched: unchanged until focus)");
    assert_eq!(doc(&x2, "a.txt").and_then(|v| v["text"].as_str()), Some("EXTERNAL\n"), "re-read when the window regained focus: {x2}");
    // The third change is not seen (no focus change): the Save finds it and asks.
    assert!(modals(&d).iter().any(|m| m.contains("has changed on disk since you opened it")), "{:?}", modals(&d));
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "SECOND\n");
    assert_eq!(toasts(&d).iter().filter(|t| t.contains("Unable to watch")).count(), 1, "still once");
}

/// A workspace whose Rust language server is the fake one, answering a hover with a
/// `workspace/applyEdit` that deletes `a.rs`.
fn lsp_delete_env(settings: Value) -> (Env, PathBuf, PathBuf) {
    let e = env(json!({}));
    let a = e.ws.join("a.rs");
    let fake_cfg = e.root.join("fake.json");
    let docs = e.root.join("lspdocs");
    std::fs::create_dir_all(&docs).unwrap();
    let dc = json!([{ "kind": "delete", "uri": format!("file://{}", a.display()) }]);
    let mut fake = json!({ "on": { "textDocument/hover": [ { "send": { "jsonrpc": "2.0", "id": "auto", "method": "workspace/applyEdit", "params": { "label": "del", "edit": { "documentChanges": dc } } } } ] } });
    fake["doc_dir"] = json!(docs.to_string_lossy());
    std::fs::write(&fake_cfg, fake.to_string()).unwrap();
    let mut s = json!({ "ferrum.lsp.servers": { "rust": { "command": env!("CARGO_BIN_EXE_ferrum-fake-lsp"), "args": [] } }, "files.enableTrash": false });
    if let Value::Object(extra) = settings {
        for (k, v) in extra {
            s[k] = v;
        }
    }
    std::fs::write(e.cfg.join("settings.json"), s.to_string()).unwrap();
    let _ = std::fs::remove_file(e.cfg.join("workspace-trust.json"));
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &e.ws, true).unwrap();
    (e, a, fake_cfg)
}

/// A language server deletes a file whose save is pending (held in its Prepare phase /
/// waiting for a slow formatter): the user is asked (the editor has unsaved changes); after
/// Apply the pending save never creates the file again and the editor keeps its text,
/// marked deleted. Cancel deletes nothing.
#[test]
fn a_language_servers_delete_goes_through_the_lane_and_asks_for_unsaved_changes() {
    for (mode, apply) in [("held-prepare", true), ("format-on-save-slow", true), ("held-prepare", false)] {
        let settings = if mode == "format-on-save-slow" { json!({"editor.formatOnSave": true}) } else { json!({}) };
        let (e, a, fc) = lsp_delete_env(settings);
        std::fs::write(&a, "fn a() {}\n").unwrap();
        if mode == "format-on-save-slow" {
            let mut f: Value = serde_json::from_str(&std::fs::read_to_string(&fc).unwrap()).unwrap();
            f["responses"] = json!({ "textDocument/formatting": { "delay_ms": 3000, "result": [] } });
            std::fs::write(&fc, f.to_string()).unwrap();
        }
        let d1 = e.root.join("d1.json");
        let hold = if mode == "held-prepare" { "cmd workbench.test.holdSaves\n" } else { "" };
        let resume = if mode == "held-prepare" { "cmd workbench.test.resumeSaves\n" } else { "" };
        let answer = if apply { "advance 1000\nkey left\nkey enter\n" } else { "advance 1000\nkey enter\n" };
        let s = format!(
            "settle\nwait-for 30000 /active/loaded == true\nwait-for 10000 /lsp/servers/0/status == \"Ready\"\nkey ctrl+home\ntype WORK_\n{hold}key ctrl+s\ncmd editor.action.showHover\nsettle\nwait-for 10000 /modal/message != null\ndump-state {}\n{answer}settle\nwait 500\nsettle\n{resume}settle\nwait 3500\nsettle\nDUMP\ncrash\n",
            d1.display()
        );
        let (err, d) = run_with(&e, &s, &[e.ws.to_str().unwrap(), a.to_str().unwrap()], &[("FERRUM_FAKE_LSP", fc.to_str().unwrap())]);
        let asked = modals(&rd(&d1));
        assert!(asked.iter().any(|m| m.contains("deletes 1 file with unsaved changes")), "{mode}: asked first: {asked:?} ({err})");
        let x = doc(&d, "a.rs").unwrap_or_else(|| panic!("{mode}: the editor stays: {d}"));
        assert!(x["text"].as_str().is_some_and(|t| t.contains("WORK_")), "{mode}: the editor keeps the unsaved text: {x}");
        if apply {
            assert!(!a.exists(), "{mode}: the file is deleted and the pending save did not create it again: {:?} {:?} {x} {err}", std::fs::read_to_string(&a), toasts(&d));
            assert_eq!(x["deleted"], json!(true), "{mode}: marked deleted: {x}");
            assert_eq!(x["dirty"], json!(true), "{mode}: still unsaved: {x}");
        } else {
            assert!(a.exists(), "{mode}: Cancel deletes nothing");
        }
    }
}

/// Crash recovery is on by default (no setting): unsaved work comes back after a crash, and
/// the first time it does a single note (a notification, no dialog) says what happened and
/// how to turn it off — never again after that.
#[test]
fn recovery_is_on_by_default_and_the_first_recovery_is_explained_once() {
    let e = env(json!({}));
    let a = e.ws.join("a.txt");
    std::fs::write(&a, "base\n").unwrap();
    let args = [e.ws.to_str().unwrap(), a.to_str().unwrap()];
    let note = |d: &Value| toasts(d).iter().filter(|t| t.contains("Ferrum keeps a recovery journal of unsaved changes")).count();
    let (_, d0) = run_with(&e, "settle\nwait-for 10000 /active/loaded == true\ntype WORK_\ncmd workbench.test.journalFlush\nDUMP\ncrash\n", &args, &[]);
    assert_eq!(note(&d0), 0, "nothing to say before a recovery");
    let recover = "settle\nwait-for 10000 /journal/scanDone == true\nsettle\nwait 800\nsettle\nDUMP\ncrash\n";
    let (_, d1) = run_with(&e, recover, &args, &[]);
    assert_eq!(doc(&d1, "a.txt").and_then(|v| v["text"].as_str()), Some("WORK_base\n"), "restored by default: {:?}", toasts(&d1));
    assert_eq!(note(&d1), 1, "the first recovery is explained: {:?}", toasts(&d1));
    assert!(modals(&d1).is_empty(), "no dialog: {:?}", modals(&d1));
    let (_, d2) = run_with(&e, recover, &args, &[]);
    assert_eq!(doc(&d2, "a.txt").and_then(|v| v["text"].as_str()), Some("WORK_base\n"));
    assert_eq!(note(&d2), 0, "explained once: {:?}", toasts(&d2));
}
