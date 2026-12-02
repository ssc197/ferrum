//! The feature switches in the state dump, on the
//! real `ferrum` binary in scripted headless mode, with every directory a temporary one.

mod common;

use serde_json::Value;
use std::process::Command;

fn dump(settings: &str) -> Value {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let (cfg, install) = (root.join("cfg"), root.join("install"));
    for d in [&cfg, &install, &root.join("home")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(cfg.join("settings.json"), settings).unwrap();
    let state = root.join("state-dump.json");
    let script = root.join("script.txt");
    std::fs::write(&script, format!("settle\ndump-state {}\n", state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--size").arg("1440x900").arg("--script").arg(&script);
    cmd.env("FERRUM_CONFIG_DIR", &cfg)
        .env("FERRUM_STATE_DIR", cfg.join("state"))
        .env("FERRUM_COMPONENTS_DIR", root.join("components"))
        .env("FERRUM_INSTALL_DIR", &install)
        .env("HOME", root.join("home"))
        .env("FERRUM_LOG", "warn")
        .env_remove("FERRUM_TEST_COMPONENTS_MANIFEST");
    let out = common::output(&mut cmd);
    assert_eq!(out.status.code(), Some(0), "ferrum failed: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_str(&std::fs::read_to_string(&state).expect("a state dump")).unwrap()
}

#[test]
fn dump_lists_the_five_switches() {
    let st = dump("{}");
    for id in ["agents", "collaboration", "vault", "remote", "languageServers"] {
        assert_eq!(st["features"][id]["on"], Value::Bool(true), "{id}");
        assert_eq!(st["features"][id]["commands"], 0, "{id}");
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
