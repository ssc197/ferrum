//! The Extensions side bar view and its Built-in section,
//! on the real `ferrum` binary in scripted headless mode, with every directory a temporary one.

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
        .env("FERRUM_LOG", "warn")
        .env_remove("FERRUM_TEST_COMPONENTS_MANIFEST");
    let out = common::output(&mut cmd);
    let status = (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned());
    let st = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    (status, st)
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
fn view_lists_the_five_features() {
    let st = run_ok("cmd workbench.view.extensions\nsettle");
    let rows = rows(&st);
    let want: Vec<&str> = if ferrum::features::VAULT_SWITCH_BUILT { vec!["agents", "collaboration", "vault", "remote", "languageServers"] } else { vec!["agents", "collaboration", "remote", "languageServers"] };
    let ids: Vec<&str> = rows.iter().filter(|r| r["kind"] == "feature").map(|r| r["id"].as_str().unwrap()).collect();
    assert_eq!(ids, want, "{rows:?}");
    // the features come first, in `Feature::ALL` order, each with a state, a size and one button
    for r in rows.iter().take(want.len()) {
        assert_eq!(r["state"], "Enabled", "{r}");
        assert_eq!(r["buttons"], serde_json::json!(["Disable"]), "{r}");
        assert!(r["size"].as_str().unwrap().starts_with("about "), "{r}");
        assert_eq!(r["rect"].as_array().unwrap().len(), 4, "{r}");
    }
    assert!(!ids.contains(&"connections"));
    assert_eq!(rows[0]["title"], "Agents");
    assert_eq!(rows[0]["size"], "about 4.2 MB");
    assert_eq!(st["sidebarActive"], "workbench.view.extensions");
}

#[test]
fn a_switched_off_feature_reads_disabled_with_enable() {
    let ((code, err), st) = run(r#"{"ferrum.features.remote": false}"#, "cmd workbench.view.extensions\nsettle", None);
    assert_eq!(code, Some(0), "{err}");
    let r = rows(&st).iter().find(|r| r["id"] == "remote").unwrap();
    assert_eq!(r["state"], "Disabled", "{r}");
    assert_eq!(r["buttons"], serde_json::json!(["Enable"]), "{r}");
}

#[test]
fn disable_button_turns_collaboration_off() {
    let st = run_ok("cmd workbench.view.extensions\nsettle\ndump-state $ROOT_DUMP\nclick-at /extensions/rows/1/buttonRects/0\nsettle");
    assert_eq!(st["features"]["collaboration"]["on"], false, "{}", st["features"]);
    let r = &rows(&st)[1];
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
    let st = run_ok("cmd workbench.view.extensions\nsettle\nkey down\nkey enter\nsettle");
    assert_eq!(st["features"]["collaboration"]["on"], false, "{}", st["features"]);
    assert_eq!(st["features"]["agents"]["on"], true);
    // Enter on the same row again turns it back on
    let st = run_ok("cmd workbench.view.extensions\nsettle\nkey down\nkey enter\nsettle\nkey enter\nsettle");
    assert_eq!(st["features"]["collaboration"]["on"], true, "{}", st["features"]);
    assert_eq!(rows(&st)[1]["state"], "Enabled");
}

/// The buttons go through `features::set`: with a session in use the question comes first and nothing
/// changes until it is answered.
#[test]
fn disable_asks_first_when_the_feature_is_in_use() {
    let ((code, err), st) = run_in(
        r#"{"ferrum.collab.listen": "loopback"}"#,
        "settle\ncmd workbench.test.featureEntry {\"feature\": \"collaboration\"}\nwait-state 10000 /collab/role \"host\"\ncmd workbench.view.extensions\nsettle\nclick-at /extensions/rows/1/buttonRects/0\nwait-for 5000 /modal != null",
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
    let st = run_ok("cmd workbench.view.extensions\nsettle\nwait 400\nsettle");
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
