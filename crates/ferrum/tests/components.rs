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

// The download machinery is the same for every component: the two servers are offered by every build
// (the symbols font and the grammar groups are not offered by a build that carries them inside).
const FILE: &str = concat!("ferrum-server-", env!("CARGO_PKG_VERSION"), "-x86_64");
const FILE2: &str = concat!("ferrum-server-", env!("CARGO_PKG_VERSION"), "-aarch64");
const URL_PATH: &str = concat!("/v", env!("CARGO_PKG_VERSION"), "/ferrum-server-", env!("CARGO_PKG_VERSION"), "-x86_64");
/// This build's version (the release tag and the store's version folder).
const VER: &str = env!("CARGO_PKG_VERSION");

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
    let data2 = b"y".repeat(300_000);
    let mut h2 = Sha256::new();
    h2.update(&data2);
    std::fs::write(
        &manifest,
        format!("server-x86_64\t{FILE}\t{}\t{}\nserver-aarch64\t{FILE2}\t{}\t{}\n", data.len(), to_hex(&h.finish()), data2.len(), to_hex(&h2.finish())),
    )
    .unwrap();
    let server = FakeRelease::start(vec![(URL_PATH.to_string(), data), (format!("/v{VER}/{FILE2}"), data2)]).unwrap();
    std::fs::write(cfg.join("settings.json"), format!("{{\"ferrum.components.source\": \"{}\"}}", server.origin())).unwrap();
    Env { _dir: dir, root, cfg, comps, install, manifest, server }
}

/// Runs `script` headlessly; `with_manifest` passes the test manifest override.
fn run_with(e: &Env, script: &str, with_manifest: bool) -> (i32, String, Value) {
    run_in(e, script, with_manifest, None)
}

/// As [`run_with`], on the trusted folder `ws`.
fn run_in(e: &Env, script: &str, with_manifest: bool, ws: Option<&std::path::Path>) -> (i32, String, Value) {
    run_env(e, script, with_manifest, ws, &[])
}

/// As [`run_in`], with extra environment variables.
fn run_env(e: &Env, script: &str, with_manifest: bool, ws: Option<&std::path::Path>, envs: &[(&str, &str)]) -> (i32, String, Value) {
    let sp = e.root.join("script.txt");
    let state = e.root.join("state-dump.json");
    let _ = std::fs::remove_file(&state);
    std::fs::write(&sp, format!("{script}\ndump-state {}\n", state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--size").arg("1440x900").arg("--script").arg(&sp);
    if let Some(ws) = ws {
        ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), ws, true).unwrap();
        cmd.arg(ws);
    }
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("FERRUM_COMPONENTS_DIR", &e.comps)
        .env("FERRUM_INSTALL_DIR", &e.install)
        .env("HOME", e.root.join("home"))
        .env("FERRUM_ROUTINES_OS_LOG", e.root.join("os.log"))
        .env("XDG_CONFIG_HOME", e.root.join("xdg-config"))
        .env("FERRUM_LOG", "warn");
    if with_manifest {
        cmd.env("FERRUM_TEST_COMPONENTS_MANIFEST", &e.manifest);
    } else {
        cmd.env_remove("FERRUM_TEST_COMPONENTS_MANIFEST");
    }
    for (k, v) in envs {
        cmd.env(k, v);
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
    e.comps.join("server-x86_64").join(VER).join(FILE)
}

/// A toast's expiry is the one timer a finished or failed download may leave armed.
fn only_the_toast_timer(st: &Value) {
    let t = st["timers"].as_array().unwrap();
    assert!(t.iter().all(|x| *x == ferrum::workbench::TIMER_TOAST), "{t:?}");
}

fn notified(st: &Value, text: &str) -> bool {
    st["notifications"].as_array().unwrap().iter().any(|n| n.as_str() == Some(text))
}

#[test]
fn install_downloads_and_dumps_installed() {
    let e = env();
    let st = run(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"server-x86_64\"}\nwait-state /components/installed/server-x86_64 \"downloaded\"\nsettle",
    );
    assert_eq!(std::fs::read(stored(&e)).unwrap(), bytes());
    assert_eq!(st["timers"], serde_json::json!([]), "{}", st["timers"]);
    assert_eq!(st["components"]["jobs"], serde_json::json!({}));
    assert_eq!(st["components"]["manifest"], serde_json::json!(["server-x86_64", "server-aarch64"]));
    assert_eq!(st["components"]["storeRoot"], e.comps.display().to_string());
}

#[test]
fn tampered_download_shows_the_exact_message() {
    let e = env();
    e.server.set_fault(URL_PATH, Some(Fault::Tamper));
    let st = run(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"server-x86_64\"}\nwait-for 10000 /notifications contains \"The download did not match the expected checksum. Nothing was installed.\"\nsettle",
    );
    assert!(notified(&st, "The download did not match the expected checksum. Nothing was installed."), "{}", st["notifications"]);
    assert_eq!(st["components"]["installed"]["server-x86_64"], Value::Null);
    assert_eq!(st["components"]["lastError"][0], "server-x86_64");
    assert!(!stored(&e).exists());
    only_the_toast_timer(&st);
}

#[test]
fn cancel_stops_the_download() {
    let e = env();
    e.server.set_fault(URL_PATH, Some(Fault::Stall));
    // The toast comes from `Job::cancel` at once: the 5 s caps never wait for the 120 s stall timeout.
    let st = run(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"server-x86_64\"}\nwait-for 5000 /components/jobs/server-x86_64/done > 0\ncmd ferrum.components.cancel {\"id\": \"server-x86_64\"}\nwait-for 5000 /notifications contains \"The download was cancelled.\"\nwait-state 5000 /components/jobs {}",
    );
    assert!(notified(&st, "The download was cancelled."), "{}", st["notifications"]);
    assert_eq!(st["components"]["jobs"], serde_json::json!({}));
    assert_eq!(st["components"]["installed"]["server-x86_64"], Value::Null);
    only_the_toast_timer(&st);
}

#[test]
fn status_item_shows_progress_and_goes_away() {
    let e = env();
    e.server.set_fault(URL_PATH, Some(Fault::Stall));
    let st = run(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"server-x86_64\"}\nwait-for 5000 /components/jobs/server-x86_64/done > 0\nwait-for 5000 /statusById/status.components contains \"Downloading Ferrum server (x86_64)\"\ncmd ferrum.components.cancel {\"id\": \"server-x86_64\"}\nwait-state 5000 /components/jobs {}\nsettle",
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
        "settle\ncmd ferrum.components.install {\"id\": \"server-x86_64\"}\nwait-for 5000 /components/jobs/server-x86_64/done > 0\nsettle",
    );
    assert!(st["statusRects"].get("status.components").is_some(), "{}", st["statusRects"]);
    assert_eq!(st["statusTooltips"]["status.components"], "Click to cancel");
}

#[test]
fn remove_deletes_the_component() {
    let e = env();
    let st = run(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"server-x86_64\"}\nwait-state /components/installed/server-x86_64 \"downloaded\"\n# The file is committed before the job's Done is handled; a removal is refused until then.\nwait-state /components/jobs {}\ncmd ferrum.components.remove {\"id\": \"server-x86_64\"}\nwait-state 10000 /components/installed/server-x86_64 null\nsettle",
    );
    assert_eq!(st["components"]["installed"]["server-x86_64"], Value::Null);
    assert!(!e.comps.join("server-x86_64").exists(), "the component's directory is gone");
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
        "settle\ncmd ferrum.components.install {\"id\": \"server-x86_64\"}\nwait-for 5000 /notifications contains \"This build of Ferrum has no component list: nothing can be downloaded.\"",
        false,
    );
    assert_eq!(code, 0, "{out}");
    assert!(notified(&st, "This build of Ferrum has no component list: nothing can be downloaded."), "{}", st["notifications"]);
    assert_eq!(e.server.hits(URL_PATH), 0);
    assert_eq!(st["components"]["manifest"], serde_json::json!([]));
}

#[test]
fn two_jobs_show_the_first_and_a_count() {
    let e = env();
    e.server.set_fault(URL_PATH, Some(Fault::Stall));
    e.server.set_fault(&format!("/v{VER}/{FILE2}"), Some(Fault::Stall));
    let st = run(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"server-x86_64\"}\ncmd ferrum.components.install {\"id\": \"server-aarch64\"}\nwait-for 5000 /components/jobs/server-aarch64/done > 0\nwait-for 5000 /components/jobs/server-x86_64/done > 0\nwait-for 5000 /statusById/status.components contains \"(+1 more)\"\nsettle",
    );
    let text = st["statusById"]["status.components"].as_str().unwrap();
    assert!(text.starts_with("Downloading Ferrum server (x86_64) ") && text.ends_with("% (+1 more)"), "{text}");
}

#[test]
fn a_copy_in_the_install_directory_is_reported_as_install() {
    let e = env();
    let dir = e.install.join("components").join("server-x86_64");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(FILE), bytes()).unwrap();
    let st = run(&e, "settle");
    assert_eq!(st["components"]["installed"]["server-x86_64"], "install");
    assert_eq!(st["components"]["installed"]["server-aarch64"], Value::Null);
}

#[test]
fn a_workspace_cannot_choose_the_source() {
    let e = env();
    let other = FakeRelease::start(vec![(URL_PATH.to_string(), bytes())]).unwrap();
    let ws = e.root.join("proj");
    std::fs::create_dir_all(ws.join(".vscode")).unwrap();
    std::fs::write(ws.join(".vscode/settings.json"), format!("{{\"ferrum.components.source\": \"{}\"}}", other.origin())).unwrap();
    let (code, out, st) = run_in(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"server-x86_64\"}\nwait-state /components/installed/server-x86_64 \"downloaded\"\nsettle",
        true,
        Some(&ws),
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(st["components"]["installed"]["server-x86_64"], "downloaded");
    assert_eq!(other.hits(URL_PATH), 0, "the workspace's source got a request");
    assert!(e.server.hits(URL_PATH) >= 1);
}

#[test]
fn remove_is_refused_while_the_component_downloads() {
    let e = env();
    e.server.set_fault(URL_PATH, Some(Fault::Stall));
    let st = run(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"server-x86_64\"}\nwait-for 5000 /components/jobs/server-x86_64/done > 0\ncmd ferrum.components.remove {\"id\": \"server-x86_64\"}\nwait-for 5000 /notifications contains \"Cancel the download first.\"",
    );
    assert!(st["components"]["jobs"]["server-x86_64"].is_object(), "{}", st["components"]);
}

#[test]
fn remove_old_removes_only_old_component_versions() {
    let e = env();
    for (dir, name) in [("notes/2024", "file.txt"), ("server-x86_64/not-a-version", "file"), ("server-x86_64/0.0.1", FILE), ("server-aarch64/0.0.2-rc.1", FILE2)] {
        let p = e.comps.join(dir);
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join(name), b"data").unwrap();
    }
    let st = run(
        &e,
        "settle\ncmd ferrum.components.removeOld\nwait-for 10000 /notifications contains \"Removed the components of older versions.\"\nsettle",
    );
    assert!(notified(&st, "Removed the components of older versions."), "{}", st["notifications"]);
    assert!(!e.comps.join("server-x86_64/0.0.1").exists());
    assert!(!e.comps.join("server-aarch64/0.0.2-rc.1").exists());
    assert!(e.comps.join("notes/2024/file.txt").exists(), "a folder that is not a component was removed");
    assert!(e.comps.join("server-x86_64/not-a-version/file").exists(), "a folder that is not a version was removed");
    // Nothing left to remove: it says so.
    let st = run(
        &e,
        "settle\ncmd ferrum.components.removeOld\nwait-for 10000 /notifications contains \"There are no components of older versions to remove.\"",
    );
    assert!(!notified(&st, "Removed the components of older versions."));
}

// ---- what a download leaves behind, and what a link in the store may not do

/// The energy.rs pattern: after the download is over and its toast is cleared, one dump, a quiet
/// window of three seconds, a second dump. Nothing may have woken the process or painted a frame,
/// and no timer may be armed (the stalled worker is parked on its read; it must cost nothing).
fn idle_after(e: &Env, script: &str) -> Value {
    let (a, b) = (e.root.join("idle-a.json"), e.root.join("idle-b.json"));
    let s = format!(
        "{script}\ncmd notifications.clearAll\nblur\nsettle\ndump-state {}\nwait 3000\ndump-state {}",
        a.display(),
        b.display()
    );
    let (code, out, _) = run_with(e, &s, true);
    assert_eq!(code, 0, "ferrum failed: {out}");
    let read = |p: &PathBuf| -> Value { serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap() };
    let (a, b) = (read(&a), read(&b));
    assert!(a["wakes"].as_u64().is_some() && a["redraws"].as_u64().is_some(), "{a}");
    assert_eq!(a["wakes"], b["wakes"], "wakes while idle: {} -> {}", a["wakes"], b["wakes"]);
    assert_eq!(a["redraws"], b["redraws"], "redraws while idle: {} -> {}", a["redraws"], b["redraws"]);
    assert_eq!(b["timers"], serde_json::json!([]), "a timer is armed: {}", b["timers"]);
    assert_eq!(b["components"]["jobs"], serde_json::json!({}));
    b
}

#[test]
fn zero_idle_wakes_after_a_cancelled_download() {
    let e = env();
    e.server.set_fault(URL_PATH, Some(Fault::Stall));
    let b = idle_after(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"server-x86_64\"}\nwait-for 5000 /components/jobs/server-x86_64/done > 0\ncmd ferrum.components.cancel {\"id\": \"server-x86_64\"}\nwait-for 5000 /notifications contains \"The download was cancelled.\"\nwait-state 5000 /components/jobs {}",
    );
    assert!(!stored(&e).exists());
    assert!(e.server.hits(URL_PATH) >= 1, "the download did start");
    // The worker is still parked on its stalled read (it ends at the stall timeout, minutes away), and
    // for the whole quiet window it caused no wake, no timer and no redraw.
    let names = b["process"]["threadNames"].to_string();
    assert!(names.contains("ferrum-download"), "the parked download thread: {names}");
}

#[test]
fn zero_idle_wakes_after_a_download_finished() {
    let e = env();
    idle_after(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"server-x86_64\"}\nwait-state 10000 /components/installed/server-x86_64 \"downloaded\"\nwait-state 5000 /components/jobs {}",
    );
    assert_eq!(std::fs::read(stored(&e)).unwrap(), bytes());
}

#[test]
fn zero_idle_wakes_after_a_download_failed() {
    let e = env();
    e.server.set_fault(URL_PATH, Some(Fault::Tamper));
    idle_after(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"server-x86_64\"}\nwait-for 10000 /notifications contains \"The download did not match the expected checksum. Nothing was installed.\"\nwait-state 5000 /components/jobs {}",
    );
    assert!(!stored(&e).exists());
}

/// `FERRUM_COMPONENTS_DIR` is a link to a folder: the install is refused with a store message
/// and nothing is written through the link.
#[cfg(unix)]
#[test]
fn symlinked_store_root_is_refused() {
    let e = env();
    let target = e.root.join("elsewhere");
    std::fs::create_dir_all(&target).unwrap();
    std::os::unix::fs::symlink(&target, &e.comps).unwrap();
    let st = run(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"server-x86_64\"}\nwait-for 10000 /components/lastError/0 == \"server-x86_64\"\nsettle",
    );
    assert_eq!(st["components"]["installed"]["server-x86_64"], Value::Null);
    let msg = st["components"]["lastError"][1].as_str().unwrap_or_default().to_string();
    assert!(!msg.is_empty(), "{}", st["components"]["lastError"]);
    assert!(msg.contains("is not a plain directory"), "{msg}");
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0, "something was written through the link");
    assert!(std::fs::symlink_metadata(&e.comps).unwrap().file_type().is_symlink(), "the link was replaced");
}

/// A refused redirect shows the scheme and host of its target only: the user name, password, path and
/// query the server sent appear in no toast, log line (at debug level) or state dump.
#[test]
fn a_refused_redirect_leaks_nothing_of_its_address() {
    let e = env();
    let leak = "https://zq7canary:zq7canary@evil.example/zq7canary/x?token=zq7canary";
    e.server.set_fault(URL_PATH, Some(Fault::Redirect(leak.into())));
    let (code, out, st) = run_env(
        &e,
        "settle\ncmd ferrum.components.install {\"id\": \"server-x86_64\"}\nwait-for 10000 /components/lastError/0 == \"server-x86_64\"\nsettle",
        true,
        None,
        &[("FERRUM_LOG", "debug")],
    );
    assert_eq!(code, 0, "{out}");
    let msg = st["components"]["lastError"][1].as_str().unwrap_or_default().to_string();
    assert!(msg.contains("redirected somewhere Ferrum does not download from"), "{msg}");
    assert!(!out.contains("zq7canary"), "the log names the address");
    assert!(!st.to_string().contains("zq7canary"), "the state dump names the address");
}
