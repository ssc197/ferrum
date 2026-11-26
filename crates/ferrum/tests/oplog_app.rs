//! The op log under tool edits, end to end (scripted headless mode + the fake LSP):
//! server / tool edits are logged as the minimal edits they amount to (a formatter that
//! answers with a WHOLE-DOCUMENT replacement costs what it changed, keeps every untouched
//! char's attribution, and earlier groups stay revertable); a cross-file revert is one
//! group, validated before anything is applied or published; workspace-edit jobs hold no
//! op-log hold while they wait; nothing accumulates for an absent journal consumer; the
//! script runner aborts a hanging step.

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

fn env(settings: Value, responses: impl FnOnce(&Path) -> Value) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).expect("tempdir");
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    let docs = root.join("docs");
    for d in [&ws, &cfg, &docs] {
        std::fs::create_dir_all(d).unwrap();
    }
    let r = responses(&ws);
    let fake = json!({ "doc_dir": p(&docs), "log": p(&root.join("fake.jsonl")), "responses": r["responses"], "on": r["on"] });
    let fake_cfg = root.join("fake.json");
    std::fs::write(&fake_cfg, fake.to_string()).unwrap();
    let mut s = json!({ "ferrum.lsp.servers": { "rust": { "command": FAKE, "args": [] } } });
    for (k, v) in settings.as_object().cloned().unwrap_or_default() {
        s[k] = v;
    }
    std::fs::write(cfg.join("settings.json"), s.to_string()).unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, true).unwrap();
    Env { _dir: dir, root, ws, cfg, docs, fake_cfg }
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

fn run_env(e: &Env, script: &str, args: &[&str], extra_env: &[(&str, &str)]) -> (i32, String, Value) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::SeqCst);
    let state = e.root.join(format!("state-{n}.json"));
    let script_path = e.root.join(format!("script-{n}.txt"));
    std::fs::write(&script_path, format!("{}\ndump-state {}\n", deliberate(script), state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render")
        .arg("--script")
        .arg(&script_path)
        .args(args)
        .env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", std::path::Path::new(&e.cfg).join("state"))
        .env("FERRUM_LOG", "warn")
        .env("FERRUM_FAKE_LSP", &e.fake_cfg);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = common::output(&mut cmd);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let v = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), stderr, v)
}

fn run(e: &Env, script: &str, args: &[&str]) -> (i32, String, Value) {
    run_env(e, script, args, &[])
}

fn load(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap_or_else(|_| panic!("no dump {}", path.display()))).unwrap()
}

fn doc<'a>(st: &'a Value, name: &str) -> &'a Value {
    st["docs"].as_array().and_then(|a| a.iter().find(|d| d["title"] == name)).unwrap_or_else(|| panic!("no doc {name}: {}", st["docs"]))
}

fn groups_of(st: &Value, name: &str, author: &str) -> Vec<String> {
    doc(st, name)["oplog"]["groups"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|g| g["author"] == author)
        .map(|g| g["group"].as_str().unwrap().to_string())
        .collect()
}

fn n(v: &Value) -> u64 {
    v.as_u64().unwrap_or_else(|| panic!("not a number: {v}"))
}

/// Log (text + heap) and undo bytes of a document's op log.
fn cost(st: &Value, name: &str) -> (u64, u64) {
    let o = &doc(st, name)["oplog"];
    (n(&o["textBytes"]) + n(&o["heapBytes"]), n(&o["historyBytes"]))
}

/// Messages the fake server received.
fn received(e: &Env) -> Vec<Value> {
    std::fs::read_to_string(e.root.join("fake.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn line_of(i: usize) -> String {
    if i == 2 { "    let TOKEN = compute_value(2, \"text\");\n".to_string() } else { format!("    let value_{i:04} = compute_value({i}, \"text\");\n") }
}

/// A formatter answering every format-on-save with ONE whole-document edit
/// that changes only the lines the user just touched. 20 save cycles on a 5000-line file:
/// the op log and undo history grow by what changed (not by the file), every char the
/// human typed and the formatter did not change is still the human's, the base text and
/// an earlier rename keep theirs, the result is byte-identical to the server's own
/// output, the server's copy stays exact, and the earlier rename can still be reverted.
#[test]
fn whole_document_format_on_save_is_logged_as_minimal_edits() {
    let mut file = PathBuf::new();
    let e = env(json!({ "editor.formatOnSave": true }), |ws| {
        file = ws.join("big.rs");
        json!({ "responses": {
            "textDocument/formatting": { "whole_document": { "replace": [["  =", " ="]] } },
            "textDocument/prepareRename": { "result": { "range": {"start": {"line": 2, "character": 8}, "end": {"line": 2, "character": 13}}, "placeholder": "TOKEN" } },
            "textDocument/rename": { "result": { "changes": { uri(&ws.join("big.rs")): [
                { "range": {"start": {"line": 2, "character": 8}, "end": {"line": 2, "character": 13}}, "newText": "renamed" } ] } } }
        } })
    });
    let original: String = (0..5000).map(line_of).collect();
    std::fs::write(&file, &original).unwrap();
    let cycles = 20usize;
    let lines: Vec<usize> = (0..cycles).map(|i| 1000 + 150 * i).collect();
    let mut script = format!(
        "settle\n{READY}\nkey ctrl+right\nkey f2\nwait-for 3000 /lsp/rename/text == \"TOKEN\"\ntype renamed\nkey enter\n\
         wait-for 3000 /tabs/0/dirty == true\nkey ctrl+s\nwait-for 5000 /active/dirty == false\nsettle\ndump-state {}\n",
        e.root.join("start.json").display()
    );
    for (i, l) in lines.iter().enumerate() {
        // `;x_N  = 1`: the formatter turns the double space into one.
        script.push_str(&format!(
            "key ctrl+g\ntype {}\nkey enter\nkey end\ntype ;x_{i}  = 1\nkey ctrl+s\nwait-for 5000 /active/dirty == false\nwait-for 5000 /lsp/pendingSaves == 0\n",
            l + 1
        ));
    }
    script.push_str(&format!(
        "settle\ndump-state {}\ncmd workbench.test.revertGroup {{\"author\": \"tool:lsp.rename\"}}\nassert-state /history/lastRevert/ok true\n\
         key ctrl+s\nwait-for 5000 /active/dirty == false\nsettle\nwait-for 5000 /lsp/pendingRequests == 0",
        e.root.join("formatted.json").display()
    ));
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&file)]);
    assert_eq!(code, 0, "{err}\n{}", st["history"]);
    let start = load(&e.root.join("start.json"));
    let formatted = load(&e.root.join("formatted.json"));

    // Byte-identical to applying the server's whole-document edits: the expected file.
    let mut expect_lines: Vec<String> = (0..5000).map(line_of).collect();
    expect_lines[2] = expect_lines[2].replace("TOKEN", "renamed");
    let mut typed = 0u64;
    for (i, l) in lines.iter().enumerate() {
        let add = format!(";x_{i} = 1");
        typed += add.len() as u64;
        expect_lines[*l] = expect_lines[*l].replace('\n', &format!("{add}\n"));
    }
    // (checked after the revert below; the server's copy must match the buffer too)

    // Cost: what changed, not the file (logged as the server sent it, the same run
    // measured +996 KB log and +498 KB undo history PER SAVE, 0 human chars left, and the
    // rename revert conflicted; minimal: a few hundred bytes per save).
    let (log0, undo0) = cost(&start, "big.rs");
    let (log1, undo1) = cost(&formatted, "big.rs");
    let per_save_log = (log1.saturating_sub(log0)) / cycles as u64;
    let per_save_undo = (undo1.saturating_sub(undo0)) / cycles as u64;
    eprintln!(
        "format-on-save x{cycles} on {} bytes: log +{} B/save, undo +{} B/save, authorBytes {}",
        original.len(),
        per_save_log,
        per_save_undo,
        formatted["active"]["authorBytes"]
    );
    assert!(per_save_log < 8192, "log grew {per_save_log} B per save");
    assert!(per_save_undo < 8192, "undo history grew {per_save_undo} B per save");

    // Attribution: every typed char but the 20 spaces the formatter removed is human;
    // the base text is untouched except the renamed token; the rename kept its 7 chars.
    let ab = &formatted["active"]["authorBytes"];
    assert_eq!(n(&ab["human"]), typed, "{ab}");
    assert_eq!(n(&ab["base"]), (original.len() - "TOKEN".len()) as u64, "{ab}");
    assert_eq!(n(&ab["tool:lsp.rename"]), "renamed".len() as u64, "{ab}");
    assert!(ab.get("tool:lsp.format").is_none(), "the formatter only deleted: {ab}");
    assert!(!groups_of(&formatted, "big.rs", "tool:lsp.format").is_empty());

    // The earlier rename was reverted after all that (asserted in the script) and the
    // final file is the expected text with TOKEN back.
    expect_lines[2] = line_of(2);
    let expect: String = expect_lines.concat();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), expect);
    assert_eq!(std::fs::read_to_string(e.docs.join("big.rs")).unwrap(), expect, "the server's copy diverged");
    assert!(received(&e).iter().all(|m| m.get("fake_error").is_none()));
    // Nothing is retained for an absent journal consumer; no hold is open between events.
    assert_eq!(doc(&st, "big.rs")["oplog"]["retainedBytes"], 0);
    assert_eq!(st["history"]["openHolds"], 0);
}

/// The other extreme: a formatter that really changes every line (reindents
/// the whole file, again as one whole-document edit). Bounded cost, exact text, one undo
/// step, the human's chars stay the human's (only indentation is inserted), the cursor
/// stays on the same text, and the server's copy stays exact.
#[test]
fn whole_document_reindent_is_exact_bounded_and_keeps_the_cursor() {
    let mut file = PathBuf::new();
    let e = env(json!({}), |ws| {
        file = ws.join("re.rs");
        json!({ "responses": { "textDocument/formatting": { "whole_document": { "reindent": "  " } } } })
    });
    let original: String = (0..5000).map(|i| format!("item({i}, \"x\");\n")).collect();
    std::fs::write(&file, &original).unwrap();
    // Caret on line 3001, after "item(30" (col 8); type "Q" there (human), then format.
    // The final completion round trip proves the server processed every didChange before
    // the editor exits (its copy is read afterwards; under load it lags behind).
    let script = format!(
        "settle\n{READY}\nkey ctrl+g\ntype 3001:8\nkey enter\ntype Q\ndump-state {}\n\
         wait-for 120000 /lsp/activeTracked == true\nwait-for 120000 /lsp/pendingRequests == 0\ncmd editor.action.formatDocument\n\
         wait-for 120000 /lsp/pendingRequests == 0\nsettle\nassert-state /active/cursors/0 {{\"line\": 3001, \"col\": 11}}\n\
         dump-state {}\nkey ctrl+z\nassert-state /active/cursors/0/line 3001\nsettle\ndump-state {}\nkey ctrl+y\nkey ctrl+s\n\
         wait-for 120000 /active/dirty == false\nsettle\n\
         cmd editor.action.triggerSuggest\nwait-for 60000 /lsp/pendingRequests == 0\nkey escape",
        e.root.join("before.json").display(),
        e.root.join("after.json").display(),
        e.root.join("undone.json").display()
    );
    let t0 = std::time::Instant::now();
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&file)]);
    assert_eq!(code, 0, "{err}");
    eprintln!("reindent run took {:?}", t0.elapsed());
    let before = load(&e.root.join("before.json"));
    let after = load(&e.root.join("after.json"));
    let undone = load(&e.root.join("undone.json"));
    let typed: String = original.replacen("item(3000, ", "item(30Q00, ", 1);
    let expect: String = typed.lines().map(|l| format!("  {l}\n")).collect();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), expect, "reindented text");
    assert_eq!(std::fs::read_to_string(e.docs.join("re.rs")).unwrap(), expect, "the server's copy diverged");
    // One undo step took the whole format back.
    assert_eq!(n(&undone["active"]["authorBytes"]["base"]), original.len() as u64);
    assert_eq!(undone["active"]["cursors"][0]["line"], 3001);
    // Human and base chars kept their attribution; the formatter owns only indentation.
    let ab = &after["active"]["authorBytes"];
    assert_eq!(n(&ab["human"]), 1, "{ab}");
    assert_eq!(n(&ab["base"]), original.len() as u64, "{ab}");
    assert_eq!(n(&ab["tool:lsp.format"]), 2 * 5000, "{ab}");
    // Bounded: per-line inserts of the indentation, no copy of the file's text.
    let (l0, u0) = cost(&before, "re.rs");
    let (l1, u1) = cost(&after, "re.rs");
    eprintln!("reindent of 5000 lines ({} bytes): log +{} B, undo +{} B", original.len(), l1 - l0, u1.saturating_sub(u0));
    assert!(l1 - l0 < 2 * 1024 * 1024, "log grew {} B", l1 - l0);
    assert!(received(&e).iter().all(|m| m.get("fake_error").is_none()));
    assert_eq!(st["history"]["openHolds"], 0);
}

/// Mirror check: whole-document formatter replies (reindent / trim / replace,
/// one per call) interleaved with typing, undo / redo and saves keep the server's copy
/// byte-identical to the buffer, and the minimal edits produce exactly the server's text.
#[test]
fn whole_document_formatting_keeps_the_server_mirror_exact() {
    let mut file = PathBuf::new();
    let e = env(json!({ "editor.formatOnSave": true, "files.trimTrailingWhitespace": true, "files.insertFinalNewline": true }), |ws| {
        file = ws.join("m.rs");
        json!({ "responses": { "textDocument/formatting": [
            { "whole_document": { "reindent": "    " } },
            { "whole_document": { "replace": [["é", "e"], ["(", "( "]] } },
            { "whole_document": { "trim": true, "replace": [["( ", "("]] } },
            { "whole_document": { "replace": [["\n\n", "\n"]] } }
        ] } })
    });
    std::fs::write(&file, "fn main() {\nlet é = 1;   \n\n\nlet b = (é, 😀);\n}\n// tail ü").unwrap();
    let fmt = "wait-for 5000 /lsp/activeTracked == true\nwait-for 5000 /lsp/pendingRequests == 0\ncmd editor.action.formatDocument\nwait-for 5000 /lsp/pendingRequests == 0";
    let script = format!(
        "settle\n{READY}\n{fmt}\nkey ctrl+end\ntype  x(y)\n{fmt}\nkey ctrl+z\nkey ctrl+y\nkey ctrl+home\ntype //é\n{fmt}\nkey ctrl+s\n\
         wait-for 5000 /active/dirty == false\nkey ctrl+z\n{fmt}\nsettle\nwait-for 5000 /lsp/pendingRequests == 0"
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&file)]);
    assert_eq!(code, 0, "{err}");
    let msgs = received(&e);
    assert!(msgs.iter().all(|m| m.get("fake_error").is_none()), "{msgs:?}");
    let text = st["active"]["text"].as_str().unwrap();
    assert_eq!(std::fs::read_to_string(e.docs.join("m.rs")).unwrap(), text, "the server's copy diverged");
    assert!(msgs.iter().filter(|m| m["method"] == "textDocument/formatting").count() >= 4);
}

fn rename_env() -> (Env, PathBuf, PathBuf) {
    let mut paths = (PathBuf::new(), PathBuf::new());
    let e = env(json!({}), |ws| {
        let a = ws.join("a.rs");
        let b = ws.join("b.rs");
        paths = (a.clone(), b.clone());
        json!({ "responses": {
            "textDocument/prepareRename": { "result": { "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6}}, "placeholder": "foo" } },
            "textDocument/rename": { "result": { "changes": {
                uri(&a): [ { "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6}}, "newText": "bar" },
                           { "range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 3}}, "newText": "bar" } ],
                uri(&b): [ { "range": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 7}}, "newText": "bar" } ]
            } } }
        } })
    });
    std::fs::write(&paths.0, "fn foo() {}\nfoo();\n").unwrap();
    std::fs::write(&paths.1, "use foo;\n").unwrap();
    (e, paths.0, paths.1)
}

const RENAME: &str = "key ctrl+right\nkey f2\nwait-for 3000 /lsp/rename/text == \"foo\"\ntype bar\nkey enter\n\
     wait-for 3000 /tabs/1/dirty == true\nassert-text fn bar() {}\\nbar();";

/// The cross-file revert is ONE group across its documents (so it can be
/// reverted again as one) and one undo step per document.
#[test]
fn cross_file_revert_is_one_group_and_can_itself_be_reverted() {
    let (e, a, _b) = rename_env();
    let script = format!(
        "settle\n{READY}\n{RENAME}\ncmd workbench.test.revertGroup {{\"author\": \"tool:lsp.rename\"}}\n\
         assert-state /history/lastRevert/docs 2\nassert-text fn foo() {{}}\\nfoo();\ndump-state {}\n\
         cmd workbench.test.revertGroup {{\"author\": \"human\"}}\nassert-state /history/lastRevert/ok true\n\
         assert-state /history/lastRevert/docs 2\nassert-text fn bar() {{}}\\nbar();",
        e.root.join("reverted.json").display()
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{}", st["history"]);
    let rv = load(&e.root.join("reverted.json"));
    let (ga, gb) = (groups_of(&rv, "a.rs", "human"), groups_of(&rv, "b.rs", "human"));
    assert_eq!(ga.len(), 1, "{ga:?}");
    assert_eq!(ga, gb, "one revert group across both documents");
    assert_eq!(doc(&st, "b.rs")["text"], "use bar;\n");
    assert_eq!(doc(&st, "a.rs")["undo"], n(&doc(&rv, "a.rs")["undo"]) + 1, "one undo step per document");
}

/// A conflicting cross-file revert is decided before anything is applied:
/// no document (not even the non-conflicting one) changes version, gets a `Changed` /
/// didChange, or an autosave.
#[test]
fn conflicting_cross_file_revert_publishes_nothing() {
    let (e, a, _b) = rename_env();
    let script = format!(
        "settle\n{READY}\n{RENAME}\nkey ctrl+home\nkey right\nkey right\nkey right\nkey right\ntype Q\nsettle\n\
         wait-for 5000 /lsp/pendingRequests == 0\ndump-state {}\ncmd workbench.test.revertGroup {{\"author\": \"tool:lsp.rename\"}}\n\
         assert-state /history/lastRevert/ok false\nassert-text fn bQar() {{}}\\nbar();\nsettle",
        e.root.join("before.json").display()
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&a)]);
    assert_eq!(code, 0, "{err}\n{}", st["history"]);
    let before = load(&e.root.join("before.json"));
    for name in ["a.rs", "b.rs"] {
        assert_eq!(doc(&st, name)["version"], doc(&before, name)["version"], "{name} changed version");
    }
    assert_eq!(st["docEvents"], before["docEvents"], "events were published");
    assert_eq!(st["lsp"]["docs"], before["lsp"]["docs"], "the server heard of it");
    assert_eq!(doc(&st, "b.rs")["text"], "use bar;\n");
}

/// A revert whose result is the text observers already have (the group
/// replaced a char with the same char) records its ops but sends no delete + re-insert:
/// the server's version stays, its synced buffer version follows.
#[test]
fn revert_without_visible_change_sends_no_did_change() {
    let e = env(json!({}), |_| json!({ "responses": {} }));
    let f = e.ws.join("s.rs");
    std::fs::write(&f, "fn same() {}\n").unwrap();
    let script = format!(
        "settle\n{READY}\nwait-for 5000 /lsp/activeTracked == true\nkey shift+right\ntype f\nsettle\nwait-for 5000 /lsp/pendingRequests == 0\n\
         dump-state {}\ncmd workbench.test.revertGroup {{\"author\": \"human\"}}\nassert-state /history/lastRevert/ok true\n\
         assert-text fn same() {{}}\nsettle\ndump-state {}\ntype Z\nsettle",
        e.root.join("before.json").display(),
        e.root.join("after.json").display()
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}\n{}", st["history"]);
    let before = load(&e.root.join("before.json"));
    let after = load(&e.root.join("after.json"));
    let (b, a) = (&before["lsp"]["docs"][0], &after["lsp"]["docs"][0]);
    assert_eq!(a["version"], b["version"], "a didChange was sent for an invisible change");
    assert_eq!(a["synced"], doc(&after, "s.rs")["version"], "the mirror follows the buffer version");
    assert!(n(&doc(&after, "s.rs")["oplog"]["runs"]) > n(&doc(&before, "s.rs")["oplog"]["runs"]), "the revert's ops are recorded");
    // The next real change reaches the server intact.
    let text = st["active"]["text"].as_str().unwrap();
    assert_eq!(std::fs::read_to_string(e.docs.join("s.rs")).unwrap(), text);
}

/// A workspace edit whose tail waits (here: a text edit for a FIFO, which
/// never opens, until the 10 s load deadline) holds NO op-log hold meanwhile: the head's
/// ops and the user's typing in the same document are committed (journal-ready) while
/// the job is still running, and the job ends on its deadline without any wake.
#[cfg(unix)]
#[test]
fn edit_job_waiting_on_a_load_holds_nothing_back() {
    let mut paths = (PathBuf::new(), PathBuf::new());
    let e = env(json!({}), |ws| {
        let a = ws.join("a.rs");
        let fifo = ws.join("pipe.rs");
        paths = (a.clone(), fifo.clone());
        let edit = json!({ "documentChanges": [
            { "textDocument": { "uri": uri(&a), "version": null }, "edits": [ { "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "HEAD " } ] },
            { "kind": "create", "uri": uri(&ws.join("new.txt")) },
            { "textDocument": { "uri": uri(&fifo), "version": null }, "edits": [ { "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "x" } ] }
        ] });
        json!({ "responses": {}, "on": { "textDocument/hover": [ { "send": { "jsonrpc": "2.0", "id": "auto", "method": "workspace/applyEdit", "params": { "label": "tail", "edit": edit } } } ] } })
    });
    std::fs::write(&paths.0, "fn a() {}\n").unwrap();
    assert!(Command::new("mkfifo").arg(&paths.1).status().unwrap().success());
    let script = format!(
        "settle\n{READY}\nwait-for 5000 /lsp/activeTracked == true\ncmd editor.action.showHover\n\
         wait-for 5000 /tabs/0/dirty == true\nassert-state /lsp/editJobs 1\nkey ctrl+end\ntype ab\nkey left\ntype c\ndump-state {}\n\
         wait-for 20000 /lsp/editJobs == 0\nsettle",
        e.root.join("mid.json").display()
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&paths.0)]);
    assert_eq!(code, 0, "{err}");
    let mid = load(&e.root.join("mid.json"));
    assert_eq!(mid["lsp"]["editJobs"], 1, "the job was still waiting");
    assert_eq!(mid["history"]["openHolds"], 0, "no hold while the job waits");
    let o = &doc(&mid, "a.rs")["oplog"];
    // HEAD run + the sealed "ab" run (the "c" run is still growing).
    assert!(n(&o["committed"]) >= 2, "head and typed ops are committed while the job waits: {o}");
    assert_eq!(n(&o["pending"]), 1, "only the growing run: {o}");
    // The job ended at its load deadline; the head stays (typed since: kept, reported).
    assert_eq!(st["history"]["openHolds"], 0);
    assert_eq!(st["active"]["text"], "HEAD fn a() {}\nacb");
    assert!(st["notifications"].to_string().contains("only partly applied"), "{}", st["notifications"]);
    assert_eq!(doc(&st, "a.rs")["oplog"]["retainedBytes"], 0);
}

/// Reload: an external change of a clean document is applied as the lines that
/// changed; the user's earlier (saved) text keeps its attribution.
#[test]
fn reload_after_an_external_change_keeps_attribution() {
    let e = env(json!({}), |_| json!({ "responses": {} }));
    let f = e.ws.join("ext.txt");
    std::fs::write(&f, "line one\nline two\nline three\n").unwrap();
    let script = format!(
        "settle\nkey ctrl+end\ntype mine\nkey ctrl+s\nwait-for 5000 /active/dirty == false\nwait 300\n\
         write-file {} line one CHANGED\\nline two\\nline three\\nmine\n\
         wait-for 5000 /active/text == \"line one CHANGED\\nline two\\nline three\\nmine\"\nsettle",
        p(&f)
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    let ab = &st["active"]["authorBytes"];
    assert_eq!(n(&ab["human"]), 4, "{ab}");
    assert_eq!(n(&ab["tool:reload"]), " CHANGED".len() as u64, "{ab}");
    assert_eq!(st["active"]["dirty"], false);
}

/// Committed text is retained for the journal (the app's consumer) only until it has been
/// journaled: over a long session with evictions (a tiny undo budget), once the journal
/// has flushed, nothing is retained.
#[test]
fn nothing_is_retained_once_journaled() {
    let e = env(json!({}), |_| json!({ "responses": {} }));
    let f = e.ws.join("long.txt");
    std::fs::write(&f, "start\n").unwrap();
    let mut script = String::from("settle\ncmd workbench.test.setUndoBudget {\"bytes\": 2048}\n");
    for i in 0..40 {
        script.push_str(&format!("bench-type 50\nkey ctrl+z\nkey ctrl+z\ntype branch {i}\nkey enter\nkey ctrl+a\ntype r{i}\nkey ctrl+z\n"));
        if i % 10 == 9 {
            script.push_str("cmd workbench.test.journalFlush\n");
        }
    }
    script.push_str("cmd workbench.test.journalFlush\nkey ctrl+z\nkey ctrl+y\ncmd workbench.test.journalFlush\nsettle");
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    let o = &doc(&st, "long.txt")["oplog"];
    assert!(n(&o["evictedRuns"]) > 0, "the budget evicted something: {o}");
    assert_eq!(o["retainedRuns"], 0, "{o}");
    assert_eq!(o["retainedBytes"], 0, "{o}");
}

/// Hang diagnostics: a step running past `FERRUM_SCRIPT_STEP_TIMEOUT` aborts the run with a
/// non-zero exit and prints the step, the log tail and the threads; `FERRUM_SCRIPT_TRACE=1`
/// logs every step's start.
#[test]
fn script_watchdog_aborts_a_hanging_step_with_a_report() {
    let e = env(json!({}), |_| json!({ "responses": {} }));
    let f = e.ws.join("w.txt");
    std::fs::write(&f, "w\n").unwrap();
    let t0 = std::time::Instant::now();
    let (code, err, _) = run_env(
        &e,
        "settle\ntype ok\nwait-for 60000 /never/true == true",
        &[&p(&f)],
        &[("FERRUM_SCRIPT_STEP_TIMEOUT", "2"), ("FERRUM_SCRIPT_TRACE", "1")],
    );
    assert_eq!(code, 124, "{err}");
    assert!(t0.elapsed() < std::time::Duration::from_secs(30), "{:?}", t0.elapsed());
    assert!(err.contains("script step 2: type ok"), "{err}");
    assert!(err.contains("exceeded the 2 s cap") && err.contains("wait-for 60000 /never/true == true"), "{err}");
    assert!(err.contains("--- last log lines ---"), "{err}");
    if cfg!(target_os = "linux") {
        assert!(err.contains("ferrum-watchdog"), "thread names listed: {err}");
    }
}
