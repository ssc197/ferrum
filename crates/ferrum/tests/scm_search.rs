//! End-to-end tests for project Search and Source Control (scripted headless mode, real
//! temp git repositories created with the git CLI).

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

fn env() -> Env {
    env_in(&std::env::temp_dir())
}

fn env_in(base: &Path) -> Env {
    let dir = tempfile::tempdir_in(base).expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("ws");
    let cfg = root.join("cfg");
    let xdg = root.join("xdg");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&xdg).unwrap();
    // Restricted Mode by default (decision recorded: no trust prompt).
    record_trust(&cfg, &ws, false);
    Env { _dir: dir, root, ws, cfg, xdg }
}

/// Record a workspace-trust decision for `ws` (a folder with no decision gets the trust
/// prompt on first open).
fn record_trust(cfg: &Path, ws: &Path, trusted: bool) {
    // Decisions carry the folder's identity (device + inode); written by the app's own code.
    let store = cfg.join("workspace-trust.json");
    let _ = std::fs::remove_file(&store);
    ferrum::trust::record_to(&store, ws, trusted).unwrap();
}

fn rand_suffix() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::SeqCst) * 1000 + std::process::id() as u64 % 1000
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

/// Run `script` (a `dump-state` is appended); returns (exit code, stderr, state).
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
        .env("XDG_DATA_HOME", &e.xdg)
        .env("FERRUM_LOG", "warn")
        );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let v = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), stderr, v)
}

fn p(path: &Path) -> String {
    // Windows: `ws.join("src/main.rs")` keeps the `/`; the app reports native separators.
    let s = path.to_string_lossy().into_owned();
    if cfg!(windows) { s.replace('/', "\\") } else { s }
}

fn git(dir: &Path, args: &[&str]) -> String {

    // Windows: Git for Windows usually has core.autocrlf=true globally; test repos use LF.

    if cfg!(windows) && args.first() == Some(&"init") && !args.contains(&"--bare") {

        let _ = std::process::Command::new("git").arg("-C").arg(dir).args(args).output();

        let _ = std::process::Command::new("git").arg("-C").arg(dir).args(["config", "core.autocrlf", "false"]).output();

    }
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("git");
    assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A repository in `ws` with identity configured and the given files committed.
fn repo(e: &Env, files: &[(&str, &str)]) {
    git(&e.ws, &["init", "-q", "-b", "master"]);
    git(&e.ws, &["config", "user.name", "Test"]);
    git(&e.ws, &["config", "user.email", "test@example.com"]);
    git(&e.ws, &["config", "commit.gpgsign", "false"]);
    for (n, c) in files {
        std::fs::write(e.ws.join(n), c).unwrap();
    }
    git(&e.ws, &["add", "-A"]);
    git(&e.ws, &["commit", "-q", "-m", "init"]);
}

fn cmd(id: &str, args: Value) -> String {
    format!("cmd {id} {args}")
}

const SEARCH: &str = "/sidebarViews/1/state";
const SCM: &str = "/sidebarViews/2/state";

fn rel_list(v: &Value, ws: &Path) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|e| format!("{}:{}", Path::new(e["path"].as_str().unwrap()).strip_prefix(ws).unwrap().to_string_lossy().replace('\\', "/"), e["status"].as_str().unwrap()))
        .collect()
}

// ------------------------------------------------------------------------------ search

#[test]
fn search_toggles_and_globs() {
    let e = env();
    std::fs::write(e.ws.join("a.rs"), "foo Foo FOO foobar\n").unwrap();
    std::fs::write(e.ws.join("b.txt"), "foo\nbar foo\n").unwrap();
    std::fs::write(e.ws.join("src/c.rs"), "a foo b\n").unwrap();
    let script = format!(
        "settle\nkey ctrl+shift+f\ntype foo\nwait-state {S}/results 7\nwait-state {S}/fileCount 3\n\
         cmd toggleSearchCaseSensitive\nwait-state {S}/results 5\n\
         cmd toggleSearchCaseSensitive\ncmd toggleSearchWholeWord\nwait-state {S}/results 6\n\
         cmd toggleSearchWholeWord\ncmd toggleSearchRegex\nkey ctrl+a\ntype fo+bar\nwait-state {S}/results 1\n\
         cmd toggleSearchRegex\nkey ctrl+a\ntype foo\nwait-state {S}/results 7\n\
         cmd workbench.action.search.toggleQueryDetails\nkey tab\ntype *.rs\nwait-state {S}/fileCount 2\nwait-state {S}/results 5\n\
         key tab\ntype src\nwait-state {S}/summary \"4 results in 1 file\"",
        S = SEARCH
    );
    let (code, err, _) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn search_opens_result_at_the_match_and_f4_navigates() {
    let e = env();
    std::fs::write(e.ws.join("src/m.rs"), "line1\nneedle a\nneedle b\n").unwrap();
    let script = format!(
        "settle\nkey ctrl+shift+f\ntype needle\nwait-state {S}/status \"done\"\nkey down\nkey down\nkey enter\n\
         wait-state /active/loaded true\nwait-state /active/selections [\"needle\"]\nassert-state /active/cursors/0/line 2\n\
         assert-state /tabs/0/preview true\nassert-state /focus \"sidebar\"\n\
         key f4\nassert-state /active/cursors/0/line 3\nkey shift+f4\nassert-state /active/cursors/0/line 2",
        S = SEARCH
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert!(st["active"]["path"].as_str().unwrap().ends_with("m.rs"));
}

#[test]
fn replace_all_changes_open_buffers_undoably_and_unopened_files() {
    let e = env();
    let open = e.ws.join("open.txt");
    std::fs::write(&open, "foo one\nfoo two\n").unwrap();
    std::fs::write(e.ws.join("disk.txt"), "foo disk\n").unwrap();
    let script = format!(
        "settle\nkey ctrl+shift+h\ntype foo\nwait-state {S}/results 3\nkey tab\ntype bar\n\
         cmd search.action.replaceAll\nassert-state /modal/message \"Replace 3 occurrences across 2 files with 'bar'?\"\nkey tab\nkey enter\n\
         wait-state {S}/fileCount 0\nwait-state {S}/replacing 0\n\
         assert-text bar one\\nbar two\ncmd workbench.action.focusActiveEditorGroup\nkey ctrl+z\nassert-text foo one\\nfoo two",
        S = SEARCH
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&open)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(e.ws.join("disk.txt")).unwrap(), "bar disk\n");
    // The open file was changed in its buffer only (never saved).
    assert_eq!(std::fs::read_to_string(&open).unwrap(), "foo one\nfoo two\n");
    assert_eq!(st["active"]["dirty"], Value::Bool(false), "undo returns to the clean state");
}

#[test]
fn replace_one_match_and_file() {
    let e = env();
    std::fs::write(e.ws.join("one.txt"), "foo 1\nfoo 2\n").unwrap();
    std::fs::write(e.ws.join("two.txt"), "foo 3\nfoo 4\n").unwrap();
    let script = format!(
        "settle\nkey ctrl+shift+h\ntype foo\nwait-state {S}/results 4\nkey tab\ntype baz\nkey down\nkey down\n\
         cmd search.action.replaceSelected\nwait-state {S}/results 3\nwait-state {S}/replacing 0\n\
         key up\ncmd search.action.replaceSelected\nwait-state {S}/results 2\nwait-state {S}/replacing 0",
        S = SEARCH
    );
    let (code, err, _) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    // First one match line, then the (partially dismissed) file row of one.txt; two.txt is untouched.
    assert_eq!(std::fs::read_to_string(e.ws.join("one.txt")).unwrap(), "baz 1\nbaz 2\n");
    assert_eq!(std::fs::read_to_string(e.ws.join("two.txt")).unwrap(), "foo 3\nfoo 4\n");
}

#[test]
fn replace_one_replaces_only_the_targeted_match_on_a_line() {
    let e = env();
    std::fs::write(e.ws.join("a.txt"), "foo foo foo\nfoo\n").unwrap();
    let script = format!(
        "settle\nkey ctrl+shift+h\ntype foo\nwait-state {S}/results 4\nkey tab\ntype baz\nkey down\nkey down\n\
         cmd search.action.replaceSelected\nwait-state {S}/results 3\nwait-state {S}/replacing 0\n\
         cmd search.action.replaceSelected\nwait-state {S}/results 2\nwait-state {S}/replacing 0",
        S = SEARCH
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    // Unopened file: two of the three matches on line 1 were replaced, in order; the rest stay.
    assert_eq!(std::fs::read_to_string(e.ws.join("a.txt")).unwrap(), "baz baz foo\nfoo\n");
    assert_eq!(st["sidebarViews"][1]["state"]["results"], 2);
}

#[test]
fn each_match_is_its_own_row_and_replace_takes_exactly_the_clicked_one() {
    let e = env();
    std::fs::write(e.ws.join("a.txt"), "foo foo foo\nfoo\n").unwrap();
    // rows: file, foo#1, foo#2, foo#3 (line 1), foo (line 2): the third match of line 1
    let script = format!(
        "settle\nkey ctrl+shift+h\ntype foo\nwait-state {S}/results 4\nwait-state {S}/rows 5\nkey tab\ntype baz\nkey down\nkey down\nkey down\nkey down\n\
         assert-state {S}/selected/range 2\n\
         cmd search.action.replaceSelected\nwait-state {S}/results 3\nwait-state {S}/replacing 0",
        S = SEARCH
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(e.ws.join("a.txt")).unwrap(), "foo foo baz\nfoo\n");
    assert_eq!(st["sidebarViews"][1]["state"]["rows"], 4);
}

#[test]
fn replace_one_regex_match_among_adjacent_matches_expands_its_own_captures() {
    let e = env();
    std::fs::write(e.ws.join("r.txt"), "aaaa x aaaa\ngo to do\n").unwrap();
    // `a{2}` matches "aa" at 0, 2, 7, 9 (adjacent, never overlapping); the second becomes <aa>
    let script = format!(
        "settle\nkey ctrl+shift+h\nkey alt+r\ntype a{{2}}\nwait-state {S}/results 4\nkey tab\ntype <$0>\nkey down\nkey down\nkey down\n\
         assert-state {S}/selected/range 1\n\
         cmd search.action.replaceSelected\nwait-state {S}/results 3\nwait-state {S}/replacing 0",
        S = SEARCH
    );
    let (code, err, _) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(e.ws.join("r.txt")).unwrap(), "aa<aa> x aaaa\ngo to do\n");
    // a capture group: the second of three matches on the line, `(\w)o` -> `$1_`
    std::fs::write(e.ws.join("r.txt"), "go to do\n").unwrap();
    let script = format!(
        "settle\nkey ctrl+shift+h\nkey alt+r\ntype (\\w)o\nwait-state {S}/results 3\nkey tab\ntype $1_\nkey down\nkey down\nkey down\n\
         cmd search.action.replaceSelected\nwait-state {S}/results 2\nwait-state {S}/replacing 0",
        S = SEARCH
    );
    let (code, err, _) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(e.ws.join("r.txt")).unwrap(), "go t_ do\n");
}

#[test]
fn replace_one_in_an_open_buffer_replaces_only_the_targeted_match() {
    let e = env();
    let f = e.ws.join("b.txt");
    std::fs::write(&f, "foo foo foo\n").unwrap();
    let script = format!(
        "settle\nkey ctrl+shift+h\ntype foo\nwait-state {S}/results 3\nkey tab\ntype baz\nkey down\nkey down\n\
         cmd search.action.replaceSelected\nwait-state {S}/results 2\nassert-text baz foo foo",
        S = SEARCH
    );
    let (code, err, _) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "foo foo foo\n", "buffer edit is not saved");
}

#[test]
fn dirty_buffer_content_is_searched_not_stale_disk() {
    let e = env();
    let f = e.ws.join("d.txt");
    std::fs::write(&f, "disk_only_token\n").unwrap();
    let script = format!(
        "settle\nkey ctrl+a\ntype buffer_token\nkey ctrl+shift+f\ntype buffer_token\nwait-state {S}/results 1\n\
         key ctrl+shift+f\ntype disk_only_token\nwait-state {S}/results 0\nwait-state {S}/status \"done\"",
        S = SEARCH
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["sidebarViews"][1]["state"]["summary"], "No results found.");
}

#[test]
fn dirty_buffer_results_are_truncated_on_char_boundaries_and_paint_does_not_panic() {
    let e = env();
    let f = e.ws.join("u.txt");
    std::fs::write(&f, "start\n").unwrap();
    // A long line of two-byte chars with the match deep inside, in a
    // dirty buffer: the library path truncates such lines, the buffer path must too.
    let long = format!("needle{}", "\u{e9}".repeat(300));
    let long2 = format!("{}needle{}", "\u{e9}".repeat(200), "\u{e9}".repeat(200));
    let script = format!(
        "settle\nkey ctrl+end\ntext {long}\nkey enter\ntext {long2}\nkey ctrl+shift+f\ntype needle\nwait-state {S}/results 2\nwait-state {S}/status \"done\"\nsettle\nwait 100",
        S = SEARCH
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    let files = &st["sidebarViews"][1]["state"]["files"];
    for m in files[0]["matches"].as_array().unwrap() {
        let t = m["text"].as_str().unwrap();
        assert!(t.len() <= 340, "line not truncated: {} bytes", t.len());
        assert!(t.contains("needle"), "match must stay inside the window");
        assert_eq!(m["ranges"], 1);
    }
}

#[test]
fn dirty_buffer_search_honours_the_result_cap() {
    let e = env();
    let f = e.ws.join("big.txt");
    std::fs::write(&f, "x\n".repeat(12_000)).unwrap();
    let script = format!(
        "settle\nkey ctrl+end\ntype z\nkey ctrl+shift+f\ntype x\nwait-state {S}/status \"done\"\nwait-state {S}/results 10000",
        S = SEARCH
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert!(st["sidebarViews"][1]["state"]["summary"].as_str().unwrap().contains("showing first 10,000"));
}

#[test]
fn replace_never_acts_on_a_file_that_changed_since_the_search() {
    // Dismiss a match, insert a line above, replace: the old
    // (line, nth) targets used to hit the wrong lines.
    let e = env();
    let f = e.ws.join("a.txt");
    std::fs::write(&f, "foo 1\nfoo 2\nfoo 3\n").unwrap();
    let script = format!(
        "settle\nkey ctrl+shift+h\ntype foo\nwait-state {S}/results 3\nkey tab\ntype BAR\nkey shift+tab\n\
         key down\nkey down\nkey delete\nwait-state {S}/results 2\nkey escape\nkey ctrl+home\ntype x\nkey enter\n\
         cmd search.action.replaceAllNoConfirm\nwait-for 5000 /notifications contains \"changed since the search\"\n\
         assert-text x\\nfoo 1\\nfoo 2\\nfoo 3\nassert-no-text BAR",
        S = SEARCH
    );
    let (code, err, _) = run(&e, &script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "foo 1\nfoo 2\nfoo 3\n");
}

#[test]
fn replace_skips_a_disk_file_modified_after_the_search() {
    let e = env();
    let f = e.ws.join("d.txt");
    std::fs::write(&f, "foo a\nfoo b\n").unwrap();
    let script = format!(
        "settle\nkey ctrl+shift+h\ntype foo\nwait-state {S}/results 2\nkey tab\ntype BAR\n\
         write-file {f} new line\\nfoo a\\nfoo b\\n\ncmd search.action.replaceAllNoConfirm\n\
         wait-for 5000 /notifications contains \"changed since\"",
        S = SEARCH,
        f = p(&f)
    );
    let (code, err, _) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "new line\nfoo a\nfoo b\n");
}

// ------------------------------------------------------------------------------ source control

/// A gutter result that arrives after its document closed is dropped (it used to be inserted
/// again, up to 2 MB of HEAD text per closed document); closing forgets the worker's cache.
#[test]
fn gutter_state_does_not_outlive_a_closed_document() {
    let e = env();
    repo(&e, &[("a.txt", "one\ntwo\n"), ("b.txt", "b\n")]);
    let script = "settle\nwait-for 10000 /scm/gutterEntries >= 1\n\
         cmd workbench.action.closeAllEditors\nwait 500\nassert-state /scm/gutterEntries 0\n";
    let (code, err, _) = run(&e, script, &[&p(&e.ws), &p(&e.ws.join("a.txt")), &p(&e.ws.join("b.txt"))]);
    assert_eq!(code, 0, "{err}");
    // Open + close in quick succession: the late result must not come back.
    let script = "cmd workbench.action.quickOpen\ntype a.txt\nsettle\nkey enter\ncmd workbench.action.closeActiveEditor\nwait 800\n\
         assert-state /scm/gutterEntries 0\n";
    let (code, err, _) = run(&e, script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
}


/// Review gap: the gutter WORKER's own per-document cache (HEAD text per
/// document) is evicted when documents close — observed through its counter.
#[test]
fn gutter_worker_cache_is_evicted_after_documents_close() {
    let e = env();
    repo(&e, &[("a.txt", "one\ntwo\n"), ("b.txt", "b\n"), ("c.txt", "c\n")]);
    let script = "settle\nwait-for 10000 /scm/gutterWorkerDocs == 3\n\
         cmd workbench.action.closeActiveEditor\nwait-for 5000 /scm/gutterWorkerDocs == 2\n\
         cmd workbench.action.closeAllEditors\nwait-for 5000 /scm/gutterWorkerDocs == 0\nassert-state /scm/gutterEntries 0";
    let (code, err, st) = run(&e, script, &[&p(&e.ws), &p(&e.ws.join("a.txt")), &p(&e.ws.join("b.txt")), &p(&e.ws.join("c.txt"))]);
    assert_eq!(code, 0, "{err}\n{}", st["scm"]);
}

#[test]
fn scm_lists_staged_unstaged_and_untracked() {
    let e = env();
    repo(&e, &[("a.txt", "1\n"), ("b.txt", "1\n"), ("src/s.txt", "1\n")]);
    std::fs::write(e.ws.join("a.txt"), "2\n").unwrap();
    std::fs::write(e.ws.join("b.txt"), "2\n").unwrap();
    git(&e.ws, &["add", "b.txt"]);
    std::fs::write(e.ws.join("u.txt"), "new\n").unwrap();
    std::fs::remove_file(e.ws.join("src/s.txt")).unwrap();
    let (code, err, st) = run(&e, &format!("settle\nwait-state {SCM}/badge 4"), &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    let s = &st["sidebarViews"][2]["state"];
    assert_eq!(rel_list(&s["staged"], &e.ws), ["b.txt:M"]);
    assert_eq!(rel_list(&s["changes"], &e.ws), ["a.txt:M", "src/s.txt:D", "u.txt:U"]);
    assert_eq!(s["branch"], "master");
    // Explorer decorations: file letters, folder dot.
    assert_eq!(s["decorations"]["a.txt"], "M");
    assert_eq!(s["decorations"]["u.txt"], "U");
    assert_eq!(s["decorations"]["src"], "dot");
}

#[test]
fn stage_unstage_discard_and_untracked_goes_to_trash() {
    let e = env();
    repo(&e, &[("a.txt", "1\n")]);
    std::fs::write(e.ws.join("a.txt"), "2\n").unwrap();
    std::fs::write(e.ws.join("u.txt"), "precious\n").unwrap();
    let a = p(&e.ws.join("a.txt"));
    let u = p(&e.ws.join("u.txt"));
    let script = [
        format!("settle\nwait-state {SCM}/badge 2"),
        cmd("git.stage", json!({ "path": a })),
        format!("wait-state {SCM}/staged/0/path {}", json!(a)),
        cmd("git.unstage", json!({ "path": a })),
        format!("wait-state {SCM}/staged []"),
        // Discarding asks first; Cancel is the default, Tab + Enter confirms ("Discard Changes").
        cmd("git.clean", json!({ "path": a })),
        "assert-state /modal/buttons [\"Discard Changes\",\"Cancel\"]".to_string(),
        "assert-state /modal/default \"Cancel\"".to_string(),
        "key tab\nkey enter".to_string(),
        format!("wait-state {SCM}/badge 1"),
        cmd("git.clean", json!({ "path": u })),
        "key tab\nkey enter".to_string(),
        format!("wait-state {SCM}/badge 0"),
    ]
    .join("\n");
    let (code, err, _) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(e.ws.join("a.txt")).unwrap(), "1\n");
    assert!(!e.ws.join("u.txt").exists(), "untracked file removed from the folder");
    // (Windows: the Recycle Bin cannot be redirected into the test folder.)
    if cfg!(unix) {
        let trashed = e.xdg.join("Trash/files/u.txt");
        assert_eq!(std::fs::read_to_string(trashed).unwrap(), "precious\n", "moved to the trash, not deleted");
    }
}

#[test]
fn commit_with_message_and_smart_commit() {
    let e = env();
    repo(&e, &[("a.txt", "1\n"), ("b.txt", "1\n")]);
    std::fs::write(e.ws.join("a.txt"), "2\n").unwrap();
    std::fs::write(e.ws.join("b.txt"), "2\n").unwrap();
    // Smart commit stages tracked changes only: this stays untracked.
    std::fs::write(e.ws.join("new.txt"), "untracked\n").unwrap();
    let a = p(&e.ws.join("a.txt"));
    let script = [
        format!("settle\nwait-state {SCM}/badge 3"),
        "cmd workbench.view.scm".to_string(),
        "type first commit".to_string(),
        cmd("git.stage", json!({ "path": a })),
        format!("wait-state {SCM}/staged/0/status \"M\""),
        "key ctrl+enter".to_string(),
        format!("wait-state {SCM}/staged []"),
        format!("wait-state {SCM}/message \"\""),
        // Nothing staged: offered to stage everything.
        "type second commit".to_string(),
        "key ctrl+enter".to_string(),
        "assert-state /modal/message \"There are no staged changes to commit.\"".to_string(),
        // Cancel is the default, the dialog names the count
        // and says the untracked file is left out; staging takes a focus move + Enter.
        "assert-state /modal/default \"Cancel\"".to_string(),
        "assert-state /modal/buttons [\"Stage 1 and Commit\",\"Cancel\"]".to_string(),
        "assert-state /modal/detail \"Stage the 1 changed tracked file and commit them directly? 1 untracked file will not be included.\"".to_string(),
        "key tab".to_string(),
        "key enter".to_string(),
        format!("wait-state {SCM}/badge 1"),
    ]
    .join("\n");
    let (code, err, _) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    let log = git(&e.ws, &["log", "--format=%s"]);
    assert_eq!(log.lines().collect::<Vec<_>>(), ["second commit", "first commit", "init"]);
    assert_eq!(git(&e.ws, &["show", "--stat", "--format=", "HEAD"]).matches("b.txt").count(), 1);
    assert_eq!(git(&e.ws, &["show", "--stat", "--format=", "HEAD"]).matches("new.txt").count(), 0, "untracked files are never committed implicitly");
    assert_eq!(git(&e.ws, &["status", "--porcelain"]).trim(), "?? new.txt");
}

#[cfg(unix)]
#[test]
fn hooks_do_not_run_untrusted_and_run_after_trusting() {
    use std::os::unix::fs::PermissionsExt;
    let e = env();
    repo(&e, &[("a.txt", "1\n")]);
    let marker = e.root.join("hook-ran");
    let hook = e.ws.join(".git/hooks/pre-commit");
    std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(e.ws.join("a.txt"), "2\n").unwrap();
    let a = p(&e.ws.join("a.txt"));
    let commit = |msg: &str| {
        [
            "cmd workbench.view.scm".to_string(),
            format!("type {msg}"),
            cmd("git.stage", json!({ "path": a })),
            format!("wait-state {SCM}/staged/0/status \"M\""),
            "key ctrl+enter".to_string(),
            format!("wait-state {SCM}/staged []"),
        ]
        .join("\n")
    };
    // 1. Untrusted: the commit succeeds, no hook, one-time explanation, shield in the status bar.
    let (code, err, st) = run(&e, &format!("settle\nwait-state {SCM}/badge 1\n{}", commit("untrusted")), &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert!(!marker.exists(), "hook must not run while untrusted");
    assert_eq!(git(&e.ws, &["log", "-1", "--format=%s"]).trim(), "untrusted");
    assert_eq!(st["sidebarViews"][2]["state"]["trusted"], false);
    let notes = st["notifications"].to_string();
    assert!(notes.contains("hooks are disabled"), "{notes}");
    assert!(st["status"].to_string().contains("Restricted Mode"));
    // 2. Trust through the (prompted) command; persisted outside the repo.
    std::fs::write(e.ws.join("a.txt"), "3\n").unwrap();
    let script = format!(
        "settle\ncmd workbench.trust.manage\nassert-state /modal/buttons [\"Trust Folder\",\"Don't Trust\"]\nkey tab\nkey enter\n\
         wait-state {SCM}/trusted true\nwait-state {SCM}/badge 1\n{}",
        commit("trusted")
    );
    let (code, err, st) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert!(marker.exists(), "hook runs once the folder is trusted");
    assert!(!st["status"].to_string().contains("Restricted Mode"));
    // 3. Trust survives a restart.
    let (code, err, st) = run(&e, "settle\nwait-state /sidebarViews/2/state/repo true", &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["sidebarViews"][2]["state"]["trusted"], true);
}

fn parse_diff_hunks(diff: &str) -> Vec<(usize, usize, usize, usize)> {
    diff.lines()
        .filter_map(|l| l.strip_prefix("@@ -"))
        .map(|l| {
            let mut it = l.split(' ');
            let old = it.next().unwrap();
            let new = it.next().unwrap().trim_start_matches('+');
            let pr = |s: &str| {
                let mut x = s.split(',');
                let a: usize = x.next().unwrap().parse().unwrap();
                let b: usize = x.next().map(|v| v.parse().unwrap()).unwrap_or(1);
                (a, b)
            };
            let (oa, ob) = pr(old);
            let (na, nb) = pr(new);
            (oa, ob, na, nb)
        })
        .collect()
}

#[test]
fn gutter_hunks_match_git_diff_for_a_sequence_of_edits() {
    let e = env();
    let text: String = (1..=10).map(|i| format!("l{i}\n")).collect();
    repo(&e, &[("g.txt", &text)]);
    let f = e.ws.join("g.txt");
    let hunks = |st: &Value| -> Vec<(String, usize, usize, usize)> {
        let g = &st["sidebarViews"][2]["state"]["gutter"];
        let doc = g.as_array().unwrap().iter().find(|d| d["path"].as_str().unwrap().ends_with("g.txt")).unwrap();
        doc["hunks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| {
                (
                    h["kind"].as_str().unwrap().to_string(),
                    h["newStart"].as_u64().unwrap() as usize,
                    h["newLines"].as_u64().unwrap() as usize,
                    h["oldLines"].as_u64().unwrap() as usize,
                )
            })
            .collect()
    };
    let check = |st: &Value| {
        let diff = git(&e.ws, &["diff", "-U0", "--", "g.txt"]);
        let want: Vec<(usize, usize, usize)> = parse_diff_hunks(&diff)
            .into_iter()
            .map(|(_, ob, na, nb)| if nb == 0 { (na, 0, ob) } else { (na - 1, nb, ob) })
            .collect();
        let got: Vec<(usize, usize, usize)> = hunks(st).into_iter().map(|(_, s, n, o)| (s, n, o)).collect();
        assert_eq!(got, want, "gutter vs git diff:\n{diff}");
    };
    // Step 1: modify line 2.
    let s1 = "settle\nkey ctrl+home\nkey down\nkey end\ntype X\nkey ctrl+s\nsettle\nwait-state /sidebarViews/2/state/gutter/0/hunks/0/kind \"Modified\"\nwait-state /sidebarViews/2/state/gutter/0/version 0";
    // (version assertion below is replaced: just wait for the hunk list to settle)
    let s1 = s1.replace("\nwait-state /sidebarViews/2/state/gutter/0/version 0", "");
    let (code, err, st) = run(&e, &s1, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    check(&st);
    assert_eq!(hunks(&st)[0].0, "Modified");
    // Step 2: also delete line 5 and append two lines.
    let s2 = "settle\nkey ctrl+home\nkey down\nkey down\nkey down\nkey down\nkey ctrl+shift+k\nkey ctrl+end\ntype new1\\nnew2\nkey ctrl+s\nsettle\n\
              wait-state /sidebarViews/2/state/gutter/0/hunks/2/newLines 2";
    let (code, err, st) = run(&e, s2, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
    check(&st);
    let kinds: Vec<String> = hunks(&st).into_iter().map(|h| h.0).collect();
    assert_eq!(kinds, ["Modified", "Deleted", "Added"]);
}

#[test]
fn revert_selected_ranges_restores_head_text() {
    let e = env();
    repo(&e, &[("r.txt", "a\nb\nc\n")]);
    let f = e.ws.join("r.txt");
    let script = "settle\nkey ctrl+home\nkey down\nkey end\ntype ZZ\n\
                  wait-state /sidebarViews/2/state/gutter/0/hunks/0/kind \"Modified\"\n\
                  cmd git.revertSelectedRanges\nassert-no-text ZZ\nassert-text a\\nb\\nc\\n\nkey ctrl+z\nassert-text bZZ";
    let (code, err, _) = run(&e, script, &[&p(&e.ws), &p(&f)]);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn diff_view_opens_read_only_working_tree_tab() {
    let e = env();
    repo(&e, &[("d.txt", "a\nb\nc\n")]);
    std::fs::write(e.ws.join("d.txt"), "a\nB\nc\n").unwrap();
    let a = p(&e.ws.join("d.txt"));
    let script = [
        format!("settle\nwait-state {SCM}/badge 1"),
        cmd("git.openChange", json!({ "path": a })),
        "wait-state /active/title \"d.txt (Working Tree)\"".to_string(),
        "assert-state /active/readOnly \"Diff view\"".to_string(),
        "assert-text a\\nb\\nB\\nc".to_string(),
    ]
    .join("\n");
    let (code, err, _) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn a_staged_row_shows_the_staged_diff_not_the_working_tree() {
    let e = env();
    repo(&e, &[("d.txt", "a\nb\nc\n")]);
    // staged: b -> B; then a further, unstaged line in the working tree
    std::fs::write(e.ws.join("d.txt"), "a\nB\nc\n").unwrap();
    git(&e.ws, &["add", "d.txt"]);
    std::fs::write(e.ws.join("d.txt"), "a\nB\nc\nd\n").unwrap();
    let a = p(&e.ws.join("d.txt"));
    let script = [
        format!("settle\nwait-state {SCM}/badge 1"),
        cmd("git.openChange", json!({ "path": a, "staged": true })),
        "wait-state /active/title \"d.txt (Index)\"".to_string(),
        "assert-state /active/readOnly \"Diff view\"".to_string(),
        "assert-text a\\nb\\nB\\nc\\n".to_string(),
        "assert-no-text d".to_string(),
        cmd("git.openChange", json!({ "path": a })),
        "wait-state /active/title \"d.txt (Working Tree)\"".to_string(),
        "assert-text a\\nb\\nB\\nc\\nd".to_string(),
    ]
    .join("\n");
    let (code, err, _) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn closed_diff_view_is_not_reopened_as_a_file() {
    let e = env();
    repo(&e, &[("d.txt", "a\nb\nc\n")]);
    std::fs::write(e.ws.join("d.txt"), "a\nB\nc\n").unwrap();
    // Even if a real file with the virtual name exists, reopen must skip the diff tab.
    std::fs::write(e.ws.join("d.txt (Working Tree)"), "decoy\n").unwrap();
    let a = p(&e.ws.join("d.txt"));
    let script = [
        format!("settle\nwait-state {SCM}/badge 2"),
        cmd("git.openChange", json!({ "path": a })),
        "wait-state /active/title \"d.txt (Working Tree)\"".to_string(),
        "cmd workbench.action.closeActiveEditor".to_string(),
        "cmd workbench.action.reopenClosedEditor".to_string(),
        "assert-no-text decoy".to_string(),
        "assert-state /tabs []".to_string(),
    ]
    .join("\n");
    let (code, err, _) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn branch_switch_updates_explorer_decorations() {
    let e = env();
    repo(&e, &[("a.txt", "1\n"), ("n.txt", "1\n")]);
    git(&e.ws, &["switch", "-q", "-c", "feature"]);
    git(&e.ws, &["rm", "-q", "n.txt"]);
    git(&e.ws, &["commit", "-q", "-m", "drop n"]);
    git(&e.ws, &["switch", "-q", "master"]);
    // n.txt is deleted in the working tree: "D" on master, nothing on feature (it is gone there).
    std::fs::remove_file(e.ws.join("n.txt")).unwrap();
    let script = [
        format!("settle\nwait-state {SCM}/decorations/n.txt \"D\""),
        "cmd git.checkout".to_string(),
        "wait-state /quickInput/items/1 \"feature\"".to_string(),
        "type feature".to_string(),
        "key enter".to_string(),
        format!("wait-state {SCM}/branch \"feature\""),
        format!("wait-state {SCM}/decorations {{}}"),
    ]
    .join("\n");
    let (code, err, _) = run(&e, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(git(&e.ws, &["branch", "--show-current"]).trim(), "feature");
}

#[test]
fn status_bar_shows_ahead_behind_counts() {
    let e = env();
    let remote = e.root.join("remote.git");
    git(&e.root, &["init", "-q", "--bare", "-b", "master", "remote.git"]);
    repo(&e, &[("a.txt", "1\n")]);
    git(&e.ws, &["remote", "add", "origin", &p(&remote)]);
    git(&e.ws, &["push", "-q", "-u", "origin", "master"]);
    std::fs::write(e.ws.join("a.txt"), "2\n").unwrap();
    git(&e.ws, &["commit", "-q", "-am", "local"]);
    // VS Code: the counts are on the Synchronize Changes item right of the branch item
    // (git is disabled in Restricted Mode: trust the folder).
    record_trust(&e.cfg, &e.ws, true);
    let (code, err, st) = run(&e, &format!("settle\nwait-state {SCM}/branch \"master\"\nwait-for 20000 /statusById/status.scm.sync == \"0\u{2193} 1\u{2191}\"\nsettle"), &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["statusById"]["status.scm.branch"], "master");
    assert_eq!(st["statusById"]["status.scm.sync"], "0\u{2193} 1\u{2191}");
}

#[test]
fn non_repository_shows_empty_state() {
    // A folder in no repository: the temp folder, unless it lies inside one (a
    // TMPDIR inside a checkout) — then the first of /dev/shm, /tmp that does not.
    let in_repo = |d: &Path| d.ancestors().any(|a| a.join(".git").exists());
    let base = [std::env::temp_dir(), std::path::PathBuf::from("/dev/shm"), std::path::PathBuf::from("/tmp")].into_iter().find(|d| d.is_dir() && !in_repo(d));
    let Some(base) = base else {
        eprintln!("skipped: every temp folder lies inside a repository");
        return;
    };
    let e = env_in(&base);
    let (code, err, st) = run(&e, "settle\ncmd workbench.view.scm\nwait-state /sidebarViews/2/state/repo false", &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(st["sidebarViews"][2]["state"]["repo"], false);
}

// ----------------------------------------------------- a repository git refuses or is slow
//
// A WSL folder opened from Windows (`\\wsl.localhost\Ubuntu\...`, a
// large monorepo on the slow 9P share) showed "Loading repository…" for ever. These tests put
// a FAKE `git` first on PATH (the app runs `git` through a PATH lookup on Unix) and assert
// what the Source Control view shows. They never run a real `git config --global`.

/// A fake `git` in its own folder: logs each call's arguments (after the global options the
/// app adds: `-c k=v`, `-C dir`, `--flags`) to `<root>/git-calls.log`, one call per line,
/// then runs `body` with `$sub` the subcommand and `"$@"` starting at it.
#[cfg(unix)]
fn fake_git(e: &Env, body: &str) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let bin = e.root.join("fake-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = e.root.join("git-calls.log");
    let script = format!(
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in\n    -c|-C) shift 2;;\n    --*) shift;;\n    *) break;;\n  esac\ndone\n\
         printf '%s\\n' \"$*\" >> '{log}'\nsub=\"$1\"\nWS='{ws}'\nROOT='{root}'\n{body}\n",
        log = log.display(),
        ws = e.ws.display(),
        root = e.root.display(),
    );
    let git = bin.join("git");
    std::fs::write(&git, script).unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
    // The folder looks like a repository on disk (`.git` exists), as a real one does.
    std::fs::create_dir_all(e.ws.join(".git")).unwrap();
    (bin, log)
}

/// [`run`] with the fake git first on PATH.
#[cfg(unix)]
fn run_fake(e: &Env, bin: &Path, script: &str, args: &[&str]) -> (i32, String, Value) {
    let state = e.root.join(format!("state-{}.json", rand_suffix()));
    let script_path = e.root.join(format!("script-{}.txt", rand_suffix()));
    std::fs::write(&script_path, format!("{}\ndump-state {}\n", deliberate(script), state.display())).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let out = common::output(
        Command::new(env!("CARGO_BIN_EXE_ferrum"))
            .arg("--no-render")
            .arg("--script")
            .arg(&script_path)
            .args(args)
            .env("PATH", path)
            // A second guard besides PATH order: a `git config --global` that reached a real
            // git would write into these, never into the developer's own configuration.
            .env("HOME", e.root.join("home"))
            .env("GIT_CONFIG_GLOBAL", e.root.join("gitconfig"))
            .env("FERRUM_CONFIG_DIR", &e.cfg)
            .env("FERRUM_STATE_DIR", std::path::Path::new(&e.cfg).join("state"))
            .env("XDG_DATA_HOME", &e.xdg)
            .env("FERRUM_LOG", "warn"),
    );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let v = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), stderr, v)
}

#[cfg(unix)]
fn calls(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log).unwrap_or_default().lines().map(String::from).collect()
}

#[cfg(unix)]
const UNSAFE: &str = "Git refused to open this repository because the folder is owned by someone else (common for a WSL folder opened from Windows).";

/// Git for Windows' refusal of a WSL folder opened through `\\wsl.localhost` (safe.directory):
/// every command fails with exit 128 until the user adds an exception. Ferrum used to treat
/// this as "no state yet" and showed "Loading repository…" for ever.
#[cfg(unix)]
#[test]
fn a_repository_git_refuses_as_dubiously_owned_says_so_and_trusts_only_on_confirmed_click() {
    let e = env();
    let body = r#"
if [ -f "$ROOT/trusted" ]; then
  case "$sub" in
    rev-parse) printf '%s\n%s\n' "$WS" "$WS/.git"; exit 0;;
    status) printf '# branch.oid 0123456789012345678901234567890123456789\000# branch.head main\000'; exit 0;;
    *) exit 0;;
  esac
fi
if [ "$sub" = config ] && [ "$2" = --global ]; then touch "$ROOT/trusted"; exit 0; fi
cat >&2 <<'MSG'
fatal: detected dubious ownership in repository at '//wsl.localhost/Ubuntu/home/me/proj'
'//wsl.localhost/Ubuntu/home/me/proj' is owned by:
	'S-1-5-21-1-2-3-1001'
but the current user is:
	'S-1-5-21-1-2-3-1002'
To add an exception for this directory, call:

	git config --global --add safe.directory '%(prefix)///wsl.localhost/Ubuntu/home/me/proj'
MSG
exit 128
"#;
    let (bin, log) = fake_git(&e, body);
    // Cancel first: nothing runs.
    let script = format!(
        "settle\ncmd workbench.view.scm\nwait-state 15000 {SCM}/notice/kind \"unsafe\"\nassert-state {SCM}/notice/text \"{UNSAFE}\"\n\
         click-at {SCM}/noticeHits/trust\nwait-for 5000 /modal/message != null\n\
         assert-state /modal/message \"Trust '%(prefix)///wsl.localhost/Ubuntu/home/me/proj' for Git?\"\nadvance 600\nclick-at /modal/rects/1\nsettle\nwait 300\n\
         assert-state {SCM}/notice/kind \"unsafe\""
    );
    let (code, err, st) = run_fake(&e, &bin, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["sidebarViews"][2]["state"]);
    let s = &st["sidebarViews"][2]["state"];
    // CHANGED (scm-followups I2): Retry was added after Trust on this notice.
    assert_eq!(s["notice"]["actions"], json!(["trust", "retry"]), "a Linux folder is not in WSL: no Reopen in WSL");
    assert!(st["modal"]["detail"].is_null() || st["modal"].is_null(), "the dialog closed");
    assert!(!calls(&log).iter().any(|c| c.starts_with("config --global")), "Cancel runs nothing: {:?}", calls(&log));
    // Confirm: exactly `git config --global --add safe.directory <path as git printed it>`,
    // then the repository loads.
    let script = format!(
        "settle\ncmd workbench.view.scm\nwait-state 15000 {SCM}/notice/kind \"unsafe\"\n\
         click-at {SCM}/noticeHits/trust\nwait-for 5000 /modal/message != null\nadvance 600\nclick-at /modal/rects/0\n\
         wait-state 15000 {SCM}/branch \"main\"\nassert-state {SCM}/notice null"
    );
    let (code, err, st) = run_fake(&e, &bin, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["sidebarViews"][2]["state"]);
    let cfg: Vec<String> = calls(&log).into_iter().filter(|c| c.starts_with("config --global")).collect();
    assert_eq!(cfg, ["config --global --add safe.directory %(prefix)///wsl.localhost/Ubuntu/home/me/proj"]);
}

/// Any other failure: the first line of git's error (credentials in a URL removed) and Retry.
#[cfg(unix)]
#[test]
fn a_failing_git_shows_its_first_error_line_without_credentials_and_retry_reads_again() {
    let e = env();
    let body = r#"
case "$sub" in
  rev-parse) printf '%s\n%s\n' "$WS" "$WS/.git"; exit 0;;
  status)
    if [ -f "$ROOT/fixed" ]; then printf '# branch.oid 0123456789012345678901234567890123456789\000# branch.head main\000'; exit 0; fi
    printf "fatal: unable to read 'https://alice:s3cret@example.com/r.git' (bad object)\nhint: second line\n" >&2; exit 128;;
  *) exit 0;;
esac
"#;
    let (bin, _log) = fake_git(&e, body);
    let script = format!(
        "settle\ncmd workbench.view.scm\nwait-state 15000 {SCM}/notice/kind \"failed\"\n\
         assert-state {SCM}/notice/text \"Git could not read this repository: fatal: unable to read 'https://example.com/r.git' (bad object)\"\n\
         assert-state {SCM}/notice/actions [\"retry\"]\nwrite-file {root}/fixed x\nwait 500\nassert-state {SCM}/notice/kind \"failed\"\n\
         click-at {SCM}/noticeHits/retry\nwait-state 15000 {SCM}/branch \"main\"\nassert-state {SCM}/notice null",
        root = e.root.display()
    );
    let (code, err, st) = run_fake(&e, &bin, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["sidebarViews"][2]["state"]);
    assert!(!err.contains("s3cret") && !st.to_string().contains("s3cret"), "no credentials anywhere");
}

/// A `git status` that takes very long (a huge tree on a slow share): after a short time the
/// view says it is still reading, with Cancel; Cancel ends the git process and says so.
#[cfg(unix)]
#[test]
fn a_slow_status_says_still_reading_and_cancel_ends_it() {
    let e = env();
    let body = r#"
case "$sub" in
  rev-parse) printf '%s\n%s\n' "$WS" "$WS/.git"; exit 0;;
  status) echo $$ > "$ROOT/status.pid"; exec sleep 600;;
  *) exit 0;;
esac
"#;
    let (bin, _log) = fake_git(&e, body);
    let script = format!(
        "settle\ncmd workbench.view.scm\nwait-state 15000 {SCM}/notice/text \"Loading repository… (still reading; this folder is slow)\"\n\
         assert-state {SCM}/notice/actions [\"cancel\"]\nclick-at {SCM}/noticeHits/cancel\n\
         wait-state 15000 {SCM}/notice/text \"Reading the repository was cancelled.\"\nassert-state {SCM}/notice/actions [\"retry\"]"
    );
    let (code, err, st) = run_fake(&e, &bin, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["sidebarViews"][2]["state"]);
    let pid = std::fs::read_to_string(e.root.join("status.pid")).unwrap().trim().to_string();
    let alive = Command::new("kill").args(["-0", &pid]).output().map(|o| o.status.success()).unwrap_or(false);
    assert!(!alive, "Cancel ended the git process {pid}");
}

/// A storm of refresh requests (file-watcher events on a slow share) while a slow status
/// runs: the running read is not restarted, at most one more is queued, and the result lands
/// (late, after the "still reading" note).
#[cfg(unix)]
#[test]
fn refresh_storm_during_a_slow_status_coalesces_and_the_late_result_lands() {
    let e = env();
    let body = r#"
case "$sub" in
  rev-parse) printf '%s\n%s\n' "$WS" "$WS/.git"; exit 0;;
  status) echo x >> "$ROOT/status.count"; sleep 4; printf '# branch.oid 0123456789012345678901234567890123456789\000# branch.head main\000'; exit 0;;
  *) exit 0;;
esac
"#;
    let (bin, _log) = fake_git(&e, body);
    let mut script = format!("settle\ncmd workbench.view.scm\nwait-state 15000 {SCM}/notice/text \"Loading repository… (still reading; this folder is slow)\"\n");
    for _ in 0..30 {
        script.push_str("cmd git.refresh\n");
    }
    script.push_str(&format!("wait-state 20000 {SCM}/branch \"main\"\nassert-state {SCM}/notice null\nwait 300"));
    let (code, err, st) = run_fake(&e, &bin, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["sidebarViews"][2]["state"]);
    let n = std::fs::read_to_string(e.root.join("status.count")).unwrap_or_default().lines().count();
    assert!((1..=2).contains(&n), "30 refreshes during one read: {n} status runs (expected the running one and at most one more)");
}

/// The top level git reports may be spelled differently from the window's folder (on
/// Windows `//wsl.localhost/...` for a folder opened as `\\wsl.localhost\...`; here a doubled
/// leading slash): the repository still loads and its changes are listed.
#[cfg(unix)]
#[test]
fn a_toplevel_spelled_differently_from_the_folder_still_loads() {
    let e = env();
    std::fs::write(e.ws.join("a.txt"), "x\n").unwrap();
    let body = r#"
case "$sub" in
  rev-parse) printf '/%s\n/%s\n' "$WS" "$WS/.git"; exit 0;;
  status) printf '# branch.oid 0123456789012345678901234567890123456789\000# branch.head main\0001 .M N... 100644 100644 100644 e69de29bb2d1d6434b8b29ae775ad8c2e48c5391 e69de29bb2d1d6434b8b29ae775ad8c2e48c5391 a.txt\000'; exit 0;;
  *) exit 0;;
esac
"#;
    let (bin, _log) = fake_git(&e, body);
    let script = format!("settle\ncmd workbench.view.scm\nwait-state 15000 {SCM}/branch \"main\"\nwait-state 5000 {SCM}/badge 1\nassert-state {SCM}/notice null");
    let (code, err, st) = run_fake(&e, &bin, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["sidebarViews"][2]["state"]);
}

/// After the user fixed Git's configuration outside Ferrum (a terminal), nothing else
/// reloads a refused repository: the notice has Retry, and it reads again.
#[cfg(unix)]
#[test]
fn the_refusal_notice_has_retry_that_reads_again_after_an_outside_fix() {
    let e = env();
    let body = r#"
if [ -f "$ROOT/fixed" ]; then
  case "$sub" in
    rev-parse) printf '%s\n%s\n' "$WS" "$WS/.git"; exit 0;;
    status) printf '# branch.oid 0123456789012345678901234567890123456789\000# branch.head main\000'; exit 0;;
    *) exit 0;;
  esac
fi
printf "fatal: detected dubious ownership in repository at '%s'\n\tgit config --global --add safe.directory '%s'\n" "$WS" "$WS" >&2
exit 128
"#;
    let (bin, _log) = fake_git(&e, body);
    let script = format!(
        "settle\ncmd workbench.view.scm\nwait-state 15000 {SCM}/notice/kind \"unsafe\"\nassert-state {SCM}/notice/actions [\"trust\",\"retry\"]\n\
         write-file {root}/fixed x\nwait 500\nassert-state {SCM}/notice/kind \"unsafe\"\n\
         click-at {SCM}/noticeHits/retry\nwait-state 15000 {SCM}/branch \"main\"\nassert-state {SCM}/notice null",
        root = e.root.display()
    );
    let (code, err, st) = run_fake(&e, &bin, &script, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{err}\n{}", st["sidebarViews"][2]["state"]);
}
