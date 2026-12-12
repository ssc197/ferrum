//! The op log seen from the app: edits are attributed to who made them (typing = human,
//! an LSP rename = `tool:lsp.rename` with ONE group across files, Replace All =
//! `tool:search`), undo removes attributions, a group can be reverted across documents
//! (unrelated typing kept; typing inside it = conflict, nothing changed), and the undo
//! tree's branches are reachable from the palette. Scripted headless mode + the fake LSP.

mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
    fake_cfg: PathBuf,
}

const FAKE: &str = env!("CARGO_BIN_EXE_ferrum-fake-lsp");
const READY: &str = "wait-for 10000 /lsp/servers/0/status == \"Ready\"";

fn p(path: &Path) -> String {
    let s = path.to_string_lossy().into_owned();
    if cfg!(windows) { s.replace('/', "\\") } else { s }
}

fn uri(path: &Path) -> String {
    if cfg!(windows) { ferrum_lsp::uri::path_to_uri(path).unwrap().as_str().to_string() } else { format!("file://{}", path.to_string_lossy()) }
}

fn env(responses: impl FnOnce(&Path) -> Value) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).expect("tempdir");
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    let docs = root.join("docs");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&docs).unwrap();
    let fake = json!({ "doc_dir": p(&docs), "log": p(&root.join("fake.jsonl")), "responses": responses(&ws) });
    let fake_cfg = root.join("fake.json");
    std::fs::write(&fake_cfg, fake.to_string()).unwrap();
    let s = json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } });
    std::fs::write(cfg.join("settings.json"), s.to_string()).unwrap();
    let store = cfg.join("workspace-trust.json");
    ferrum::trust::record_to(&store, &ws, true).unwrap();
    Env { _dir: dir, root, ws, cfg, fake_cfg }
}

fn deliberate(script: &str) -> String {
    let mut out = String::new();
    for line in script.lines() {
        if line.starts_with("key ") {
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
        .env("FERRUM_LOG", "warn")
        .env("FERRUM_FAKE_LSP", &e.fake_cfg)
        );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let v = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), stderr, v)
}

fn doc<'a>(st: &'a Value, name: &str) -> &'a Value {
    st["docs"].as_array().and_then(|a| a.iter().find(|d| d["title"] == name)).unwrap_or_else(|| panic!("no doc {name}: {st}"))
}

/// The groups of `author` in a document's op log.
fn groups_of(st: &Value, name: &str, author: &str) -> Vec<String> {
    doc(st, name)["oplog"]["groups"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|g| g["author"] == author)
        .map(|g| g["group"].as_str().unwrap().to_string())
        .collect()
}

/// (text, author) of the active document's attribution runs.
fn runs(st: &Value) -> Vec<(String, String)> {
    st["active"]["attribution"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["text"].as_str().unwrap().to_string(), r["author"].as_str().unwrap().to_string()))
        .collect()
}

fn rename_env() -> (Env, PathBuf, PathBuf) {
    let mut paths = (PathBuf::new(), PathBuf::new());
    let e = env(|ws| {
        let a = ws.join("a.rs");
        let b = ws.join("b.rs");
        paths = (a.clone(), b.clone());
        json!({
            "textDocument/prepareRename": { "result": { "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6}}, "placeholder": "foo" } },
            "textDocument/rename": { "result": { "changes": {
                uri(&a): [ { "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6}}, "newText": "bar" },
                           { "range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 3}}, "newText": "bar" } ],
                uri(&b): [ { "range": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 7}}, "newText": "bar" } ]
            } } }
        })
    });
    std::fs::write(&paths.0, "fn foo() {}\nfoo();\n").unwrap();
    std::fs::write(&paths.1, "use foo;\n").unwrap();
    (e, paths.0, paths.1)
}

const RENAME: &str = "key ctrl+right\nkey f2\nwait-for 3000 /lsp/rename/text == \"foo\"\ntype bar\nkey enter\n\
     wait-for 3000 /tabs/1/dirty == true\nassert-text fn bar() {}\\nbar();";

#[test]
fn rename_is_one_tool_group_across_files_typing_is_human_and_undo_removes_it() {
    let (e, a, _b) = rename_env();
    let script = format!("settle\n{READY}\n{RENAME}\ndump-state {}\nkey ctrl+end\ntype x\ndump-state {}\nkey ctrl+z\nkey ctrl+z",
        e.root.join("renamed.json").display(), e.root.join("typed.json").display());
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}");
    let renamed: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("renamed.json")).unwrap()).unwrap();
    let ga = groups_of(&renamed, "a.rs", "tool:lsp.rename");
    let gb = groups_of(&renamed, "b.rs", "tool:lsp.rename");
    assert_eq!(ga.len(), 1, "{ga:?}");
    assert_eq!(ga, gb, "one group across both files");
    let r = runs(&renamed);
    assert!(r.contains(&("bar".into(), "tool:lsp.rename".into())), "{r:?}");
    assert_eq!(r.iter().filter(|(_, a)| a == "tool:lsp.rename").count(), 2, "both renamed ranges in a.rs: {r:?}");
    assert!(r.iter().all(|(_, a)| a == "base" || a == "tool:lsp.rename"), "{r:?}");
    let typed: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("typed.json")).unwrap()).unwrap();
    assert_eq!(runs(&typed).last().unwrap(), &("x".to_string(), "human".to_string()));
    // after undoing the typing and the rename: nothing attributed to the rename is left
    assert_eq!(st["active"]["text"], "fn foo() {}\nfoo();\n");
    assert!(runs(&st).iter().all(|(_, a)| a == "base"), "{:?}", runs(&st));
    let stats = &doc(&st, "a.rs")["oplog"];
    assert!(stats["runs"].as_u64().unwrap() >= 5, "{stats}");
    assert_eq!(stats["pending"], 0, "committed once the job finished");
}

#[test]
fn revert_group_restores_both_files_and_keeps_unrelated_typing() {
    let (e, a, _b) = rename_env();
    let script = format!(
        "settle\n{READY}\n{RENAME}\nkey ctrl+end\ntype // done\n\
         cmd workbench.test.revertGroup {{\"author\": \"tool:lsp.rename\"}}\n\
         assert-state /history/lastRevert/ok true\nassert-state /history/lastRevert/docs 2\n\
         assert-text fn foo() {{}}\\nfoo();\\n// done"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{}", st["history"]);
    assert_eq!(doc(&st, "b.rs")["text"], "use foo;\n");
    // the revert is one undoable step
    let script = format!(
        "settle\n{READY}\n{RENAME}\ncmd workbench.test.revertGroup {{\"author\": \"tool:lsp.rename\"}}\n\
         assert-text fn foo() {{}}\\nfoo();\nkey ctrl+z\nassert-text fn bar() {{}}\\nbar();"
    );
    let (code, err, _) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn revert_group_with_typing_inside_reports_a_conflict_and_changes_nothing() {
    let (e, a, _b) = rename_env();
    // caret after "fn b" (inside the renamed "bar"), type there
    let script = format!(
        "settle\n{READY}\n{RENAME}\nkey ctrl+home\nkey right\nkey right\nkey right\nkey right\ntype Q\n\
         assert-text fn bQar() {{}}\\nbar();\n\
         cmd workbench.test.revertGroup {{\"author\": \"tool:lsp.rename\"}}\n\
         assert-state /history/lastRevert/ok false\nassert-text fn bQar() {{}}\\nbar();"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{}", st["history"]);
    let c = st["history"]["lastRevert"]["conflicts"].as_array().unwrap();
    assert!(!c.is_empty());
    assert_eq!(c[0]["doc"], "a.rs");
    assert_eq!(c[0]["author"], "human");
    assert_eq!(doc(&st, "b.rs")["text"], "use bar;\n", "the other file is untouched too");
}

#[test]
fn replace_all_is_attributed_to_search() {
    let e = env(|_| json!({}));
    let f = e.ws.join("notes.txt");
    std::fs::write(&f, "foo one\nfoo two\n").unwrap();
    let script = "settle\nkey ctrl+shift+h\ntype foo\nwait-state /sidebarViews/1/state/results 2\nkey tab\ntype bar\n\
         cmd search.action.replaceAllNoConfirm\nwait-for 5000 /tabs/0/dirty == true\nassert-text bar one\\nbar two";
    let (code, err, st) = run(&e, script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    let r = runs(&st);
    assert_eq!(r.iter().filter(|(t, a)| t == "bar" && a == "tool:search").count(), 2, "{r:?}");
    assert_eq!(groups_of(&st, "notes.txt", "tool:search").len(), 1, "one Replace All = one group");
}

#[test]
fn undo_show_branches_switches_and_inspect_logs_attribution() {
    let e = env(|_| json!({}));
    let f = e.ws.join("t.txt");
    std::fs::write(&f, "").unwrap();
    let script = "settle\ntype alpha\nkey ctrl+z\ntype beta\nkey ctrl+z\nassert-text \n\
         cmd undo.showBranches\nassert-state /quickInput/items/0 \"+alpha\"\nassert-state /quickInput/items/1 \"+beta\"\n\
         key enter\nassert-text alpha\n\
         key ctrl+z\nkey ctrl+y\nassert-text alpha\n\
         cmd undo.showBranches\nassert-state /quickInput/items/1 \"+beta\"\nkey down\nkey enter\nassert-text beta\n\
         key ctrl+home\ncmd editor.action.inspectEditAttribution";
    let (code, err, st) = run(&e, script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["quickInput"]);
    let tail = st["history"]["outputTail"].as_array().unwrap();
    let line = tail.last().unwrap().as_str().unwrap();
    assert!(line.contains("Edit attribution: t.txt:0: human"), "{line}");
}
