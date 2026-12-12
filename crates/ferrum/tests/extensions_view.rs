//! The Extensions side bar view and its Built-in section,
//! on the real `ferrum` binary in scripted headless mode, with every directory a temporary one.
//! A test that needs a row for the symbols font or a grammar group runs only in a build that does not
//! carry it inside (scripts/check-feature-builds.sh runs this file in the shipped Linux configuration).
#![cfg_attr(any(feature = "bundled-symbols-font", feature = "bundled-grammars"), allow(dead_code, unused_imports))]

mod common;

use serde_json::Value;
use std::process::Command;

/// Run `body` (a script) with the user settings `settings`; returns the exit code with stderr, and
/// the final state.
fn run(settings: &str, body: &str, render: Option<&std::path::Path>) -> ((Option<i32>, String), Value) {
    run_in(settings, body, render, false)
}

/// [`run`], optionally with a trusted folder as the argument (`$WS` in the script is not needed).
fn run_in(settings: &str, body: &str, render: Option<&std::path::Path>, folder: bool) -> ((Option<i32>, String), Value) {
    let (status, st, _) = run_full(settings, body, render, folder);
    (status, st)
}

/// [`run_in`] that also returns the user `settings.json` as the run left it.
fn run_full(settings: &str, body: &str, render: Option<&std::path::Path>, folder: bool) -> ((Option<i32>, String), Value, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let (cfg, install) = (root.join("cfg"), root.join("install"));
    for d in [&cfg, &install, &root.join("home")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(cfg.join("settings.json"), settings).unwrap();
    let state = root.join("state-dump.json");
    let script = root.join("script.txt");
    std::fs::write(&script, format!("{body}\ndump-state {}\n", state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--size").arg("1440x900").arg("--script").arg(&script);
    if folder {
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("a.txt"), "first\n").unwrap();
        ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, true).unwrap();
        cmd.arg(&ws);
    }
    match render {
        Some(p) => cmd.arg("--screenshot").arg(p),
        None => cmd.arg("--no-render"),
    };
    cmd.env("FERRUM_CONFIG_DIR", &cfg)
        .env("FERRUM_STATE_DIR", cfg.join("state"))
        .env("FERRUM_COMPONENTS_DIR", root.join("components"))
        .env("FERRUM_INSTALL_DIR", &install)
        .env("HOME", root.join("home"))
        .env("FERRUM_ROUTINES_OS_LOG", root.join("os.log"))
        .env("XDG_CONFIG_HOME", root.join("xdg-config"))
        .env("FERRUM_LOG", "warn")
        .env_remove("FERRUM_TEST_COMPONENTS_MANIFEST");
    let out = common::output(&mut cmd);
    let status = (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned());
    let st = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let file = std::fs::read_to_string(cfg.join("settings.json")).unwrap_or_default();
    (status, st, file)
}

fn run_ok(body: &str) -> Value {
    let ((code, err), st) = run("{}", body, None);
    assert_eq!(code, Some(0), "ferrum failed: {err}");
    st
}

fn rows(st: &Value) -> &Vec<Value> {
    st["extensions"]["rows"].as_array().unwrap_or_else(|| panic!("no rows: {}", st["extensions"]))
}

#[test]
fn view_lists_the_six_features() {
    let st = run_ok("cmd workbench.view.extensions\nsettle");
    let rows = rows(&st);
    let want: Vec<&str> = if ferrum::features::VAULT_SWITCH_BUILT { vec!["agents", "terminalAgents", "collaboration", "vault", "remote", "languageServers"] } else { vec!["agents", "terminalAgents", "collaboration", "remote", "languageServers"] };
    let ids: Vec<&str> = rows.iter().filter(|r| r["kind"] == "feature").map(|r| r["id"].as_str().unwrap()).collect();
    assert_eq!(ids, want, "{rows:?}");
    // the features come first, in `Feature::ALL` order, each with a state, a size and one button
    for r in rows.iter().take(want.len()) {
        assert_eq!(r["state"], "Enabled", "{r}");
        assert_eq!(r["buttons"], serde_json::json!(["Disable"]), "{r}");
        // ("under 0.1 MB" until its code is built and measured)
        assert!(r["size"].as_str().unwrap().starts_with("about ") || (r["id"] == "terminalAgents" && r["size"] == "under 0.1 MB"), "{r}");
        assert_eq!(r["rect"].as_array().unwrap().len(), 4, "{r}");
    }
    assert!(!ids.contains(&"connections"));
    assert_eq!(rows[0]["title"], "Agents");
    assert_eq!(rows[0]["size"], "about 4.2 MB");
    // Terminal agents right under Agents
    assert_eq!((rows[1]["id"].clone(), rows[1]["title"].clone()), (serde_json::json!("terminalAgents"), serde_json::json!("Terminal in chat")));
    assert_eq!(st["sidebarActive"], "workbench.view.extensions");
}

/// Agents off: the Terminal agents row reads "Needs Agents", its button is disabled (a click on it
/// changes nothing), and the note, the tooltip and the accessible name say why. Agents on: an
/// ordinary row.
#[test]
fn the_terminal_agents_row_needs_agents() {
    let need = ferrum::features::TERMINAL_AGENTS_NEED_AGENTS;
    let settings = r#"{"ferrum.features.agents": false}"#;
    let click = "cmd workbench.view.extensions\nsettle\nclick-at /extensions/rows/1/buttonRects/0\nsettle";
    let ((code, err), st, file) = run_full(settings, click, None, false);
    assert_eq!(code, Some(0), "{err}");
    let r = &rows(&st)[1];
    assert_eq!(r["id"], "terminalAgents", "{r}");
    assert_eq!(r["state"], "Needs Agents", "{r}");
    assert_eq!(r["buttonEnabled"], false, "{r}");
    assert_eq!((r["note"].clone(), r["tooltip"].clone()), (serde_json::json!(need), serde_json::json!(need)), "{r}");
    assert!(r["accessibleName"].as_str().unwrap().contains(need), "{r}");
    assert_eq!(file, settings, "the click changed nothing");
    assert_eq!((st["features"]["terminalAgents"]["on"].clone(), st["features"]["terminalAgents"]["own"].clone()), (serde_json::json!(false), serde_json::json!(true)));
    // the tooltip shows when the pointer rests on the button
    let hover = "cmd workbench.view.extensions\nsettle\nmove-to /extensions/rows/1/buttonRects/0\nadvance 1500\nsettle";
    let ((code, err), st) = run(settings, hover, None);
    assert_eq!(code, Some(0), "{err}");
    assert!(st["tooltip"].to_string().contains(need), "{}", st["tooltip"]);
    // Agents on: an ordinary row, and its button switches its own key
    let ((code, err), st, file) = run_full("{}", click, None, false);
    assert_eq!(code, Some(0), "{err}");
    let r = &rows(&st)[1];
    assert_eq!((r["state"].clone(), r["note"].clone(), r["buttonEnabled"].clone()), (serde_json::json!("Disabled"), Value::Null, serde_json::json!(true)), "{r}");
    assert_eq!(r["accessibleName"], "Enable Terminal in chat", "{r}");
    assert_eq!(serde_json::from_str::<Value>(&file).unwrap()["ferrum.features.terminalAgents"], false, "{file}");
    assert_eq!(st["features"]["agents"]["on"], true);
}

/// Every size of the row goes through the metrics: at zoom 2 the row and its button are larger
/// than at zoom 0.
#[test]
fn the_row_is_painted_through_the_metrics() {
    let at = |zoom: i32| {
        let ((code, err), st) = run(&format!(r#"{{"window.zoomLevel": {zoom}, "ferrum.features.agents": false}}"#), "cmd workbench.view.extensions\nsettle", None);
        assert_eq!(code, Some(0), "{err}");
        let r = rows(&st)[1].clone();
        assert_eq!(r["id"], "terminalAgents");
        let f = |v: &Value, i: usize| v.as_array().unwrap()[i].as_f64().unwrap();
        (f(&r["rect"], 3), f(&r["buttonRects"][0], 2), f(&r["buttonRects"][0], 3))
    };
    let (h0, bw0, bh0) = at(0);
    let (h2, bw2, bh2) = at(2);
    assert!(h2 > h0 * 1.2 && bw2 > bw0 * 1.2 && bh2 > bh0 * 1.2, "zoom 0: {h0} {bw0} {bh0}; zoom 2: {h2} {bw2} {bh2}");
}

#[test]
fn a_switched_off_feature_reads_disabled_with_enable() {
    let ((code, err), st) = run(r#"{"ferrum.features.remote": false}"#, "cmd workbench.view.extensions\nsettle", None);
    assert_eq!(code, Some(0), "{err}");
    let r = rows(&st).iter().find(|r| r["id"] == "remote").unwrap();
    assert_eq!(r["state"], "Disabled", "{r}");
    assert_eq!(r["buttons"], serde_json::json!(["Enable"]), "{r}");
}

/// Vault does not need Agents: with Agents off its row is an ordinary one (no note), its button
/// works and writes Vault's own key.
#[test]
fn the_vault_row_does_not_need_agents() {
    let click = "cmd workbench.view.extensions\nsettle\nclick-at /extensions/rows/3/buttonRects/0\nsettle";
    let ((code, err), st, file) = run_full(r#"{"ferrum.features.agents": false, "ferrum.features.vault": false}"#, click, None, false);
    assert_eq!(code, Some(0), "{err}");
    let r = &rows(&st)[3];
    assert_eq!(r["id"], "vault", "{r}");
    assert_eq!(r["state"], "Enabled", "the click turned it on: {r}");
    assert_eq!(r["note"], Value::Null, "{r}");
    assert_eq!(r["buttonEnabled"], true, "{r}");
    assert_eq!(st["features"]["agents"]["on"], false);
    assert_eq!(serde_json::from_str::<Value>(&file).unwrap()["ferrum.features.vault"], true, "{file}");
    // Vault's own key on, Agents off: Enabled
    let ((code, err), st, _) = run_full(r#"{"ferrum.features.agents": false, "ferrum.features.vault": true}"#, "cmd workbench.view.extensions\nsettle", None, false);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(rows(&st)[3]["state"], "Enabled");
    assert_eq!(rows(&st)[3]["note"], Value::Null);
    // Agents on: an ordinary row
    let st = run_ok("cmd workbench.view.extensions\nsettle");
    let r = &rows(&st)[3];
    assert_eq!((r["state"].clone(), r["note"].clone(), r["buttonEnabled"].clone()), (serde_json::json!("Enabled"), Value::Null, serde_json::json!(true)), "{r}");
    assert_eq!(r["buttons"], serde_json::json!(["Disable"]));
}

/// The Vault button turns Vault off and on again (Agents untouched).
#[test]
fn the_vault_button_switches_vault_only() {
    let st = run_ok("cmd workbench.view.extensions\nsettle\nclick-at /extensions/rows/3/buttonRects/0\nsettle");
    assert_eq!(st["features"]["vault"]["on"], false, "{}", st["features"]);
    assert_eq!(st["features"]["agents"]["on"], true);
    assert_eq!(rows(&st)[3]["state"], "Disabled");
    assert_eq!(rows(&st)[3]["note"], Value::Null, "Agents is on: no note");
    assert_eq!(rows(&st)[3]["buttons"], serde_json::json!(["Enable"]));
}

#[test]
fn disable_button_turns_collaboration_off() {
    let st = run_ok("cmd workbench.view.extensions\nsettle\nclick-at /extensions/rows/2/buttonRects/0\nsettle");
    assert_eq!(st["features"]["collaboration"]["on"], false, "{}", st["features"]);
    let r = &rows(&st)[2];
    assert_eq!(r["id"], "collaboration");
    assert_eq!(r["state"], "Disabled", "{r}");
    assert_eq!(r["buttons"], serde_json::json!(["Enable"]), "{r}");
}

#[test]
fn show_builtin_command_opens_the_view() {
    let st = run_ok("cmd workbench.extensions.action.showBuiltinExtensions\nsettle");
    assert_eq!(st["sidebarActive"], "workbench.view.extensions");
    assert_eq!(st["focus"], "sidebar");
    let st = run_ok("cmd ferrum.features.show\nsettle");
    assert_eq!(st["sidebarActive"], "workbench.view.extensions");
}

#[test]
fn ctrl_shift_x_opens_the_view() {
    let st = run_ok("key ctrl+shift+x\nsettle");
    assert_eq!(st["sidebarActive"], "workbench.view.extensions");
    assert_eq!(st["focus"], "sidebar");
}

#[test]
fn keyboard_enter_toggles() {
    let st = run_ok("cmd workbench.view.extensions\nsettle\nkey down\nkey down\nkey enter\nsettle");
    assert_eq!(st["features"]["collaboration"]["on"], false, "{}", st["features"]);
    assert_eq!(st["features"]["agents"]["on"], true);
    // Enter on the same row again turns it back on
    let st = run_ok("cmd workbench.view.extensions\nsettle\nkey down\nkey down\nkey enter\nsettle\nkey enter\nsettle");
    assert_eq!(st["features"]["collaboration"]["on"], true, "{}", st["features"]);
    assert_eq!(rows(&st)[2]["state"], "Enabled");
}

/// The buttons go through `features::set`: with a session in use the question comes first and nothing
/// changes until it is answered.
#[test]
fn disable_asks_first_when_the_feature_is_in_use() {
    let ((code, err), st) = run_in(
        r#"{"ferrum.collab.listen": "loopback"}"#,
        "settle\ncmd workbench.test.featureEntry {\"feature\": \"collaboration\"}\nwait-state 10000 /collab/role \"host\"\ncmd workbench.view.extensions\nsettle\nclick-at /extensions/rows/2/buttonRects/0\nwait-for 5000 /modal != null",
        None,
        true,
    );
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(st["modal"]["message"], "End the collaboration session to turn Collaboration off?", "{}", st["modal"]);
    assert_eq!(st["features"]["collaboration"]["on"], true);
    assert_eq!(st["collab"]["role"], "host", "{}", st["collab"]);
}

#[test]
fn showing_the_view_arms_no_timer() {
    // No timing step: the scan answered (`scans` is 1) and the window settled.
    let st = run_ok("cmd workbench.view.extensions\nwait-state 10000 /components/scans 1\nsettle");
    assert_eq!(st["timers"], serde_json::json!([]), "{}", st["timers"]);
}

/// `FERRUM_SHOTS=<dir> cargo test -p ferrum --test extensions_view -- --ignored screenshots`
#[test]
#[ignore]
fn screenshots() {
    let dir = std::path::PathBuf::from(std::env::var("FERRUM_SHOTS").unwrap_or_else(|_| "/tmp/ferrum-extensions-shots".into()));
    std::fs::create_dir_all(&dir).unwrap();
    for theme in ["Default Dark Modern", "Default Light Modern"] {
        let tag = if theme.contains("Dark") { "dark" } else { "light" };
        let settings = format!(r#"{{"workbench.colorTheme": "{theme}", "ferrum.features.remote": false}}"#);
        let body = format!(
            "cmd workbench.view.extensions\nsettle\nshot {a}\nkey down\nkey down\nsettle\nshot {b}\n",
            a = dir.join(format!("extensions-{tag}.png")).display(),
            b = dir.join(format!("extensions-{tag}-focus.png")).display()
        );
        let ((code, err), _) = run(&settings, &body, Some(&dir.join("unused.png")));
        assert_eq!(code, Some(0), "{err}");
    }
}

// ---------------------------------------------------------------------------------------------
// Component rows, Install from File or Folder, removal of older versions. Every test runs
// on a manifest of two test components, a temporary store and install directory, and (where a
// download happens) a `FakeRelease` on loopback.

use ferrum_components::fake_release::{FakeRelease, Fault};
use ferrum_components::hash::{Sha256, to_hex};
use std::path::{Path, PathBuf};

const FONT: &str = "SymbolsNerdFontMono-Regular.ttf";
// A grammar file of this platform (any other is never offered: components::grammars).
#[cfg(all(not(windows), target_arch = "x86_64"))]
const GRAMMAR: &str = concat!("ferrum-grammars-web-", env!("CARGO_PKG_VERSION"), "-linux-x86_64.so");
#[cfg(all(not(windows), target_arch = "aarch64"))]
const GRAMMAR: &str = concat!("ferrum-grammars-web-", env!("CARGO_PKG_VERSION"), "-linux-aarch64.so");
#[cfg(all(windows, target_arch = "x86_64"))]
const GRAMMAR: &str = concat!("ferrum-grammars-web-", env!("CARGO_PKG_VERSION"), "-windows-x86_64.dll");
#[cfg(all(windows, target_arch = "aarch64"))]
const GRAMMAR: &str = concat!("ferrum-grammars-web-", env!("CARGO_PKG_VERSION"), "-windows-aarch64.dll");
const FONT_URL: &str = concat!("/v", env!("CARGO_PKG_VERSION"), "/SymbolsNerdFontMono-Regular.ttf");
/// This build's version (the store's version folder).
const VER: &str = env!("CARGO_PKG_VERSION");

fn font_bytes() -> Vec<u8> {
    b"x".repeat(300_000)
}

fn grammar_bytes() -> Vec<u8> {
    b"y".repeat(400_000)
}

struct CEnv {
    _dir: tempfile::TempDir,
    root: PathBuf,
    cfg: PathBuf,
    comps: PathBuf,
    install: PathBuf,
    manifest: PathBuf,
    server: Option<FakeRelease>,
}

fn cenv(server: bool) -> CEnv {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let (cfg, comps, install) = (root.join("cfg"), root.join("components"), root.join("install"));
    for d in [&cfg, &install, &root.join("home")] {
        std::fs::create_dir_all(d).unwrap();
    }
    let (a, b) = (font_bytes(), grammar_bytes());
    let hex = |d: &[u8]| {
        let mut h = Sha256::new();
        h.update(d);
        to_hex(&h.finish())
    };
    let manifest = root.join("components.tsv");
    std::fs::write(&manifest, format!("symbols-font\t{FONT}\t{}\t{}\ngrammars-web\t{GRAMMAR}\t{}\t{}\n", a.len(), hex(&a), b.len(), hex(&b))).unwrap();
    let server = server.then(|| FakeRelease::start(vec![(FONT_URL.to_string(), a)]).unwrap());
    let settings = match &server {
        Some(s) => format!("{{\"ferrum.components.source\": \"{}\"}}", s.origin()),
        None => "{}".to_string(),
    };
    std::fs::write(cfg.join("settings.json"), settings).unwrap();
    CEnv { _dir: dir, root, cfg, comps, install, manifest, server }
}

/// Runs `body` on a window of `size`; `extra_env` are added to the environment.
fn crun(e: &CEnv, body: &str, size: &str, manifest: bool, extra_env: &[(&str, &str)]) -> ((Option<i32>, String), Value) {
    let state = e.root.join("state-dump.json");
    let _ = std::fs::remove_file(&state);
    let script = e.root.join("script.txt");
    std::fs::write(&script, format!("{body}\ndump-state {}\n", state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--size").arg(size).arg("--script").arg(&script);
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("FERRUM_COMPONENTS_DIR", &e.comps)
        .env("FERRUM_INSTALL_DIR", &e.install)
        .env("HOME", e.root.join("home"))
        .env("FERRUM_ROUTINES_OS_LOG", e.root.join("os.log"))
        .env("XDG_CONFIG_HOME", e.root.join("xdg-config"))
        .env("FERRUM_LOG", "warn")
        .env_remove("FERRUM_TEST_REMOVE_FAIL");
    if manifest {
        cmd.env("FERRUM_TEST_COMPONENTS_MANIFEST", &e.manifest);
    } else {
        cmd.env_remove("FERRUM_TEST_COMPONENTS_MANIFEST");
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = common::output(&mut cmd);
    let status = (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned());
    let st = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    (status, st)
}

fn cok(e: &CEnv, body: &str) -> Value {
    let ((code, err), st) = crun(e, body, "1440x900", true, &[]);
    assert_eq!(code, Some(0), "ferrum failed: {err}");
    st
}

/// The view shown and its first scan done: the rows are there.
const OPEN: &str = "cmd workbench.view.extensions\nwait-state 10000 /components/scans 1\nsettle";

fn n_features() -> usize {
    if ferrum::features::VAULT_SWITCH_BUILT { 6 } else { 5 }
}

fn component<'a>(st: &'a Value, id: &str) -> &'a Value {
    rows(st).iter().find(|r| r["id"] == id).unwrap_or_else(|| panic!("no row {id}: {}", st["extensions"]))
}

fn stored_file(e: &CEnv, id: &str, version: &str, file: &str) -> PathBuf {
    e.comps.join(id).join(version).join(file)
}

fn put(path: &Path, data: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, data).unwrap();
}

fn flipped(mut d: Vec<u8>) -> Vec<u8> {
    d[10] ^= 1;
    d
}

fn has_toast(st: &Value, needle: &str) -> bool {
    st["notifications"].as_array().unwrap().iter().any(|n| n.as_str().is_some_and(|s| s.contains(needle)))
}

// needs a row for a component this build would carry inside
#[cfg(not(any(feature = "bundled-symbols-font", feature = "bundled-grammars")))]
#[test]
fn rows_are_computed_off_the_ui_thread() {
    let e = cenv(false);
    put(&stored_file(&e, "symbols-font", VER, FONT), &flipped(font_bytes()));
    // The scan lives for microseconds: the test never looks for its thread. Its own `debug_assert`
    // on the thread name proves where it ran (a scan on the UI thread would abort the window).
    let st = cok(&e, &format!("{OPEN}\nwait-state /components/scans 1"));
    assert_eq!(st["components"]["scans"], 1);
    let r = component(&st, "symbols-font");
    assert_eq!(r["kind"], "component", "{r}");
    assert_eq!(r["state"], "Damaged", "{r}");
    assert_eq!(r["buttons"], serde_json::json!(["Install"]), "{r}");
    let g = component(&st, "grammars-web");
    assert_eq!(g["state"], "Not installed (0.4 MB download)", "{g}");
    // The features come first, then the components in manifest order.
    assert_eq!(rows(&st)[n_features()]["id"], "symbols-font");
    assert_eq!(rows(&st)[n_features() + 1]["id"], "grammars-web");
}

// needs a row for a component this build would carry inside
#[cfg(not(feature = "bundled-symbols-font"))]
#[test]
fn damaged_install_copy_with_a_good_store_copy_is_installed() {
    let e = cenv(false);
    put(&e.install.join("components").join("symbols-font").join(FONT), &flipped(font_bytes()));
    put(&stored_file(&e, "symbols-font", VER, FONT), &font_bytes());
    let st = cok(&e, OPEN);
    let r = component(&st, "symbols-font");
    assert_eq!(r["state"], "Installed", "{r}");
    assert_eq!(r["buttons"], serde_json::json!(["Uninstall"]), "{r}");
    // A damaged copy and no other one reads "Damaged".
    let e = cenv(false);
    put(&e.install.join("components").join("symbols-font").join(FONT), &flipped(font_bytes()));
    assert_eq!(component(&cok(&e, OPEN), "symbols-font")["state"], "Damaged");
}

// needs a row for a component this build would carry inside
#[cfg(not(feature = "bundled-symbols-font"))]
#[test]
fn component_row_installs_with_progress() {
    let e = cenv(true);
    let go = e.root.join("go");
    e.server.as_ref().unwrap().set_fault(FONT_URL, Some(Fault::HoldUntil { after: 1000, release: go.clone() }));
    let i = n_features();
    let body = format!(
        "{OPEN}\nclick-at /extensions/rows/{i}/buttonRects/0\nwait-for 10000 /extensions/rows/{i}/state contains \"Downloading\"\nsettle\ndump-state {held}\nwrite-file {go} go\nwait-state 10000 /extensions/rows/{i}/state \"Installed\"\nsettle",
        held = e.root.join("held.json").display(),
        go = go.display()
    );
    let st = cok(&e, &body);
    let held: Value = serde_json::from_str(&std::fs::read_to_string(e.root.join("held.json")).unwrap()).unwrap();
    let r = component(&held, "symbols-font");
    assert!(r["state"].as_str().unwrap().starts_with("Downloading"), "{r}");
    assert_eq!(r["buttons"], serde_json::json!(["Cancel"]), "{r}");
    let r = component(&st, "symbols-font");
    assert_eq!(r["state"], "Installed", "{r}");
    assert_eq!(r["buttons"], serde_json::json!(["Uninstall"]), "{r}");
    assert_eq!(std::fs::read(stored_file(&e, "symbols-font", VER, FONT)).unwrap(), font_bytes());
}

// needs a row for a component this build would carry inside
#[cfg(not(feature = "bundled-symbols-font"))]
#[test]
fn cancel_button_stops_the_download() {
    let e = cenv(true);
    let go = e.root.join("never");
    e.server.as_ref().unwrap().set_fault(FONT_URL, Some(Fault::HoldUntil { after: 1000, release: go }));
    let i = n_features();
    let body = format!("{OPEN}\nclick-at /extensions/rows/{i}/buttonRects/0\nwait-for 10000 /extensions/rows/{i}/state contains \"Downloading\"\nsettle\nclick-at /extensions/rows/{i}/buttonRects/0\nwait-state 10000 /extensions/rows/{i}/state \"Not installed (0.3 MB download)\"\nsettle");
    let st = cok(&e, &body);
    assert_eq!(component(&st, "symbols-font")["buttons"], serde_json::json!(["Install"]));
    assert!(!stored_file(&e, "symbols-font", VER, FONT).exists());
}

// needs a row for a component this build would carry inside
#[cfg(not(any(feature = "bundled-symbols-font", feature = "bundled-grammars")))]
#[test]
fn install_from_folder_installs_two_components() {
    let e = cenv(false);
    let folder = e.root.join("bundle");
    put(&folder.join(FONT), &font_bytes());
    put(&folder.join(GRAMMAR), &grammar_bytes());
    let body = format!("{OPEN}\ncmd ferrum.components.installFromFolder\ndialog pick {}\nwait-for 10000 /notifications contains \"Installed: \"\nwait-state /components/scans 2\nsettle", folder.display());
    let st = cok(&e, &body);
    assert!(has_toast(&st, "Installed: Nerd Font symbols, Syntax highlighting: Web."), "{}", st["notifications"]);
    assert_eq!(st["dialog"]["last"]["purpose"], "installComponentFolder", "{}", st["dialog"]);
    assert_eq!(component(&st, "symbols-font")["state"], "Installed");
    assert_eq!(component(&st, "grammars-web")["state"], "Installed");
}

// needs a row for a component this build would carry inside
#[cfg(not(any(feature = "bundled-symbols-font", feature = "bundled-grammars")))]
#[test]
fn install_from_file_installs_one_component() {
    let e = cenv(false);
    let f = e.root.join("picked.bin");
    put(&f, &grammar_bytes());
    let body = format!("{OPEN}\ncmd ferrum.components.installFromFile\ndialog pick {}\nwait-for 10000 /notifications contains \"Installed: \"\nwait-state /components/scans 2\nsettle", f.display());
    let st = cok(&e, &body);
    assert!(has_toast(&st, "Installed: Syntax highlighting: Web."), "{}", st["notifications"]);
    assert_eq!(st["dialog"]["last"]["purpose"], "installComponent", "{}", st["dialog"]);
    assert_eq!(component(&st, "grammars-web")["state"], "Installed");
    assert_eq!(component(&st, "symbols-font")["state"], "Not installed (0.3 MB download)");
    assert_eq!(std::fs::read(stored_file(&e, "grammars-web", VER, GRAMMAR)).unwrap(), grammar_bytes());
}

// needs a row for a component this build would carry inside
#[cfg(not(any(feature = "bundled-symbols-font", feature = "bundled-grammars")))]
#[test]
fn install_from_folder_reports_a_bad_file_and_installs_the_other() {
    let e = cenv(false);
    let folder = e.root.join("bundle");
    put(&folder.join(FONT), &font_bytes());
    put(&folder.join(GRAMMAR), &flipped(grammar_bytes()));
    let body = format!("{OPEN}\ncmd ferrum.components.installFromFolder\ndialog pick {}\nwait-for 10000 /notifications contains \"Installed: \"\nsettle", folder.display());
    let st = cok(&e, &body);
    let all = st["notifications"].as_array().unwrap().iter().filter_map(|n| n.as_str()).collect::<Vec<_>>().join("\n");
    assert!(all.contains("Installed: Nerd Font symbols."), "{all}");
    assert!(all.contains(&format!("{GRAMMAR}: {GRAMMAR} did not match the expected checksum. Nothing was installed.")), "{all}");
    assert!(stored_file(&e, "symbols-font", VER, FONT).exists());
    assert!(!stored_file(&e, "grammars-web", VER, GRAMMAR).exists());
}

#[test]
fn install_from_file_refuses_a_stranger() {
    let e = cenv(false);
    let f = e.root.join("stranger.txt");
    put(&f, b"not a component");
    let body = format!("{OPEN}\ncmd ferrum.components.installFromFile\ndialog pick {}\nwait-for 10000 /notifications contains \"not a component\"\nsettle", f.display());
    let st = cok(&e, &body);
    assert!(has_toast(&st, &format!("This file is not a component of Ferrum {VER}.")), "{}", st["notifications"]);
    assert!(!e.comps.join("symbols-font").exists());
}

// the footer shows only beside a component row
#[cfg(not(all(feature = "bundled-symbols-font", feature = "bundled-grammars")))]
#[test]
fn old_versions_link_removes_them() {
    let e = cenv(false);
    put(&stored_file(&e, "symbols-font", "0.0.9", FONT), &vec![7u8; 2_000_000]);
    put(&e.comps.join("symbols-font").join("notes").join("keep.txt"), b"mine");
    put(&e.comps.join("other").join("0.0.1").join("x"), b"mine");
    let st = cok(&e, OPEN);
    let links: Vec<&str> = st["extensions"]["footer"].as_array().unwrap().iter().map(|l| l["label"].as_str().unwrap()).collect();
    assert_eq!(links, ["Install from File...", "Install from Folder...", "Remove components of older versions (2.0 MB)"], "{}", st["extensions"]["footer"]);
    let body = format!("{OPEN}\nclick-at /extensions/footer/2/rect\nwait-state 10000 /components/scans 2\nsettle");
    let st = cok(&e, &body);
    assert!(!stored_file(&e, "symbols-font", "0.0.9", FONT).exists());
    assert!(e.comps.join("symbols-font").join("notes").join("keep.txt").exists(), "a stray folder is left alone");
    assert!(e.comps.join("other").join("0.0.1").join("x").exists());
    let links: Vec<&str> = st["extensions"]["footer"].as_array().unwrap().iter().map(|l| l["label"].as_str().unwrap()).collect();
    assert_eq!(links, ["Install from File...", "Install from Folder..."], "{}", st["extensions"]["footer"]);
    assert!(has_toast(&st, "Removed the components of older versions."), "{}", st["notifications"]);
}

#[test]
fn pending_removal_is_retried_at_the_next_start() {
    let e = cenv(false);
    put(&stored_file(&e, "grammars-web", "0.0.9", GRAMMAR), b"old");
    put(&stored_file(&e, "grammars-web", VER, GRAMMAR), &grammar_bytes());
    // A line that is not a component of this store is ignored, never followed.
    std::fs::write(e.comps.join(".pending-removal"), "grammars-web\t0.0.9\n../x\t0.0.1\ngrammars-web\t../../etc\n").unwrap();
    let st = cok(&e, "wait-state 10000 /components/pendingRetry true\nsettle");
    assert_eq!(st["components"]["pendingRetry"], true);
    assert!(!e.comps.join("grammars-web").join("0.0.9").exists());
    assert!(stored_file(&e, "grammars-web", VER, GRAMMAR).exists(), "this version stays");
    assert!(!e.comps.join(".pending-removal").exists());
}

// needs a row for a component this build would carry inside
#[cfg(not(feature = "bundled-grammars"))]
#[test]
fn a_removal_that_fails_is_recorded_and_retried() {
    let e = cenv(false);
    put(&stored_file(&e, "grammars-web", VER, GRAMMAR), &grammar_bytes());
    let i = n_features() + 1;
    let body = format!("{OPEN}\nclick-at /extensions/rows/{i}/buttonRects/0\nwait-state 10000 /extensions/rows/{i}/state \"Close Ferrum to remove it.\"\nsettle");
    let ((code, err), st) = crun(&e, &body, "1440x900", true, &[("FERRUM_TEST_REMOVE_FAIL", "grammars-web")]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(component(&st, "grammars-web")["state"], "Close Ferrum to remove it.");
    assert!(stored_file(&e, "grammars-web", VER, GRAMMAR).exists());
    assert_eq!(std::fs::read_to_string(e.comps.join(".pending-removal")).unwrap(), format!("grammars-web\t{VER}\n"));
    // The next start (nothing fails now) removes it and the record.
    let ((code, err), _) = crun(&e, "wait-state 10000 /components/pendingRetry true", "1440x900", true, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert!(!e.comps.join("grammars-web").exists());
    assert!(!e.comps.join(".pending-removal").exists());
}

// needs a row for a component this build would carry inside
#[cfg(not(feature = "bundled-symbols-font"))]
#[test]
fn uninstall_removes_the_store_copy_and_says_restart() {
    let e = cenv(false);
    put(&stored_file(&e, "symbols-font", VER, FONT), &font_bytes());
    let i = n_features();
    let body = format!("{OPEN}\nclick-at /extensions/rows/{i}/buttonRects/0\nwait-state 10000 /extensions/rows/{i}/state \"Uninstalled. Takes effect after a restart.\"\nsettle");
    let st = cok(&e, &body);
    assert!(!stored_file(&e, "symbols-font", VER, FONT).exists());
    assert_eq!(component(&st, "symbols-font")["buttons"], serde_json::json!(["Install"]));
    assert!(st["modal"].is_null(), "removing a component in use asks nothing");
}

// needs a row for a component this build would carry inside
#[cfg(not(feature = "bundled-symbols-font"))]
#[test]
fn uninstall_of_an_installer_file_explains() {
    let e = cenv(false);
    put(&e.install.join("components").join("symbols-font").join(FONT), &font_bytes());
    let i = n_features();
    let body = format!("{OPEN}\nclick-at /extensions/rows/{i}/buttonRects/0\nwait-for 10000 /notifications contains \"Use the installer\"\nsettle");
    let st = cok(&e, &body);
    assert!(has_toast(&st, "This component was installed with Ferrum. Use the installer to remove it."), "{}", st["notifications"]);
    assert!(e.install.join("components").join("symbols-font").join(FONT).exists());
    assert_eq!(component(&st, "symbols-font")["state"], "Installed");
}

#[test]
fn no_manifest_hides_component_rows() {
    let e = cenv(false);
    let ((code, err), st) = crun(&e, "cmd workbench.view.extensions\nsettle", "1440x900", false, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert!(rows(&st).iter().all(|r| r["kind"] == "feature"), "{}", st["extensions"]);
    assert_eq!(st["extensions"]["footer"], serde_json::json!([]), "no component, nothing to install from a file");
}

// needs a row for a component this build would carry inside
#[cfg(not(any(feature = "bundled-symbols-font", feature = "bundled-grammars")))]
#[test]
fn the_list_scrolls_and_the_focused_row_stays_visible() {
    let e = cenv(false);
    // A window too short for all the rows.
    let body = "cmd workbench.view.extensions\nwait-state 10000 /components/scans 1\nsettle";
    let ((code, err), st) = crun(&e, body, "1000x420", true, &[]);
    assert_eq!(code, Some(0), "{err}");
    let view = st["extensions"]["viewport"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
    let bottom = view[1] + view[3];
    let last = rows(&st).last().unwrap();
    let ly = last["rect"][1].as_f64().unwrap();
    assert!(ly + last["rect"][3].as_f64().unwrap() > bottom, "the last row does not fit: {}", st["extensions"]);
    assert_eq!(st["extensions"]["scroll"], 0.0);
    // The wheel moves the list.
    let (vx, vy) = (view[0] + 20.0, view[1] + 60.0);
    let ((code, err), st) = crun(&e, &format!("{body}\nscroll {vx} {vy} 100000\nsettle"), "1000x420", true, &[]);
    assert_eq!(code, Some(0), "{err}");
    let last = rows(&st).last().unwrap();
    let (ly, lh) = (last["rect"][1].as_f64().unwrap(), last["rect"][3].as_f64().unwrap());
    assert!(st["extensions"]["scroll"].as_f64().unwrap() > 0.0, "{}", st["extensions"]);
    assert!(ly + lh <= bottom + 0.5, "wheel to the end shows the last row: {} (bottom {bottom})", st["extensions"]);
    // Down to the last row keeps it in view.
    let downs = "key down\n".repeat(n_features() + 1);
    let ((code, err), st) = crun(&e, &format!("{body}\n{downs}settle"), "1000x420", true, &[]);
    assert_eq!(code, Some(0), "{err}");
    let sel = st["extensions"]["selected"].as_u64().unwrap() as usize;
    assert_eq!(sel, n_features() + 1, "{}", st["extensions"]);
    let r = &rows(&st)[sel];
    let (ry, rh) = (r["rect"][1].as_f64().unwrap(), r["rect"][3].as_f64().unwrap());
    assert!(ry >= view[1] - 0.5 && ry + rh <= bottom + 0.5, "the focused row is visible: {r} in {view:?}");
}

// needs a row for a component this build would carry inside
#[cfg(not(feature = "bundled-symbols-font"))]
#[test]
fn the_view_with_component_rows_arms_no_timer_and_scans_once() {
    let e = cenv(false);
    put(&stored_file(&e, "symbols-font", VER, FONT), &font_bytes());
    let st = cok(&e, OPEN);
    assert_eq!(st["timers"], serde_json::json!([]), "{}", st["timers"]);
    assert_eq!(st["components"]["scans"], 1, "a scan that follows a scan would be a loop");
    assert_eq!(component(&st, "symbols-font")["state"], "Installed");
}

// needs a row for a component this build would carry inside
#[cfg(not(feature = "bundled-grammars"))]
#[test]
fn a_removal_that_fails_for_another_reason_is_an_error_and_no_record() {
    let e = cenv(false);
    put(&stored_file(&e, "grammars-web", VER, GRAMMAR), &grammar_bytes());
    let i = n_features() + 1;
    let body = format!("{OPEN}\nclick-at /extensions/rows/{i}/buttonRects/0\nwait-for 10000 /notifications contains \"Could not remove\"\nsettle");
    let ((code, err), st) = crun(&e, &body, "1440x900", true, &[("FERRUM_TEST_REMOVE_DENY", "grammars-web")]);
    assert_eq!(code, Some(0), "{err}");
    assert!(has_toast(&st, "Could not remove Syntax highlighting: Web: permission denied (test)."), "{}", st["notifications"]);
    assert!(!e.comps.join(".pending-removal").exists(), "nothing to retry for a failure that is not an in-use one");
    assert_eq!(component(&st, "grammars-web")["state"], "Installed", "no note: it was not removed");
}

#[test]
fn a_retry_that_fails_for_another_reason_clears_the_record_and_says_so() {
    let e = cenv(false);
    put(&stored_file(&e, "grammars-web", "0.0.9", GRAMMAR), b"old");
    std::fs::write(e.comps.join(".pending-removal"), "grammars-web\t0.0.9\n").unwrap();
    let body = "wait-state 10000 /components/pendingRetry true\ncmd workbench.view.extensions\nwait-state 10000 /components/scans 1\nsettle";
    let ((code, err), st) = crun(&e, body, "1440x900", true, &[("FERRUM_TEST_REMOVE_DENY", "grammars-web")]);
    assert_eq!(code, Some(0), "{err}");
    assert!(!e.comps.join(".pending-removal").exists(), "the record is dropped");
    assert!(stored_file(&e, "grammars-web", "0.0.9", GRAMMAR).exists());
    assert!(has_toast(&st, "Ferrum could not remove Syntax highlighting: Web (0.0.9): permission denied (test)."), "{}", st["notifications"]);
}

// needs a row for a component this build would carry inside
#[cfg(not(feature = "bundled-symbols-font"))]
#[test]
fn removing_the_store_copy_of_a_component_that_is_also_installed_promises_no_restart_removal() {
    let e = cenv(false);
    put(&e.install.join("components").join("symbols-font").join(FONT), &font_bytes());
    put(&stored_file(&e, "symbols-font", VER, FONT), &font_bytes());
    let i = n_features();
    let body = format!("{OPEN}\nclick-at /extensions/rows/{i}/buttonRects/0\nwait-state 10000 /components/scans 2\nsettle");
    let st = cok(&e, &body);
    assert!(!stored_file(&e, "symbols-font", VER, FONT).exists());
    assert!(has_toast(&st, "Use the installer to remove it."), "{}", st["notifications"]);
    assert_eq!(component(&st, "symbols-font")["state"], "Installed", "still installed from the install directory");
}

#[test]
fn install_from_file_points_a_folder_to_install_from_folder_and_reports_a_missing_file() {
    let e = cenv(false);
    let folder = e.root.join("bundle");
    std::fs::create_dir_all(&folder).unwrap();
    let body = format!("{OPEN}\ncmd ferrum.components.installFromFile\ndialog pick {}\nwait-for 10000 /notifications contains \"is a folder\"\nsettle", folder.display());
    let st = cok(&e, &body);
    assert!(has_toast(&st, "Use Install Components from Folder... instead."), "{}", st["notifications"]);
    assert!(!has_toast(&st, "Open Folder"), "{}", st["notifications"]);
    let missing = e.root.join("nothing-here");
    let body = format!("{OPEN}\ncmd ferrum.components.installFromFolder\ndialog pick {}\nwait-for 10000 /notifications contains \"nothing-here\"\nsettle", missing.display());
    let st = cok(&e, &body);
    assert!(has_toast(&st, "nothing-here"), "{}", st["notifications"]);
}

/// What this build carries inside is never offered: no row, no download, and Install from Folder
/// leaves it out.
#[cfg(any(feature = "bundled-symbols-font", feature = "bundled-grammars"))]
#[test]
fn a_built_in_component_is_not_offered() {
    let e = cenv(true);
    let built: Vec<(&str, &str)> = [("symbols-font", "Nerd Font symbols", cfg!(feature = "bundled-symbols-font")), ("grammars-web", "Syntax highlighting: Web", cfg!(feature = "bundled-grammars"))]
        .into_iter()
        .filter(|x| x.2)
        .map(|x| (x.0, x.1))
        .collect();
    let mut body = OPEN.to_string();
    for (id, _) in &built {
        body += &format!("\ncmd ferrum.components.install {{\"id\": \"{id}\"}}");
    }
    let st = cok(&e, &format!("{body}\nsettle"));
    for (id, title) in &built {
        assert!(rows(&st).iter().all(|r| r["id"] != *id), "{id} has a row: {}", st["extensions"]);
        assert!(has_toast(&st, &format!("{title} is built into this copy of Ferrum. Nothing was downloaded.")), "{id}: {}", st["notifications"]);
    }
    assert_eq!(e.server.as_ref().unwrap().hits(FONT_URL), 0, "a built-in component was downloaded");
    let folder = e.root.join("bundle");
    put(&folder.join(FONT), &font_bytes());
    put(&folder.join(GRAMMAR), &grammar_bytes());
    // both inside: the folder holds nothing this build takes; the font only: the grammar is installed
    let answer = if built.len() == 2 { format!("This folder holds no component of Ferrum {VER}.") } else { "Installed: ".to_string() };
    let body = format!("{OPEN}\ncmd ferrum.components.installFromFolder\ndialog pick {}\nwait-for 10000 /notifications contains \"{answer}\"\nsettle", folder.display());
    let st = cok(&e, &body);
    for (id, title) in &built {
        assert!(!e.comps.join(id).exists(), "{id} was installed from a folder");
        assert!(!has_toast(&st, title), "{id}: {}", st["notifications"]);
    }
}
