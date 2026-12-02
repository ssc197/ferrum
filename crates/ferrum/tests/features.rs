//! The feature switches in the state dump, on the
//! real `ferrum` binary in scripted headless mode, with every directory a temporary one.

mod common;

use serde_json::Value;
use std::process::Command;

fn dump(settings: &str) -> Value {
    run(settings, &[], "settle", &[]).1
}

/// Run `body` (a script) on the real binary with the user settings `settings` and extra
/// files (relative to the config directory); returns (exit code and stderr, the final state).
fn run(settings: &str, files: &[(&str, &str)], body: &str, args: &[&std::path::Path]) -> ((Option<i32>, String), Value) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let (cfg, install) = (root.join("cfg"), root.join("install"));
    for d in [&cfg, &install, &root.join("home")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(cfg.join("settings.json"), settings).unwrap();
    for (name, text) in files {
        std::fs::write(cfg.join(name), text).unwrap();
    }
    // Restricted Mode for a folder argument (a folder with no decision gets the trust prompt).
    for a in args.iter().filter(|a| a.is_dir()) {
        ferrum::trust::record_to(&cfg.join("workspace-trust.json"), a, false).unwrap();
    }
    let state = root.join("state-dump.json");
    let script = root.join("script.txt");
    std::fs::write(&script, format!("{body}\ndump-state {}\n", state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--size").arg("1440x900").arg("--script").arg(&script).args(args);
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

/// `run` that must succeed.
fn run_ok(settings: &str, files: &[(&str, &str)], body: &str) -> Value {
    let ((code, err), st) = run(settings, files, body, &[]);
    assert_eq!(code, Some(0), "ferrum failed: {err}");
    st
}

fn off(id: &str) -> String {
    format!(r#"{{"ferrum.features.{id}": false}}"#)
}

fn ids(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|x| x["id"].as_str().map(str::to_string)).collect()
}

#[test]
fn dump_lists_the_five_switches() {
    let st = dump("{}");
    for id in ["agents", "collaboration", "vault", "remote", "languageServers"] {
        assert_eq!(st["features"][id]["on"], Value::Bool(true), "{id}");
    }
    assert_eq!(st["features"].as_object().unwrap().len(), 5);
    assert_eq!(st.pointer("/features/collaboration/on"), Some(&Value::Bool(true)));
}

#[test]
fn dump_shows_a_switch_that_is_off() {
    let st = dump(r#"{"ferrum.features.remote": false}"#);
    assert_eq!(st["features"]["remote"]["on"], Value::Bool(false));
    assert_eq!(st["features"]["agents"]["on"], Value::Bool(true));
}

#[cfg(target_os = "linux")]
#[test]
fn process_dump_counts_sockets() {
    let st = dump("{}");
    assert!(st.pointer("/process/sockets").is_some_and(Value::is_number), "{:?}", st.pointer("/process"));
}

#[test]
fn collaboration_off_has_no_commands() {
    let st = run_ok(&off("collaboration"), &[], "settle\ntry-cmd ferrum.collab.start\nsettle");
    assert_eq!(st["features"]["collaboration"]["commands"], 0);
    assert!(st["features"]["collaboration"]["registered"].as_u64().unwrap() > 0, "registered but filtered");
    let toasts = st["toasts"].to_string();
    assert!(toasts.contains("command 'ferrum.collab.start' not found"), "{toasts}");
    assert!(!ids(&st["titleBar"]["controls"]).contains(&"share".to_string()));
    let ctx = st["context"].as_array().unwrap();
    assert!(!ctx.iter().any(|k| k == "ferrum.feature.collaboration"), "{ctx:?}");
    assert!(ctx.iter().any(|k| k == "ferrum.feature.agents"), "{ctx:?}");
}

#[test]
fn agents_off_has_no_commands_views_or_chat_button() {
    let st = run_ok(&off("agents"), &[], "settle");
    assert_eq!(st["features"]["agents"]["commands"], 0);
    assert_eq!(st["auxViews"].as_array().unwrap().len(), 0, "{}", st["auxViews"]);
    assert!(!ids(&st["titleBar"]["controls"]).contains(&"chat".to_string()));
    // the customizations view and its commands are not there either
    assert!(!st["sidebarViews"].to_string().contains("agentCustomizations"));
}

#[test]
fn remote_off_has_no_commands_or_indicator() {
    let on = run_ok("{}", &[], "settle");
    assert!(on["statusById"].as_object().unwrap().keys().any(|k| k.contains("remote")), "{}", on["statusById"]);
    let st = run_ok(&off("remote"), &[], "settle\ntry-cmd ferrum.remote.reconnect\ntry-cmd workbench.action.remote.showMenu\nsettle");
    assert_eq!(st["features"]["remote"]["commands"], 0);
    assert!(!st["statusById"].as_object().unwrap().keys().any(|k| k.contains("remote")), "{}", st["statusById"]);
    assert!(!st["statusRects"].as_object().unwrap().keys().any(|k| k.contains("remote")));
    let toasts = st["toasts"].to_string();
    assert!(toasts.contains("command 'ferrum.remote.reconnect' not found"), "{toasts}");
}

#[test]
fn language_servers_off_has_no_lsp_commands_or_problems_panel() {
    let on = run_ok("{}", &[], "settle");
    assert!(on["panelViews"].to_string().contains("workbench.panel.markers"), "control: {}", on["panelViews"]);
    let st = run_ok(&off("languageServers"), &[], "settle\ntry-cmd editor.action.rename\ntry-cmd ferrum.lsp.restartServer\nsettle");
    assert_eq!(st["features"]["languageServers"]["commands"], 0);
    assert!(!st["panelViews"].to_string().contains("workbench.panel.markers"), "{}", st["panelViews"]);
    let toasts = st["toasts"].to_string();
    assert!(toasts.contains("command 'editor.action.rename' not found"), "{toasts}");
}

#[test]
fn all_on_registers_each_feature() {
    let st = dump("{}");
    for id in ["agents", "collaboration", "remote", "languageServers"] {
        let f = &st["features"][id];
        assert!(f["registered"].as_u64().unwrap() > 0, "{id}: {f}");
        assert_eq!(f["registered"], f["commands"], "{id}");
    }
    assert_eq!(st["features"]["vault"]["registered"], 0, "Vault registers nothing yet");
    let ctx = st["context"].as_array().unwrap();
    for id in ["agents", "collaboration", "remote", "languageServers"] {
        assert!(ctx.iter().any(|k| *k == format!("ferrum.feature.{id}")), "{id}: {ctx:?}");
    }
}

#[test]
fn first_run_commands_exist_with_agents_off() {
    let st = run_ok(&off("agents"), &[], "settle\ncmd ferrum.mode.chooseStartup\ncmd ferrum.test.firstRun\nsettle");
    assert_eq!(st["features"]["agents"]["commands"], 0);
    assert!(st["firstRun"].is_object(), "the test page opens: {}", st["firstRun"]);
}

#[test]
fn keybinding_of_a_disabled_feature_does_nothing() {
    let kb = r#"[{"key": "ctrl+alt+k", "command": "ferrum.collab.start"}]"#;
    let st = run_ok(&off("collaboration"), &[("keybindings.json", kb)], "settle\nkey ctrl+alt+k\nsettle");
    assert_eq!(st["toasts"].as_array().unwrap().len(), 0, "{}", st["toasts"]);
    assert_eq!(st["notifications"].as_array().unwrap().len(), 0);
}

#[test]
fn palette_lists_no_command_of_a_disabled_feature() {
    let body = "settle\ncmd workbench.action.showCommands\ntype Collaboration\nsettle";
    let on = run_ok("{}", &[], body);
    assert!(!on["quickInput"]["items"].as_array().unwrap().is_empty(), "control: {}", on["quickInput"]);
    let st = run_ok(&off("collaboration"), &[], body);
    assert_eq!(st["quickInput"]["items"].as_array().unwrap().len(), 0, "{}", st["quickInput"]["items"]);
}

/// Every switch off: the editor starts, opens a folder, edits, saves, searches, and the
/// terminal and source control work.
#[cfg(unix)]
#[test]
fn everything_off_the_core_editor_still_works() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("a.txt"), "needle one\n").unwrap();
    let _ = Command::new("git").arg("-C").arg(&ws).arg("init").output();
    let settings = r#"{"ferrum.features.agents": false, "ferrum.features.collaboration": false, "ferrum.features.vault": false,
        "ferrum.features.remote": false, "ferrum.features.languageServers": false,
        "terminal.integrated.shell.linux": "/bin/bash", "terminal.integrated.shellArgs.linux": ["--norc", "--noprofile"]}"#;
    // (the trust decision lives in the config directory the helper creates: Restricted Mode
    // is the default for an unknown folder, so the script answers nothing and runs on)
    let body = "settle\nadvance 500\ntype typed-\nadvance 500\nkey ctrl+s\nsettle\n\
        advance 500\nkey ctrl+shift+f\ntype needle\nwait-state /sidebarViews/1/state/results 1\n\
        cmd workbench.view.scm\nsettle\n\
        advance 500\nkey ctrl+`\nwait-term 20000 $\ntype echo core-works\\n\nwait-term 10000 \\ncore-works";
    let ((code, err), st) = run(settings, &[], body, &[&ws, &ws.join("a.txt")]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(std::fs::read_to_string(ws.join("a.txt")).unwrap(), "typed-needle one\n");
    for id in ["agents", "collaboration", "remote", "languageServers"] {
        assert_eq!(st["features"][id]["on"], false);
        assert_eq!(st["features"][id]["commands"], 0, "{id}");
    }
    assert_eq!(st["panelActive"], "terminal");
}
