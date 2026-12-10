//! The renderer setting `ferrum.window.renderer` on the real `ferrum` binary in scripted
//! headless mode. No test touches a GPU: `FERRUM_TEST_GPU_FAIL=1` makes every GPU start fail
//! before a driver is reached, and the config directory is a temporary one.

mod common;

use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;

const FALLBACK: &str = "The GPU renderer could not start. Ferrum is using the CPU renderer.";
const CHANGE: &str = "The renderer changes the next time Ferrum starts.";

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
}

fn env_with(user: Option<&str>, workspace: Option<&str>, trusted: bool) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("proj");
    let cfg = root.join("cfg");
    std::fs::create_dir_all(ws.join(".vscode")).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, trusted).unwrap();
    if let Some(u) = user {
        std::fs::write(cfg.join("settings.json"), u).unwrap();
    }
    if let Some(w) = workspace {
        std::fs::write(ws.join(".vscode/settings.json"), w).unwrap();
    }
    Env { _dir: dir, root, ws, cfg }
}

fn env(user: Option<&str>) -> Env {
    env_with(user, None, true)
}

/// Runs `script`; `renderer_env` is the value of FERRUM_RENDERER (None: not set).
fn run_env(e: &Env, renderer_env: Option<&str>, script: &str) -> Value {
    let sp = e.root.join("script.txt");
    let state = e.root.join("state-dump.json");
    let _ = std::fs::remove_file(&state);
    std::fs::write(&sp, format!("{script}\ndump-state {}\n", state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--size").arg("1440x900").arg("--script").arg(&sp).arg(&e.ws);
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("HOME", e.root.join("home"))
        .env("XDG_CONFIG_HOME", e.root.join("xdg-config"))
        .env("FERRUM_TEST_GPU_FAIL", "1")
        .env("FERRUM_LOG", "warn")
        .env_remove("FERRUM_RENDERER");
    if let Some(v) = renderer_env {
        cmd.env("FERRUM_RENDERER", v);
    }
    let out = common::output(&mut cmd);
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "ferrum failed: {text}");
    serde_json::from_str(&std::fs::read_to_string(&state).expect("state dump")).expect("json")
}

fn run(e: &Env, script: &str) -> Value {
    run_env(e, None, script)
}

fn notes(st: &Value) -> Vec<String> {
    st["notifications"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect()
}

#[test]
fn the_default_is_auto_and_says_nothing() {
    let st = run(&env(None), "settle");
    assert_eq!(st["renderer"]["backend"], "cpu");
    assert!(["auto", "fallback"].contains(&st["renderer"]["decidedBy"].as_str().unwrap()), "{}", st["renderer"]);
    assert_eq!(notes(&st), Vec::<String>::new(), "auto never announces the CPU renderer");
}

#[test]
fn the_cpu_setting_is_taken_from_the_user_file() {
    let st = run(&env(Some(r#"{"ferrum.window.renderer": "cpu"}"#)), "settle");
    assert_eq!(st["renderer"], json!({"backend": "cpu", "decidedBy": "setting"}));
    assert_eq!(notes(&st), Vec::<String>::new());
}

#[test]
fn a_gpu_that_cannot_start_ends_on_the_cpu_with_one_notice() {
    let st = run(&env(Some(r#"{"ferrum.window.renderer": "gpu"}"#)), "settle\nwait 300\nsettle");
    assert_eq!(st["renderer"], json!({"backend": "cpu", "decidedBy": "fallback"}));
    assert_eq!(notes(&st), [FALLBACK]);
}

#[test]
fn the_environment_beats_the_setting() {
    // env gpu over a cpu setting: asked, failed, announced.
    let st = run_env(&env(Some(r#"{"ferrum.window.renderer": "cpu"}"#)), Some("gpu"), "settle");
    assert_eq!(st["renderer"]["decidedBy"], "fallback");
    assert_eq!(notes(&st), [FALLBACK]);
    // env software over a gpu setting: the CPU renderer by the environment, no notice.
    let st = run_env(&env(Some(r#"{"ferrum.window.renderer": "gpu"}"#)), Some("software"), "settle");
    assert_eq!(st["renderer"], json!({"backend": "cpu", "decidedBy": "env"}));
    assert_eq!(notes(&st), Vec::<String>::new());
    // an invalid environment value is ignored: the setting decides.
    let st = run_env(&env(Some(r#"{"ferrum.window.renderer": "cpu"}"#)), Some("metal"), "settle");
    assert_eq!(st["renderer"]["decidedBy"], "setting");
}

#[test]
fn an_invalid_value_is_auto_and_the_editor_shows_the_default() {
    for bad in [r#""software""#, r#""GPU""#, "7", r#""""#] {
        let e = env(Some(&format!(r#"{{"ferrum.window.renderer": {bad}}}"#)));
        let st = run(&e, "settle\nkey ctrl+,\ntype @id:ferrum.window.renderer\nsettle");
        assert!(["auto", "fallback"].contains(&st["renderer"]["decidedBy"].as_str().unwrap()), "{bad}: {}", st["renderer"]);
        assert_eq!(notes(&st), Vec::<String>::new(), "{bad}");
        assert_eq!(st["settingsEditor"]["values"]["ferrum.window.renderer"], "auto", "{bad}");
    }
}

#[test]
fn a_folders_value_is_ignored_trusted_or_not() {
    for trusted in [true, false] {
        let e = env_with(None, Some(r#"{"ferrum.window.renderer": "gpu"}"#), trusted);
        let st = run(&e, "settle");
        assert_ne!(st["renderer"]["decidedBy"], "fallback", "trusted {trusted}: the folder asked for the GPU");
        assert_ne!(st["renderer"]["decidedBy"], "setting", "trusted {trusted}");
        assert_eq!(notes(&st), Vec::<String>::new(), "trusted {trusted}");
        // ... and the user's own value still wins over the folder's.
        let e = env_with(Some(r#"{"ferrum.window.renderer": "cpu"}"#), Some(r#"{"ferrum.window.renderer": "gpu"}"#), trusted);
        let st = run(&e, "settle");
        assert_eq!(st["renderer"], json!({"backend": "cpu", "decidedBy": "setting"}), "trusted {trusted}");
    }
}

#[test]
fn a_change_while_running_says_so_once_and_only_for_a_real_change() {
    let e = env(Some(r#"{"ferrum.window.renderer": "cpu"}"#));
    let f = e.cfg.join("settings.json");
    let w = |v: &str| format!("write-file {} {{\"ferrum.window.renderer\": \"{v}\"}}\n", f.display());
    // cpu -> cpu (rewritten) and cpu -> auto (the CPU here): nothing.
    let st = run(&e, &format!("settle\n{}wait 400\n{}wait 400\nsettle", w("cpu"), w("auto")));
    assert!(!notes(&st).contains(&CHANGE.to_string()), "{:?}", notes(&st));
    // cpu -> gpu: once; gpu again: still once; back to cpu: nothing more.
    let st = run(&e, &format!("settle\n{}wait-state 10000 /notifications [\"{CHANGE}\"]\n{}wait 400\n{}wait 400\nsettle", w("gpu"), w("gpu"), w("cpu")));
    assert_eq!(notes(&st), [CHANGE]);
}

#[test]
fn nothing_is_said_at_start_for_a_value_that_differs_from_the_default() {
    let st = run(&env(Some(r#"{"ferrum.window.renderer": "cpu"}"#)), "settle\nwait 300\nsettle");
    assert_eq!(notes(&st), Vec::<String>::new());
}

#[test]
fn the_about_line_shows_the_renderer_and_what_decided_it() {
    let about = |e: &Env, renderer_env: Option<&str>| {
        let st = run_env(e, renderer_env, "settle\ncmd workbench.action.showAboutDialog\nsettle");
        notes(&st).into_iter().find(|n| n.starts_with("Ferrum ")).unwrap_or_default()
    };
    let cpu = env(Some(r#"{"ferrum.window.renderer": "cpu"}"#));
    assert!(about(&cpu, None).ends_with("Renderer: CPU"), "{}", about(&cpu, None));
    assert!(about(&cpu, Some("software")).ends_with("Renderer: CPU (set by FERRUM_RENDERER)"));
    let gpu = env(Some(r#"{"ferrum.window.renderer": "gpu"}"#));
    assert!(about(&gpu, None).ends_with("Renderer: CPU (the GPU renderer could not start)"), "{}", about(&gpu, None));
    let auto = about(&env(None), None);
    assert!(auto.ends_with("Renderer: CPU (chosen automatically)") || auto.ends_with("(the GPU renderer could not start)"), "{auto}");
    let auto_sw = about(&env(None), Some("auto"));
    assert!(auto_sw.contains("Renderer: CPU"), "{auto_sw}");
}

#[test]
fn the_settings_editor_offers_the_three_values_as_a_dropdown() {
    let e = env(Some("{}"));
    let k = "ferrum.window.renderer";
    let script = format!(
        "settle\nkey ctrl+,\ntype @id:{k}\nsettle\nclick-at /settingsEditor/controls/{k}\nsettle\n\
         assert-state /contextMenu/0 \"Auto\"\nassert-state /contextMenu/1 \"CPU\"\nassert-state /contextMenu/2 \"GPU\"\n\
         click-at /popupMenu/rows/2\nsettle"
    );
    run(&e, &script);
    let v: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    assert_eq!(v[k], "gpu", "{v}");
    // The Workspace scope does not list it.
    let st = run(&e, "settle\nkey ctrl+,\nclick-at /settingsEditor/scopes/workspace\nsettle\nclick-at /settingsEditor/search\ntype renderer\nsettle");
    let vis: Vec<String> = st["settingsEditor"]["visible"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
    assert!(!vis.contains(&k.to_string()), "{vis:?}");
}

#[test]
fn an_invalid_environment_value_leaves_the_setting_in_charge() {
    let st = run_env(&env(Some(r#"{"ferrum.window.renderer": "gpu"}"#)), Some("metal"), "settle");
    assert_eq!(st["renderer"], json!({"backend": "cpu", "decidedBy": "fallback"}));
    assert_eq!(notes(&st), [FALLBACK]);
}

#[test]
fn a_reload_that_does_not_touch_the_key_says_nothing() {
    let e = env(Some(r#"{"ferrum.window.renderer": "cpu"}"#));
    let f = e.cfg.join("settings.json").display().to_string();
    let script = format!(
        "settle\nwrite-file {f} {{\"ferrum.window.renderer\": \"cpu\", \"editor.tabSize\": 2}}\nwait 600\nwrite-file {f} {{\"ferrum.window.renderer\": \"cpu\", \"editor.tabSize\": 3}}\nwait 600\nsettle"
    );
    let st = run(&e, &script);
    assert_eq!(notes(&st), Vec::<String>::new());
}
