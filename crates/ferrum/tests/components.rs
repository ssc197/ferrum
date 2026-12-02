//! The app side of the optional components: the
//! manifest built in (or the test override), the store root, downloads with a status item and a
//! cancel, and removal, on the real `ferrum` binary in scripted headless mode. Every download
//! goes to a `FakeRelease` on loopback; nothing here touches the network or the real user's data.

mod common;

use ferrum_components::fake_release::{FakeRelease, Fault};
use ferrum_components::hash::{Sha256, to_hex};
use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

const FILE: &str = "SymbolsNerdFontMono-Regular.ttf";
const URL_PATH: &str = "/v0.1.0/SymbolsNerdFontMono-Regular.ttf";

fn bytes() -> Vec<u8> {
    b"x".repeat(300_000)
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
    let data = bytes();
    let mut h = Sha256::new();
    h.update(&data);
    let manifest = root.join("components.tsv");
    std::fs::write(&manifest, format!("symbols-font\t{FILE}\t{}\t{}\n", data.len(), to_hex(&h.finish()))).unwrap();
    let server = FakeRelease::start(vec![(URL_PATH.to_string(), data)]).unwrap();
    std::fs::write(cfg.join("settings.json"), format!("{{\"ferrum.components.source\": \"{}\"}}", server.origin())).unwrap();
    Env { _dir: dir, root, cfg, comps, install, manifest, server }
}

/// Runs `script` headlessly; `with_manifest` passes the test manifest override.
fn run_with(e: &Env, script: &str, with_manifest: bool) -> (i32, String, Value) {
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
        .env("FERRUM_LOG", "warn");
    if with_manifest {
        cmd.env("FERRUM_TEST_COMPONENTS_MANIFEST", &e.manifest);
    } else {
        cmd.env_remove("FERRUM_TEST_COMPONENTS_MANIFEST");
    }
    let out = common::output(&mut cmd);
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let st = std::fs::read_to_string(&state).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), text, st)
}

fn run(e: &Env, script: &str) -> Value {
    let (code, out, st) = run_with(e, script, true);
    assert_eq!(code, 0, "ferrum failed: {out}");
    st
}

fn stored(e: &Env) -> PathBuf {
    e.comps.join("symbols-font").join("0.1.0").join(FILE)
}

fn notified(st: &Value, text: &str) -> bool {
    st["notifications"].as_array().unwrap().iter().any(|n| n.as_str() == Some(text))
}

#[test]
fn install_downloads_and_dumps_installed() {
    let e = env();
    let st = run(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"symbols-font\"}\nwait-state /components/installed/symbols-font \"downloaded\"\nsettle",
    );
    assert_eq!(std::fs::read(stored(&e)).unwrap(), bytes());
    assert_eq!(st["timers"], serde_json::json!([]), "{}", st["timers"]);
    assert_eq!(st["components"]["jobs"], serde_json::json!({}));
    assert_eq!(st["components"]["manifest"], serde_json::json!(["symbols-font"]));
    assert_eq!(st["components"]["storeRoot"], e.comps.display().to_string());
}

#[test]
fn tampered_download_shows_the_exact_message() {
    let e = env();
    e.server.set_fault(URL_PATH, Some(Fault::Tamper));
    let st = run(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"symbols-font\"}\nwait-for 10000 /notifications contains \"The download did not match the expected checksum. Nothing was installed.\"\nsettle",
    );
    assert!(notified(&st, "The download did not match the expected checksum. Nothing was installed."), "{}", st["notifications"]);
    assert_eq!(st["components"]["installed"]["symbols-font"], Value::Null);
    assert_eq!(st["components"]["lastError"][0], "symbols-font");
    assert!(!stored(&e).exists());
}

#[test]
fn cancel_stops_the_download() {
    let e = env();
    e.server.set_fault(URL_PATH, Some(Fault::Stall));
    // The toast comes from `Job::cancel` at once: the 5 s caps never wait for the 120 s stall timeout.
    let st = run(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"symbols-font\"}\nwait-for 5000 /components/jobs/symbols-font/done > 0\ncmd ferrum.components.cancel {\"id\": \"symbols-font\"}\nwait-for 5000 /notifications contains \"The download was cancelled.\"\nwait-state 5000 /components/jobs {}",
    );
    assert!(notified(&st, "The download was cancelled."), "{}", st["notifications"]);
    assert_eq!(st["components"]["jobs"], serde_json::json!({}));
    assert_eq!(st["components"]["installed"]["symbols-font"], Value::Null);
}

#[test]
fn status_item_shows_progress_and_goes_away() {
    let e = env();
    e.server.set_fault(URL_PATH, Some(Fault::Stall));
    let st = run(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"symbols-font\"}\nwait-for 5000 /components/jobs/symbols-font/done > 0\nwait-for 5000 /statusById/status.components contains \"Downloading Nerd Font symbols\"\ncmd ferrum.components.cancel {\"id\": \"symbols-font\"}\nwait-state 5000 /components/jobs {}\nsettle",
    );
    assert!(st["statusRects"].get("status.components").is_none(), "{}", st["statusRects"]);
    assert!(st["statusById"].get("status.components").is_none());
}

#[test]
fn status_item_is_in_the_status_rects_while_stalled() {
    let e = env();
    e.server.set_fault(URL_PATH, Some(Fault::Stall));
    let st = run(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"symbols-font\"}\nwait-for 5000 /components/jobs/symbols-font/done > 0\nsettle",
    );
    assert!(st["statusRects"].get("status.components").is_some(), "{}", st["statusRects"]);
    assert_eq!(st["statusTooltips"]["status.components"], "Click to cancel");
}

#[test]
fn remove_deletes_the_component() {
    let e = env();
    let st = run(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"symbols-font\"}\nwait-state /components/installed/symbols-font \"downloaded\"\ncmd ferrum.components.remove {\"id\": \"symbols-font\"}\nwait-state 10000 /components/installed/symbols-font null\nsettle",
    );
    assert_eq!(st["components"]["installed"]["symbols-font"], Value::Null);
    assert!(!e.comps.join("symbols-font").exists(), "the component's directory is gone");
    assert_eq!(st["timers"], serde_json::json!([]));
}

/// This test binary is built without `FERRUM_COMPONENTS_MANIFEST`; with it set the embedded
/// list is not empty and the test has nothing to prove.
#[test]
fn no_manifest_means_no_download() {
    if !ferrum_components::manifest::parse_tsv(ferrum::components::MANIFEST_TSV).map(|m| m.is_empty()).unwrap_or(false) {
        eprintln!("skipped: this build has a component list (FERRUM_COMPONENTS_MANIFEST was set)");
        return;
    }
    let e = env();
    let (code, out, st) = run_with(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"symbols-font\"}\nwait-for 5000 /notifications contains \"This build of Ferrum has no component list: nothing can be downloaded.\"",
        false,
    );
    assert_eq!(code, 0, "{out}");
    assert!(notified(&st, "This build of Ferrum has no component list: nothing can be downloaded."), "{}", st["notifications"]);
    assert_eq!(e.server.hits(URL_PATH), 0);
    assert_eq!(st["components"]["manifest"], serde_json::json!([]));
}
