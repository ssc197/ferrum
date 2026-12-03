//! The grammars as components: without the bundled
//! grammars the editor loads a grammar library only after its bytes matched the entry of the
//! component list built into the executable, through the very handle that was hashed, on a syntax
//! worker (or the one-shot loader thread), never on the UI thread.
//!
//! The libraries come from the directory named by `FERRUM_TEST_GRAMMAR_PACK`, what
//! `scripts/build-grammars.sh --out DIR` wrote. When the variable is unset every test here FAILS
//! (no silent skip: the tamper tests would pass by not running). Built only with
//! `--no-default-features` (the default build has the grammars inside the binary).
//! Nothing here touches the network or the real user's data.
#![cfg(all(any(target_os = "linux", windows), not(feature = "bundled-grammars")))]

mod common;

use ferrum_components::hash::{Sha256, to_hex};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const ID: &str = "grammars-systems";
const VAR: &str = "FERRUM_TEST_GRAMMAR_PACK";

/// The directory of the grammar libraries, or a failure that says how to make one.
fn pack() -> PathBuf {
    match std::env::var_os(VAR) {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => panic!(
            "{VAR} is not set: build the grammar libraries with `scripts/build-grammars.sh --out DIR` and run this test with {VAR}=DIR \
             (scripts/check-feature-builds.sh does both)"
        ),
    }
}

const GROUPS: [&str; 4] = ["grammars-web", ID, "grammars-scripting", "grammars-data"];

/// The file name of a group's library for this platform, as the release names it.
fn file_of(id: &str) -> String {
    let (os, ext) = if cfg!(windows) { ("windows", "dll") } else { ("linux", "so") };
    format!("ferrum-{id}-{VERSION}-{os}-{}.{ext}", std::env::consts::ARCH)
}

fn file_name() -> String {
    file_of(ID)
}

/// A group's good library bytes.
fn library_of(id: &str) -> Vec<u8> {
    let p = pack().join(file_of(id));
    std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e} (is {VAR} the --out directory of scripts/build-grammars.sh?)", p.display()))
}

/// The Systems library's bytes.
fn library() -> Vec<u8> {
    library_of(ID)
}

fn flipped(mut d: Vec<u8>) -> Vec<u8> {
    let i = d.len() / 2;
    d[i] ^= 0x55;
    d
}

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    cfg: PathBuf,
    comps: PathBuf,
    install: PathBuf,
    manifest: PathBuf,
    ws: PathBuf,
}

fn env() -> Env {
    let _ = library();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let (cfg, comps, install, ws) = (root.join("cfg"), root.join("components"), root.join("install"), root.join("ws"));
    for d in [&cfg, &install, &ws, &root.join("home")] {
        std::fs::create_dir_all(d).unwrap();
    }
    let manifest = root.join("components.tsv");
    let mut tsv = String::new();
    for id in GROUPS {
        let good = library_of(id);
        let mut h = Sha256::new();
        h.update(&good);
        tsv.push_str(&format!("{id}\t{}\t{}\t{}\n", file_of(id), good.len(), to_hex(&h.finish())));
    }
    std::fs::write(&manifest, tsv).unwrap();
    std::fs::write(cfg.join("settings.json"), "{}").unwrap();
    std::fs::write(ws.join("main.rs"), "fn main() {\n    let x = 1;\n}\n").unwrap();
    std::fs::write(ws.join("lib.rs"), "pub struct S { a: u32 }\n").unwrap();
    std::fs::write(ws.join("data.json"), "{\"a\": [1, true, \"x\"]}\n").unwrap();
    std::fs::write(ws.join("README.md"), "# Title\n\n```rust\nfn main() { let x = 1; }\n```\n").unwrap();
    Env { _dir: dir, root, cfg, comps, install, manifest, ws }
}

impl Env {
    fn stored(&self) -> PathBuf {
        self.stored_of(ID)
    }
    fn stored_of(&self, id: &str) -> PathBuf {
        self.comps.join(id).join(VERSION).join(file_of(id))
    }
    fn in_install(&self) -> PathBuf {
        self.install.join("components").join(ID).join(file_name())
    }
    fn open(&self, name: &str) -> String {
        format!("cmd workbench.test.open {{\"path\": \"{}\"}}\nwait-for 15000 /active/loaded == true\n", self.ws.join(name).display())
    }
}

fn put(path: &Path, data: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, data).unwrap();
    // Whatever the umask: a group-writable library is refused (`writable_library_is_refused`).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
}

/// Runs `script` headlessly with the test component list; returns the final state dump.
fn run(e: &Env, script: &str, extra_env: &[(&str, &Path)]) -> Value {
    let (code, text, st) = run_status(e, script, extra_env);
    assert_eq!(code, Some(0), "ferrum failed: {text}");
    st
}

fn run_status(e: &Env, script: &str, extra_env: &[(&str, &Path)]) -> (Option<i32>, String, Value) {
    let sp = e.root.join("script.txt");
    let state = e.root.join("state-dump.json");
    let _ = std::fs::remove_file(&state);
    std::fs::write(&sp, format!("{script}\ndump-state {}\n", state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--size").arg("1440x900").arg("--script").arg(&sp);
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("FERRUM_COMPONENTS_DIR", &e.comps)
        .env("FERRUM_INSTALL_DIR", &e.install)
        .env("HOME", e.root.join("home"))
        .env("FERRUM_LOG", "warn")
        .env("FERRUM_TEST_COMPONENTS_MANIFEST", &e.manifest)
        .env_remove("FERRUM_TEST_GRAMMAR_SWAP")
        .env_remove("FERRUM_TEST_GRAMMAR_IO_FAIL")
        .env_remove("FERRUM_TEST_REMOVE_FAIL");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = common::output(&mut cmd);
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let st = std::fs::read_to_string(&state).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    (out.status.code(), text, st)
}

fn group_state(st: &Value) -> &Value {
    &st["components"]["grammars"][ID]
}

fn hashes(st: &Value) -> &Value {
    &st["components"]["grammarHashes"][ID]
}

fn tokens(st: &Value, i: usize) -> u64 {
    st["docs"][i]["syntax"]["tokens"].as_u64().unwrap_or_else(|| panic!("no /docs/{i}/syntax/tokens: {}", st["docs"]))
}

/// `(inode, path)` of every mapping of a grammar library in the editor's process.
#[cfg(target_os = "linux")]
fn mappings(st: &Value) -> Vec<(u64, String)> {
    st["components"]["grammarMappings"]
        .as_array()
        .unwrap_or_else(|| panic!("no /components/grammarMappings: {}", st["components"]))
        .iter()
        .map(|m| (m[0].as_u64().unwrap(), m[1].as_str().unwrap().to_string()))
        .collect()
}

#[cfg(target_os = "linux")]
fn inode(p: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).unwrap().ino()
}

const LOADED: &str = "wait-state 15000 /components/grammars/grammars-systems \"loaded\"";
const HIGHLIGHTED: &str = "wait-for 15000 /docs/0/syntax/tokens > 0";

#[test]
fn group_in_the_store_highlights() {
    let e = env();
    put(&e.stored(), &library());
    let st = run(&e, &format!("settle\n{}{LOADED}\n{HIGHLIGHTED}\nsettle", e.open("main.rs")), &[]);
    assert_eq!(group_state(&st), "loaded", "{}", st["components"]);
    assert!(tokens(&st, 0) > 0, "{}", st["docs"]);
    assert_eq!(hashes(&st), 1);
    #[cfg(target_os = "linux")]
    {
        let m = mappings(&st);
        assert!(!m.is_empty() && m.iter().all(|(ino, _)| *ino == inode(&e.stored())), "{m:?}");
    }
}

#[test]
fn missing_group_is_plain_text() {
    let e = env();
    let st = run(&e, &format!("settle\n{}wait-state 15000 /components/grammars/grammars-systems \"missing\"\nsettle", e.open("main.rs")), &[]);
    assert_eq!(group_state(&st), "missing", "{}", st["components"]);
    assert_eq!(tokens(&st, 0), 0);
    assert_eq!(hashes(&st), 0, "no file: nothing was hashed");
}

#[test]
fn tampered_library_is_refused_and_never_loaded() {
    let e = env();
    put(&e.stored(), &flipped(library()));
    let st = run(&e, &format!("settle\n{}wait-state 15000 /components/grammars/grammars-systems \"refused\"\nsettle", e.open("main.rs")), &[]);
    assert_eq!(group_state(&st), "refused", "{}", st["components"]);
    assert_eq!(tokens(&st, 0), 0);
    #[cfg(target_os = "linux")]
    assert_eq!(mappings(&st), Vec::<(u64, String)>::new(), "the refused file is not mapped");
}

/// A test hook (`FERRUM_TEST_GRAMMAR_SWAP`, scripted mode only) renames a damaged file over the
/// store's copy between the check and the load: what is loaded is the inode that was hashed, not
/// the file now at the path. (A change of the verified inode in place is not covered: only the
/// same user could make it, which is outside the model.)
#[cfg(target_os = "linux")]
#[test]
fn file_replaced_by_rename_after_the_check_is_not_the_one_loaded() {
    let e = env();
    put(&e.stored(), &library());
    let original = inode(&e.stored());
    let swap = e.comps.join(ID).join(VERSION).join("swap.so");
    put(&swap, &flipped(library()));
    let replacement = inode(&swap);
    let st = run(&e, &format!("settle\n{}{LOADED}\n{HIGHLIGHTED}\nsettle", e.open("main.rs")), &[("FERRUM_TEST_GRAMMAR_SWAP", &swap)]);
    assert!(!swap.exists(), "the hook ran: the damaged file is now at the store path");
    assert_eq!(inode(&e.stored()), replacement);
    assert_eq!(group_state(&st), "loaded", "{}", st["components"]);
    assert!(tokens(&st, 0) > 0);
    let m = mappings(&st);
    assert!(!m.is_empty(), "{m:?}");
    assert!(m.iter().all(|(ino, _)| *ino == original), "only the verified inode is mapped: {m:?} (original {original}, replacement {replacement})");
}

#[test]
fn refused_library_is_hashed_once() {
    let e = env();
    put(&e.stored(), &flipped(library()));
    let good = e.root.join("picked.so");
    put(&good, &library());
    let script = format!(
        "settle\n{}wait-state 15000 /components/grammars/grammars-systems \"refused\"\nsettle\nkey ctrl+end\ntype abcdefghijklmnopqrst\nsettle\n\
         assert-state /components/grammarHashes/grammars-systems 1\n\
         cmd ferrum.components.installFromFile\ndialog pick {}\nwait-for 10000 /notifications contains \"Installed: \"\n{LOADED}\n{HIGHLIGHTED}\nsettle",
        e.open("main.rs"),
        good.display()
    );
    let st = run(&e, &script, &[]);
    assert!(st["docs"][0]["text"].as_str().unwrap().contains("abcdefghijklmnopqrst"), "twenty characters typed: {}", st["docs"][0]);
    assert_eq!(group_state(&st), "loaded", "{}", st["components"]);
    assert_eq!(hashes(&st), 2, "once for the refusal, once after the install");
    assert!(tokens(&st, 0) > 0, "the open document is highlighted without reopening it");
}

#[test]
fn two_documents_load_the_group_once() {
    let e = env();
    put(&e.stored(), &library());
    let st = run(&e, &format!("settle\n{}{}{LOADED}\n{HIGHLIGHTED}\nwait-for 15000 /docs/1/syntax/tokens > 0\nsettle", e.open("main.rs"), e.open("lib.rs")), &[]);
    assert!(tokens(&st, 0) > 0 && tokens(&st, 1) > 0, "{}", st["docs"]);
    assert_eq!(hashes(&st), 1);
}

#[test]
fn damaged_install_copy_does_not_hide_the_store_copy() {
    let e = env();
    put(&e.in_install(), &flipped(library()));
    put(&e.stored(), &library());
    let st = run(&e, &format!("settle\n{}{LOADED}\n{HIGHLIGHTED}\nsettle", e.open("main.rs")), &[]);
    assert_eq!(group_state(&st), "loaded", "{}", st["components"]);
    assert_eq!(hashes(&st), 2, "the install directory's copy, then the store's");
    #[cfg(target_os = "linux")]
    assert!(mappings(&st).iter().all(|(ino, _)| *ino == inode(&e.stored())));
}

#[test]
fn loaded_group_serves_an_unmarked_thread() {
    let e = env();
    put(&e.stored(), &library());
    let st = run(
        &e,
        &format!("settle\n{}{LOADED}\n{HIGHLIGHTED}\ncmd workbench.test.grammarFromUi {{\"language\": \"go\"}}\nassert-state /components/grammarFromUi true\nsettle", e.open("main.rs")),
        &[],
    );
    assert_eq!(st["components"]["grammarFromUi"], true);
    assert_eq!(hashes(&st), 1);
}

#[test]
fn untried_group_is_loaded_for_an_unmarked_thread() {
    let e = env();
    put(&e.stored(), &library());
    let st = run(
        &e,
        &format!(
            "settle\nassert-state /components/grammars/grammars-systems \"untried\"\ncmd workbench.test.grammarFromUi {{\"language\": \"go\"}}\nassert-state /components/grammarFromUi false\n\
             {LOADED}\ncmd workbench.test.grammarFromUi {{\"language\": \"go\"}}\nassert-state /components/grammarFromUi true\nsettle"
        ),
        &[],
    );
    assert_eq!(group_state(&st), "loaded");
    assert_eq!(hashes(&st), 1, "one loader thread");
}

/// A store folder that is a link is never followed, even to a good library.
#[cfg(target_os = "linux")]
#[test]
fn library_behind_a_linked_folder_is_refused() {
    let e = env();
    let elsewhere = e.root.join("elsewhere");
    put(&elsewhere.join(file_name()), &library());
    std::fs::create_dir_all(e.comps.join(ID)).unwrap();
    std::os::unix::fs::symlink(&elsewhere, e.comps.join(ID).join(VERSION)).unwrap();
    let st = run(&e, &format!("settle\n{}wait-state 15000 /components/grammars/grammars-systems \"refused\"\nsettle", e.open("main.rs")), &[]);
    assert_eq!(group_state(&st), "refused", "{}", st["components"]);
    assert_eq!(hashes(&st), 0, "the file behind the link was never opened");
    assert_eq!(tokens(&st, 0), 0);
    assert_eq!(mappings(&st), Vec::<(u64, String)>::new());
}

/// A library others may write is never loaded, even when its bytes match.
#[cfg(target_os = "linux")]
#[test]
fn writable_library_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let e = env();
    put(&e.stored(), &library());
    std::fs::set_permissions(e.stored(), std::fs::Permissions::from_mode(0o666)).unwrap();
    let st = run(&e, &format!("settle\n{}wait-state 15000 /components/grammars/grammars-systems \"refused\"\nsettle", e.open("main.rs")), &[]);
    assert_eq!(group_state(&st), "refused", "{}", st["components"]);
    assert_eq!(tokens(&st, 0), 0);
    assert_eq!(mappings(&st), Vec::<(u64, String)>::new());
}

const DATA_LOADED: &str = "wait-state 15000 /components/grammars/grammars-data \"loaded\"";

/// Two groups loaded one after the other in one process: each gets its own library (the second
/// must not be handed the first one's, as `dlopen` of a reused `/proc/self/fd/N` name would).
#[test]
fn two_groups_load_one_after_the_other() {
    let e = env();
    put(&e.stored(), &library());
    put(&e.stored_of("grammars-data"), &library_of("grammars-data"));
    let st = run(
        &e,
        &format!("settle\n{}{LOADED}\n{HIGHLIGHTED}\nsettle\n{}{DATA_LOADED}\nwait-for 15000 /docs/1/syntax/tokens > 0\nsettle", e.open("main.rs"), e.open("data.json")),
        &[],
    );
    assert!(tokens(&st, 0) > 0 && tokens(&st, 1) > 0, "{}", st["docs"]);
    assert_eq!(st["components"]["grammars"]["grammars-data"], "loaded");
    assert_eq!(group_state(&st), "loaded");
    #[cfg(target_os = "linux")]
    {
        let m = mappings(&st);
        let inodes: std::collections::BTreeSet<u64> = m.iter().map(|(i, _)| *i).collect();
        assert_eq!(inodes, [inode(&e.stored()), inode(&e.stored_of("grammars-data"))].into_iter().collect(), "{m:?}");
    }
}

/// A Markdown document with a Rust fence loads Data, then Systems, in one parse on one worker.
#[test]
fn markdown_fence_loads_a_second_group() {
    let e = env();
    put(&e.stored(), &library());
    put(&e.stored_of("grammars-data"), &library_of("grammars-data"));
    let st = run(
        &e,
        &format!(
            "settle\n{}{DATA_LOADED}\n{LOADED}\n{HIGHLIGHTED}\nsettle\ncmd workbench.test.grammarFromUi {{\"language\": \"rust\"}}\nassert-state /components/grammarFromUi true\nsettle",
            e.open("README.md")
        ),
        &[],
    );
    assert_eq!(st["components"]["grammarFromUi"], true, "Rust's grammar comes from the Systems library");
    #[cfg(target_os = "linux")]
    {
        let m = mappings(&st);
        let inodes: std::collections::BTreeSet<u64> = m.iter().map(|(i, _)| *i).collect();
        assert_eq!(inodes, [inode(&e.stored()), inode(&e.stored_of("grammars-data"))].into_iter().collect(), "{m:?}");
    }
}

/// A store copy whose removal was deferred (`.pending-removal`) is not loaded; installing the
/// group again makes it loadable at once.
#[test]
fn store_copy_pending_removal_is_skipped_until_installed_again() {
    let e = env();
    put(&e.stored(), &library());
    std::fs::write(e.comps.join(".pending-removal"), format!("{ID}\t{VERSION}\n")).unwrap();
    let good = e.root.join("picked.so");
    put(&good, &library());
    let script = format!(
        "settle\n{}wait-state 15000 /components/grammars/grammars-systems \"missing\"\nsettle\nassert-state /components/grammarHashes/grammars-systems 0\n\
         cmd ferrum.components.installFromFile\ndialog pick {}\nwait-for 10000 /notifications contains \"Installed: \"\n{LOADED}\n{HIGHLIGHTED}\nsettle",
        e.open("main.rs"),
        good.display()
    );
    // The start-up retry cannot remove it (as when Windows has the library loaded): the record stays.
    let st = run(&e, &script, &[("FERRUM_TEST_REMOVE_FAIL", Path::new(ID))]);
    assert_eq!(group_state(&st), "loaded", "{}", st["components"]);
    assert!(tokens(&st, 0) > 0);
}

/// An open or read error that may pass (`VerifyError::Io`) is not kept as a refusal, but it is
/// not tried again on every parse either: a keystroke does not retry it. Opening a document of
/// the group does (a user-visible event starts a new attempt).
#[test]
fn transient_io_failure_is_tried_again_when_a_file_is_opened() {
    let e = env();
    put(&e.stored(), &library());
    let st = run(
        &e,
        &format!(
            "settle\n{}settle\nassert-state /components/grammars/grammars-systems \"untried\"\nassert-state /components/grammarIoFailures/grammars-systems 1\n\
             key ctrl+end\ntype x\nsettle\ntype y\nsettle\nassert-state /components/grammars/grammars-systems \"untried\"\nassert-state /components/grammarIoFailures/grammars-systems 1\n\
             {}{LOADED}\n{HIGHLIGHTED}\nwait-for 15000 /docs/1/syntax/tokens > 0\nsettle",
            e.open("main.rs"),
            e.open("lib.rs")
        ),
        &[("FERRUM_TEST_GRAMMAR_IO_FAIL", Path::new("1"))],
    );
    assert_eq!(group_state(&st), "loaded", "{}", st["components"]);
    assert_eq!(hashes(&st), 1, "the failed open hashed nothing");
    assert!(tokens(&st, 0) > 0, "the first document is highlighted too: {}", st["docs"]);
}

/// A failure that does not pass is not tried again by parses at all: many keystrokes, one try.
/// The group is not refused for good either (it is not "refused"): the next open tries again.
#[test]
fn io_failure_is_not_tried_again_on_every_parse() {
    let e = env();
    put(&e.stored(), &library());
    let mut script = format!("settle\n{}settle\nkey ctrl+end\n", e.open("main.rs"));
    for _ in 0..6 {
        script.push_str("type x\nsettle\n");
    }
    script.push_str("assert-state /components/grammarIoFailures/grammars-systems 1\n");
    script.push_str(&e.open("lib.rs"));
    script.push_str("wait-state 15000 /components/grammarIoFailures/grammars-systems 2\nsettle");
    let st = run(&e, &script, &[("FERRUM_TEST_GRAMMAR_IO_FAIL", Path::new("100"))]);
    assert_eq!(group_state(&st), "untried", "{}", st["components"]);
    assert_eq!(st["components"]["grammarIoFailures"][ID], 2, "one try per opened document: {}", st["components"]);
    assert_eq!(hashes(&st), 0);
}

/// The Extensions row of a group whose load failed this way says why and offers Retry, which
/// loads it (no document needs to be opened again).
#[test]
fn io_failure_is_tried_again_from_the_extensions_row() {
    let e = env();
    put(&e.stored(), &library());
    let row = "/extensions/rows/6";
    let st = run(
        &e,
        &format!(
            "settle\n{}settle\nassert-state /components/grammarIoFailures/grammars-systems 1\ncmd workbench.view.extensions\nwait-state 10000 /components/scans 1\nsettle\n\
             assert-state {row}/id \"grammars-systems\"\nassert-state {row}/buttons/0 \"Retry\"\nclick-at {row}/buttonRects/0\n{LOADED}\n{HIGHLIGHTED}\nsettle",
            e.open("main.rs")
        ),
        &[("FERRUM_TEST_GRAMMAR_IO_FAIL", Path::new("1"))],
    );
    assert_eq!(group_state(&st), "loaded", "{}", st["components"]);
    assert!(tokens(&st, 0) > 0);
}

/// A library that loaded but is refused afterwards (it lacks the group's expected export) keeps
/// its descriptor: the name `/proc/self/fd/N` it was loaded under is never given to another file,
/// so the next group is not handed that object by name.
#[test]
fn a_library_refused_after_loading_keeps_its_descriptor() {
    let e = env();
    // The Systems entry describes the Web library: it verifies and loads, then lacks Rust's export.
    let web = library_of("grammars-web");
    let mut tsv = std::fs::read_to_string(&e.manifest).unwrap();
    let mut h = Sha256::new();
    h.update(&web);
    let line = tsv.lines().find(|l| l.starts_with(&format!("{ID}\t"))).unwrap().to_string();
    tsv = tsv.replace(&line, &format!("{ID}\t{}\t{}\t{}", file_of(ID), web.len(), to_hex(&h.finish())));
    std::fs::write(&e.manifest, tsv).unwrap();
    put(&e.stored(), &web);
    put(&e.stored_of("grammars-data"), &library_of("grammars-data"));
    let st = run(
        &e,
        &format!("settle\n{}wait-state 15000 /components/grammars/grammars-systems \"refused\"\nsettle\n{}{DATA_LOADED}\nwait-for 15000 /docs/1/syntax/tokens > 0\nsettle", e.open("main.rs"), e.open("data.json")),
        &[],
    );
    assert_eq!(group_state(&st), "refused", "{}", st["components"]);
    assert_eq!(st["components"]["grammars"]["grammars-data"], "loaded", "{}", st["components"]);
    assert!(tokens(&st, 1) > 0, "{}", st["docs"]);
}

/// A load done by a syntax worker is signalled once, and the document that caused
/// it is not parsed a second time by the reload.
#[test]
fn worker_load_wakes_once_and_parses_once() {
    let e = env();
    put(&e.stored(), &library());
    let st = run(&e, &format!("settle\n{}{LOADED}\n{HIGHLIGHTED}\nsettle", e.open("main.rs")), &[]);
    assert_eq!(st["components"]["grammarWakes"], 1, "{}", st["components"]);
    assert_eq!(st["docs"][0]["syntax"]["parses"], 1, "{}", st["docs"][0]["syntax"]);
}
