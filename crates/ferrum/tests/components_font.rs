//! The symbols font as a component: without the bundled
//! font the editor takes it from the install directory or the store, verified against the built-in
//! list, and adds it live after a download. Built only with `--no-default-features --features gpu`
//! (the default build has the font inside the binary). Every download goes to a `FakeRelease` on
//! loopback; nothing here touches the network or the real user's data.
#![cfg(not(feature = "bundled-symbols-font"))]

mod common;

use ferrum_components::fake_release::FakeRelease;
use ferrum_components::hash::{Sha256, to_hex};
use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

const FILE: &str = "SymbolsNerdFontMono-Regular.ttf";
const URL_PATH: &str = "/v0.1.0/SymbolsNerdFontMono-Regular.ttf";
const WARNING: &str = "symbols-font: The download did not match";

fn font() -> Vec<u8> {
    std::fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ferrum-gfx/fonts").join(FILE)).expect("the symbols font file")
}

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    cfg: PathBuf,
    comps: PathBuf,
    install: PathBuf,
    manifest: PathBuf,
    server: FakeRelease,
}

fn env() -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let (cfg, comps, install) = (root.join("cfg"), root.join("components"), root.join("install"));
    for d in [&cfg, &install, &root.join("home")] {
        std::fs::create_dir_all(d).unwrap();
    }
    let data = font();
    let mut h = Sha256::new();
    h.update(&data);
    let manifest = root.join("components.tsv");
    std::fs::write(&manifest, format!("symbols-font\t{FILE}\t{}\t{}\n", data.len(), to_hex(&h.finish()))).unwrap();
    let server = FakeRelease::start(vec![(URL_PATH.to_string(), data)]).unwrap();
    std::fs::write(cfg.join("settings.json"), format!("{{\"ferrum.components.source\": \"{}\"}}", server.origin())).unwrap();
    Env { _dir: dir, root, cfg, comps, install, manifest, server }
}

fn run(e: &Env, script: &str) -> (String, Value) {
    let sp = e.root.join("script.txt");
    let state = e.root.join("state-dump.json");
    std::fs::write(&sp, format!("{script}\ndump-state {}\n", state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--size").arg("1440x900").arg("--script").arg(&sp);
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("FERRUM_COMPONENTS_DIR", &e.comps)
        .env("FERRUM_INSTALL_DIR", &e.install)
        .env("HOME", e.root.join("home"))
        .env("FERRUM_TEST_COMPONENTS_MANIFEST", &e.manifest)
        .env("FERRUM_LOG", "warn");
    let out = common::output(&mut cmd);
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "ferrum failed: {text}");
    let st = std::fs::read_to_string(&state).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    (text, st)
}

fn store_file(e: &Env) -> PathBuf {
    e.comps.join("symbols-font").join("0.1.0").join(FILE)
}

fn install_file(e: &Env) -> PathBuf {
    e.install.join("components").join("symbols-font").join(FILE)
}

fn put(path: &PathBuf, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn flipped() -> Vec<u8> {
    let mut b = font();
    let mid = b.len() / 2;
    b[mid] ^= 1;
    b
}

#[test]
fn font_component_in_the_store_is_used() {
    let e = env();
    put(&store_file(&e), &font());
    let (_, st) = run(&e, "settle");
    assert_eq!(st["fonts"]["symbols"], "component");
}

#[test]
fn tampered_font_is_not_loaded() {
    let e = env();
    put(&store_file(&e), &flipped());
    let (text, st) = run(&e, "settle");
    assert_eq!(st["fonts"]["symbols"], "none");
    assert!(text.contains(WARNING), "{text}");
    assert!(!text.contains(&String::from_utf8_lossy(&font()[100..140]).to_string()), "file contents in the log");
}

#[test]
fn installing_the_font_adds_it_live() {
    let e = env();
    let (_, st) = run(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"symbols-font\", \"then\": \"addSymbolsFont\"}\nwait-state 20000 /fonts/symbols \"component\"\nsettle",
    );
    assert_eq!(st["fonts"]["symbols"], "component");
    assert!(store_file(&e).exists());
    assert_eq!(st["timers"], serde_json::json!([]), "{}", st["timers"]);
    let _ = &e.server;
}

#[test]
fn damaged_install_copy_does_not_hide_the_store_copy() {
    let e = env();
    put(&install_file(&e), &flipped());
    put(&store_file(&e), &font());
    let (text, st) = run(&e, "settle");
    assert_eq!(st["fonts"]["symbols"], "component");
    assert_eq!(text.matches(WARNING).count(), 1, "{text}");
}
