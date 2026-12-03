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

/// The file name of the Systems library for this platform, as the release names it.
fn file_name() -> String {
    let (os, ext) = if cfg!(windows) { ("windows", "dll") } else { ("linux", "so") };
    format!("ferrum-{ID}-{VERSION}-{os}-{}.{ext}", std::env::consts::ARCH)
}

/// The good library's bytes.
fn library() -> Vec<u8> {
    let p = pack().join(file_name());
    std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e} (is {VAR} the --out directory of scripts/build-grammars.sh?)", p.display()))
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
    let good = library();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let (cfg, comps, install, ws) = (root.join("cfg"), root.join("components"), root.join("install"), root.join("ws"));
    for d in [&cfg, &install, &ws, &root.join("home")] {
        std::fs::create_dir_all(d).unwrap();
    }
    let mut h = Sha256::new();
    h.update(&good);
    let manifest = root.join("components.tsv");
    std::fs::write(&manifest, format!("{ID}\t{}\t{}\t{}\n", file_name(), good.len(), to_hex(&h.finish()))).unwrap();
    std::fs::write(cfg.join("settings.json"), "{}").unwrap();
    std::fs::write(ws.join("main.rs"), "fn main() {\n    let x = 1;\n}\n").unwrap();
    std::fs::write(ws.join("lib.rs"), "pub struct S { a: u32 }\n").unwrap();
    Env { _dir: dir, root, cfg, comps, install, manifest, ws }
}

impl Env {
    fn stored(&self) -> PathBuf {
        self.comps.join(ID).join(VERSION).join(file_name())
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
        .env_remove("FERRUM_TEST_GRAMMAR_SWAP");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = common::output(&mut cmd);
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "ferrum failed: {text}");
    std::fs::read_to_string(&state).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null)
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
/// store's copy between the check and the load: what is loaded is the inode that was hashed.
#[cfg(target_os = "linux")]
#[test]
fn library_swapped_after_the_check_is_not_loaded() {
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
