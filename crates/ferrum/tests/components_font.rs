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
const VERSION: &str = env!("CARGO_PKG_VERSION");
const WARNING: &str = "symbols-font: the copy in the";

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
    let server = FakeRelease::start(vec![(format!("/v{VERSION}/{FILE}"), data)]).unwrap();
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
        .env("FERRUM_ROUTINES_OS_LOG", e.root.join("os.log"))
        .env("XDG_CONFIG_HOME", e.root.join("xdg-config"))
        .env("FERRUM_TEST_COMPONENTS_MANIFEST", &e.manifest)
        .env("FERRUM_LOG", "warn");
    let out = common::output(&mut cmd);
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "ferrum failed: {text}");
    let st = std::fs::read_to_string(&state).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    (text, st)
}

fn store_file(e: &Env) -> PathBuf {
    e.comps.join("symbols-font").join(VERSION).join(FILE)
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

// ---- nothing is fetched or loaded for a missing font at startup

/// The font is nowhere (not in the store, not in the install folder), every switch is on and a
/// folder is open: for two seconds there is no socket, no download, install or font thread, no
/// request to the release, and the symbols font stays absent (the editor draws without it until
/// the user asks for the download).
#[cfg(target_os = "linux")]
#[test]
fn a_missing_font_is_not_fetched_or_loaded_at_startup() {
    let e = env();
    let ws = e.root.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("a.txt"), "hello\n").unwrap();
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &ws, true).unwrap();
    let sp = e.root.join("script.txt");
    let state = e.root.join("state-dump.json");
    std::fs::write(&sp, format!("settle\nwait 2000\ndump-state {}\n", state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--size").arg("1440x900").arg("--script").arg(&sp).arg(&ws);
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("FERRUM_COMPONENTS_DIR", &e.comps)
        .env("FERRUM_INSTALL_DIR", &e.install)
        .env("HOME", e.root.join("home"))
        .env("FERRUM_ROUTINES_OS_LOG", e.root.join("os.log"))
        .env("XDG_CONFIG_HOME", e.root.join("xdg-config"))
        .env("FERRUM_TEST_COMPONENTS_MANIFEST", &e.manifest)
        .env("FERRUM_LOG", "warn");
    let out = common::output(&mut cmd);
    assert_eq!(out.status.code(), Some(0), "ferrum failed: {}", String::from_utf8_lossy(&out.stderr));
    let st: Value = serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap();
    for id in ["agents", "collaboration", "vault", "remote", "languageServers"] {
        assert_eq!(st["features"][id]["on"], Value::Bool(true), "{id}");
    }
    assert_eq!(st["components"]["manifest"], serde_json::json!(["symbols-font"]), "the component list reached the app");
    assert_eq!(st["fonts"]["symbols"], "none");
    assert_eq!(st["process"]["sockets"].as_u64(), Some(0), "a socket is open at startup");
    let names = st["process"]["threadNames"].to_string();
    for t in ["ferrum-download", "ferrum-components-font", "ferrum-components-install"] {
        assert!(!names.contains(t), "{t} runs at startup: {names}");
    }
    assert_eq!(e.server.hits(&format!("/v{VERSION}/{FILE}")), 0, "the release was asked for the missing font at startup");
    assert!(!store_file(&e).exists());
}

// ---- a link in the store is never followed, and a replaced file is checked again

/// The store's font file is a link to a valid font elsewhere: it is not loaded (a link could lead
/// anywhere); the same bytes as a plain file are used (the control).
#[cfg(unix)]
#[test]
fn symlinked_component_file_is_not_loaded() {
    let e = env();
    let real = e.root.join("real-font.ttf");
    put(&real, &font());
    let link = store_file(&e);
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let (_, st) = run(&e, "settle");
    assert_eq!(st["fonts"]["symbols"], "none", "a linked font file was loaded");
    // control: the same bytes as a plain file are used
    std::fs::remove_file(&link).unwrap();
    put(&link, &font());
    let (_, st) = run(&e, "settle");
    assert_eq!(st["fonts"]["symbols"], "component");
}

/// The font is installed, then the file in the store is replaced while Ferrum runs. The app does not
/// notice by itself; the first time the Extensions view looks (a scan hashes every file) the row says
/// "Damaged". Installing again then replaces the bad file by a fresh download: the row ends
/// "Installed", the bytes are good, and the release was asked twice.
#[test]
fn component_replaced_while_running_is_rechecked() {
    let e = env();
    let (a, b, store, bad) = (e.root.join("first.json"), e.root.join("second.json"), store_file(&e), flipped());
    let release = format!("/v{VERSION}/{FILE}");
    let sp = e.root.join("script.txt");
    let state = e.root.join("state-dump.json");
    // The script dumps once the font is in, then idles for a while; the test swaps the file inside
    // that window as soon as the dump appears. The script then opens the Extensions view (the scan
    // looks at the file again), dumps, asks for the install again and waits for the second scan,
    // which the end of the download starts.
    let script = format!(
        "settle\ncmd ferrum.components.install {{\"id\": \"symbols-font\", \"then\": \"addSymbolsFont\"}}\nwait-state 20000 /fonts/symbols \"component\"\nwait-state 5000 /components/jobs {{}}\ncmd notifications.clearAll\ndump-state {}\nwait 2500\ncmd workbench.view.extensions\nwait-state 10000 /components/scans 1\nsettle\ndump-state {}\ncmd ferrum.components.install {{\"id\": \"symbols-font\", \"then\": \"addSymbolsFont\"}}\nwait-state 20000 /components/scans 2\nwait-state 5000 /components/jobs {{}}\nsettle\ndump-state {}\n",
        a.display(),
        b.display(),
        state.display()
    );
    std::fs::write(&sp, script).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--size").arg("1440x900").arg("--script").arg(&sp);
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("FERRUM_COMPONENTS_DIR", &e.comps)
        .env("FERRUM_INSTALL_DIR", &e.install)
        .env("HOME", e.root.join("home"))
        .env("FERRUM_ROUTINES_OS_LOG", e.root.join("os.log"))
        .env("XDG_CONFIG_HOME", e.root.join("xdg-config"))
        .env("FERRUM_TEST_COMPONENTS_MANIFEST", &e.manifest)
        .env("FERRUM_LOG", "warn");
    let swapped = {
        let (a, store) = (a.clone(), store.clone());
        std::thread::spawn(move || {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while !a.exists() {
                if std::time::Instant::now() > until {
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            // The store keeps its files read-only: replace the entry, as another program could.
            std::fs::remove_file(&store).unwrap();
            std::fs::write(&store, &bad).unwrap();
            true
        })
    };
    let out = common::output(&mut cmd);
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "ferrum failed: {text}");
    assert!(swapped.join().unwrap(), "the first install never finished");
    let first: Value = serde_json::from_str(&std::fs::read_to_string(&a).unwrap()).unwrap();
    assert_eq!(first["fonts"]["symbols"], "component");
    let row = |st: &Value| st["extensions"]["rows"].as_array().unwrap().iter().find(|r| r["id"] == "symbols-font").cloned().unwrap_or_else(|| panic!("no row: {}", st["extensions"]));
    let second: Value = serde_json::from_str(&std::fs::read_to_string(&b).unwrap()).unwrap();
    assert_eq!(row(&second)["state"], "Damaged", "the replaced file is still trusted: {}", row(&second));
    let last: Value = serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap();
    assert_eq!(row(&last)["state"], "Installed", "{}", row(&last));
    assert_eq!(e.server.hits(&release), 2, "the install did not download again");
    assert_eq!(std::fs::read(&store).unwrap(), font(), "the bad file is still there");
}
