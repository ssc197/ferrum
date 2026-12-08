//! The Settings editor: a tab with search, the User /
//! Workspace scopes, the Modified indicator, Reset, sections and the controls of the
//! settings schema, on the real `ferrum` binary in scripted headless mode.
//!
//! `FERRUM_SHOTS=<dir> cargo test -p ferrum --test settings_ui -- --ignored screenshots`
//! writes the screenshots.

mod common;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    cfg: PathBuf,
}

fn env_with(user: Option<&str>, trusted: bool) -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("proj");
    let cfg = root.join("cfg");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(ws.join("src/main.rs"), "fn main() {}\n").unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, trusted).unwrap();
    if let Some(u) = user {
        std::fs::write(cfg.join("settings.json"), u).unwrap();
    }
    Env { _dir: dir, root, ws, cfg }
}

fn env(user: Option<&str>) -> Env {
    env_with(user, true)
}

fn run_args(e: &Env, args: &[&Path], script: &str, shot: Option<&Path>) -> (i32, String, Value) {
    let sp = e.root.join("script.txt");
    let state = e.root.join("state-dump.json");
    let _ = std::fs::remove_file(&state);
    std::fs::write(&sp, format!("{script}\ndump-state {}\n", state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    match shot {
        Some(p) => cmd.arg("--screenshot").arg(p),
        None => cmd.arg("--no-render"),
    };
    cmd.arg("--size").arg("1440x900").arg("--script").arg(&sp);
    for a in args {
        cmd.arg(a);
    }
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.cfg.join("state"))
        .env("HOME", e.root.join("home"))
        .env("FERRUM_ROUTINES_OS_LOG", e.root.join("os.log"))
        .env("XDG_CONFIG_HOME", e.root.join("xdg-config"))
        .env("FERRUM_LOG", "warn");
    let out = common::output(&mut cmd);
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let st = std::fs::read_to_string(&state).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    (out.status.code().unwrap_or(-1), text, st)
}

/// Runs `script` in a window on the folder (no file open).
fn run(e: &Env, script: &str) -> Value {
    let (code, out, st) = run_args(e, &[&e.ws], script, None);
    assert_eq!(code, 0, "ferrum failed: {out}");
    st
}

fn user_file(e: &Env) -> String {
    std::fs::read_to_string(e.cfg.join("settings.json")).unwrap_or_default()
}

fn keys(v: &Value) -> Vec<String> {
    v.as_array().unwrap_or_else(|| panic!("not an array: {v}")).iter().map(|x| x.as_str().unwrap().to_string()).collect()
}

#[test]
fn ctrl_comma_opens_the_settings_tab_in_the_user_scope() {
    let e = env(None);
    let st = run(&e, "settle\nkey ctrl+,\nsettle");
    let s = &st["settingsEditor"];
    assert_eq!(s["scope"], "user", "{s}");
    let tabs = st["editorGroups"][0]["tabs"].as_array().unwrap();
    assert_eq!(tabs.len(), 1, "{tabs:?}");
    assert_eq!(tabs[0]["title"], "Settings");
    assert_eq!(tabs[0]["kind"], "settings");
    // The list starts with Commonly used, the colour theme first.
    assert_eq!(s["visible"][0], "workbench.colorTheme", "{s}");
    assert_eq!(s["category"], "common", "{s}");
    // Opening again focuses the same tab.
    let st = run(&e, "settle\nkey ctrl+,\nsettle\ncmd workbench.action.files.newUntitledFile\nkey ctrl+,\nsettle");
    let tabs = st["editorGroups"][0]["tabs"].as_array().unwrap();
    assert_eq!(tabs.iter().filter(|t| t["kind"] == "settings").count(), 1, "{tabs:?}");
    assert_eq!(tabs.iter().find(|t| t["active"] == true).unwrap()["kind"], "settings");
    // The JSON command stays.
    let st = run(&e, "settle\ncmd workbench.action.openSettingsJson\nsettle");
    assert!(st["active"]["path"].as_str().unwrap().ends_with("settings.json"), "{}", st["active"]);
}

#[test]
fn typing_minimap_lists_exactly_the_minimap_settings() {
    let e = env(None);
    let st = run(&e, "settle\nkey ctrl+,\ntype minimap\nsettle");
    let s = &st["settingsEditor"];
    assert_eq!(s["query"], "minimap");
    let mut got = keys(&s["visible"]);
    got.sort();
    let mut want = vec![
        "editor.minimap.enabled",
        "editor.minimap.maxColumn",
        "editor.minimap.renderCharacters",
        "editor.minimap.scale",
        "editor.minimap.showSlider",
        "editor.minimap.side",
        "editor.minimap.size",
    ];
    want.sort();
    assert_eq!(got, want, "{s}");
    assert_eq!(s["heading"], "7 settings found", "{s}");
    // Every word must match; nothing found says so.
    let st = run(&e, "settle\nkey ctrl+,\ntype minimap side\nsettle");
    // The key match first, then the description match ("…at the side of the editor").
    assert_eq!(keys(&st["settingsEditor"]["visible"]), ["editor.minimap.side", "editor.minimap.enabled"]);
    let st = run(&e, "settle\nkey ctrl+,\ntype zzzqqq\nsettle");
    assert_eq!(st["settingsEditor"]["visible"], json!([]));
    assert_eq!(st["settingsEditor"]["heading"], "No settings found");
    // `openSettings` with a query; Escape clears it.
    let st = run(&e, "settle\ncmd workbench.action.openSettings \"@id:editor.tabSize\"\nsettle");
    assert_eq!(keys(&st["settingsEditor"]["visible"]), ["editor.tabSize"]);
    let st = run(&e, "settle\ncmd workbench.action.openSettings \"@id:editor.tabSize\"\nkey escape\nsettle");
    assert_eq!(st["settingsEditor"]["query"], "");
}

#[test]
fn the_switch_writes_the_user_file_keeping_its_comments() {
    let e = env(Some("// mine\n{\n  // big\n  \"editor.fontSize\": 15\n}\n"));
    let st = run(&e, "settle\nkey ctrl+,\ntype minimap enabled\nsettle\nclick-at /settingsEditor/controls/editor.minimap.enabled\nsettle");
    let t = user_file(&e);
    assert!(t.contains("\"editor.minimap.enabled\": false"), "{t}");
    assert!(t.contains("// mine") && t.contains("// big"), "{t}");
    let s = &st["settingsEditor"];
    assert!(keys(&s["modified"]).contains(&"editor.minimap.enabled".to_string()), "{s}");
    assert_eq!(s["values"]["editor.minimap.enabled"], false, "{s}");
}

#[test]
fn reset_removes_the_key_from_the_file() {
    let e = env(Some("{\n  // keep\n  \"editor.tabSize\": 2,\n  \"editor.fontSize\": 15\n}\n"));
    let st = run(
        &e,
        "settle\nkey ctrl+,\ntype @id:editor.tabSize\nsettle\nassert-state /settingsEditor/modified [\"editor.tabSize\"]\nclick-at /settingsEditor/rows/0/rect\nsettle\nclick-at /settingsEditor/gear\nsettle\nassert-state /contextMenu/0 \"Reset Setting\"\nclick-at /popupMenu/rows/0\nsettle",
    );
    let t = user_file(&e);
    assert!(!t.contains("tabSize"), "{t}");
    assert!(t.contains("// keep") && t.contains("\"editor.fontSize\": 15"), "{t}");
    assert_eq!(st["settingsEditor"]["modified"], json!([]));
    assert_eq!(st["settingsEditor"]["values"]["editor.tabSize"], 4);
}

#[test]
fn the_workspace_scope_writes_the_folder_file_and_hides_user_only_keys() {
    let e = env(None);
    let st = run(&e, "settle\nkey ctrl+,\nclick-at /settingsEditor/scopes/workspace\nsettle\nclick-at /settingsEditor/search\ntype agent\nsettle");
    let s = &st["settingsEditor"];
    assert_eq!(s["query"], "agent", "{s}");
    assert_eq!(s["scope"], "workspace", "{s}");
    assert!(keys(&s["visible"]).iter().all(|k| !k.starts_with("ferrum.agent.") && !k.starts_with("ferrum.collab.")), "{s}");
    let st = run(&e, "settle\nkey ctrl+,\nclick-at /settingsEditor/scopes/workspace\nsettle\nclick-at /settingsEditor/search\ntype minimap enabled\nsettle\nclick-at /settingsEditor/controls/editor.minimap.enabled\nsettle");
    let w = std::fs::read_to_string(e.ws.join(".vscode/settings.json")).unwrap();
    assert!(w.contains("\"editor.minimap.enabled\": false"), "{w}");
    assert!(!user_file(&e).contains("minimap"), "the user file is not touched");
    assert_eq!(keys(&st["settingsEditor"]["modified"]), ["editor.minimap.enabled"]);
    // The user scope lists the agent settings.
    let st = run(&e, "settle\nkey ctrl+,\ntype agent enabled\nsettle");
    assert!(keys(&st["settingsEditor"]["visible"]).contains(&"ferrum.agent.enabled".to_string()));
}

#[test]
fn without_a_folder_the_workspace_scope_is_disabled() {
    let e = env(None);
    let (code, out, st) = run_args(&e, &[], "settle\nkey ctrl+,\nsettle\nclick-at /settingsEditor/scopes/workspace\nsettle", None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(st["settingsEditor"]["scope"], "user");
    assert_eq!(st["settingsEditor"]["workspaceEnabled"], false);
}

#[test]
fn restricted_mode_marks_the_settings_it_ignores() {
    let e = env_with(None, false);
    std::fs::create_dir_all(e.ws.join(".vscode")).unwrap();
    std::fs::write(e.ws.join(".vscode/settings.json"), r#"{"editor.formatOnSave": true, "editor.tabSize": 3}"#).unwrap();
    // Untrusted: the trust dialog is answered "Don't Trust" (Restricted Mode).
    let (code, out, st) = run_args(
        &e,
        &[&e.ws],
        "settle\nassert-state /modal null\ncmd workbench.action.openWorkspaceSettings\ntype format on save\nsettle",
        None,
    );
    assert_eq!(code, 0, "{out}");
    let s = &st["settingsEditor"];
    assert_eq!(s["scope"], "workspace", "{s}");
    assert_eq!(st["trust"]["trusted"], false, "{}", st["trust"]);
    assert_eq!(s["notes"]["editor.formatOnSave"], "Ignored in Restricted Mode", "{s}");
    // What the file says is shown and marked modified, as in settings.json.
    assert_eq!(s["values"]["editor.formatOnSave"], true, "{s}");
    assert!(keys(&s["modified"]).contains(&"editor.formatOnSave".to_string()), "{s}");
}

#[test]
fn modified_lists_the_settings_of_the_scope() {
    let e = env(Some(r#"{"files.autoSave": "afterDelay", "editor.tabSize": 4}"#));
    let st = run(&e, "settle\nkey ctrl+,\ntype @modified\nsettle");
    let mut got = keys(&st["settingsEditor"]["visible"]);
    got.sort();
    // Modified = present in the file, even when equal to the default (VS Code's rule).
    assert_eq!(got, ["editor.tabSize", "files.autoSave"], "{}", st["settingsEditor"]);
}

#[test]
fn edit_as_json_opens_the_scope_file() {
    let e = env(Some("{}"));
    let st = run(&e, "settle\nkey ctrl+,\nclick-at /settingsEditor/editAsJson\nsettle");
    let p = st["active"]["path"].as_str().unwrap();
    assert!(p.ends_with("cfg/settings.json"), "{p}");
    let tabs = st["editorGroups"][0]["tabs"].as_array().unwrap();
    assert!(tabs.iter().any(|t| t["kind"] == "settings"), "the Settings tab stays: {tabs:?}");
    let st = run(&e, "settle\nkey ctrl+,\nclick-at /settingsEditor/scopes/workspace\nclick-at /settingsEditor/editAsJson\nsettle");
    let p = st["active"]["path"].as_str().unwrap();
    assert!(p.ends_with(".vscode/settings.json"), "{p}");
}

#[test]
fn an_external_edit_updates_the_shown_value() {
    let e = env(Some(r#"{"editor.tabSize": 2}"#));
    let path = e.cfg.join("settings.json");
    let st = run(
        &e,
        &format!(
            "settle\nkey ctrl+,\ntype @id:editor.tabSize\nsettle\nassert-state /settingsEditor/values/editor.tabSize 2\nwrite-file {} {{\"editor.tabSize\": 7}}\nwait-state /settingsEditor/values/editor.tabSize 7\nsettle",
            path.display()
        ),
    );
    assert_eq!(st["settingsEditor"]["values"]["editor.tabSize"], 7);
}

#[test]
fn a_file_with_errors_refuses_the_write_with_a_toast() {
    let e = env(Some("{ \"editor.fontSize\": 15, broken"));
    let st = run(&e, "settle\nkey ctrl+,\ntype minimap enabled\nsettle\nclick-at /settingsEditor/controls/editor.minimap.enabled\nsettle");
    assert_eq!(user_file(&e), "{ \"editor.fontSize\": 15, broken", "the file is not touched");
    let n = st["notifications"].as_array().unwrap();
    assert!(n.iter().any(|t| t.as_str().unwrap().contains("Could not save")), "{n:?}");
    // The control snaps back.
    assert_eq!(st["settingsEditor"]["values"]["editor.minimap.enabled"], true);
}

#[test]
fn a_number_field_checks_and_commits_on_enter() {
    let e = env(Some("{}"));
    let st = run(&e, "settle\nkey ctrl+,\ntype @id:editor.tabSize\nsettle\nclick-at /settingsEditor/controls/editor.tabSize\nkey ctrl+a\ntype 99\nkey enter\nsettle");
    assert!(!user_file(&e).contains("tabSize"), "{}", user_file(&e));
    assert!(st["settingsEditor"]["error"].as_str().unwrap().contains("less than"), "{}", st["settingsEditor"]);
    let st = run(&e, "settle\nkey ctrl+,\ntype @id:editor.tabSize\nsettle\nclick-at /settingsEditor/controls/editor.tabSize\nkey ctrl+a\ntype 2\nkey enter\nsettle");
    let v: Value = serde_json::from_str(&user_file(&e)).unwrap();
    assert_eq!(v["editor.tabSize"], 2, "{v}");
    assert_eq!(st["settingsEditor"]["values"]["editor.tabSize"], 2);
}

#[test]
fn an_enum_menu_sets_the_value() {
    let e = env(Some("{}"));
    run(&e, "settle\nkey ctrl+,\ntype @id:files.autoSave\nsettle\nclick-at /settingsEditor/controls/files.autoSave\nsettle\nassert-state /contextMenu/1 \"afterDelay\"\nclick-at /popupMenu/rows/1\nsettle");
    let v: Value = serde_json::from_str(&user_file(&e)).unwrap();
    assert_eq!(v["files.autoSave"], "afterDelay", "{v}");
}

/// The asking mode is called Manual; the setting's value stays
/// `ask`, so existing settings keep working and older builds still read what is written.
#[test]
fn the_asking_mode_is_shown_as_manual_and_stored_as_ask() {
    let e = env(Some(r#"{"ferrum.agent.claude.defaultMode": "plan"}"#));
    let k = "ferrum.agent.claude.defaultMode";
    run(&e, &format!("settle\nkey ctrl+,\ntype @id:{k}\nsettle\nclick-at /settingsEditor/controls/{k}\nsettle\nassert-state /contextMenu/0 \"Manual\"\nassert-state /contextMenu/1 \"Auto-edit\"\nclick-at /popupMenu/rows/0\nsettle"));
    let v: Value = serde_json::from_str(&user_file(&e)).unwrap();
    assert_eq!(v[k], "ask", "{v}");
    let k = "ferrum.agent.codex.defaultMode";
    run(&e, &format!("settle\nkey ctrl+,\ntype @id:{k}\nsettle\nclick-at /settingsEditor/controls/{k}\nsettle\nassert-state /contextMenu/0 \"Read-only\"\nassert-state /contextMenu/1 \"Manual\"\nclick-at /popupMenu/rows/1\nsettle"));
    let v: Value = serde_json::from_str(&user_file(&e)).unwrap();
    assert_eq!(v[k], "ask", "{v}");
}

#[test]
fn a_theme_card_changes_the_theme() {
    let e = env(None);
    let st = run(&e, "settle\nkey ctrl+,\nsettle\nclick-at /settingsEditor/themeCards/1/rect\nsettle");
    let name = st["settingsEditor"]["themeCards"][1]["name"].as_str().unwrap().to_string();
    assert_eq!(st["theme"], name.as_str());
    assert_eq!(st["settingsEditor"]["themeCards"][1]["current"], true);
    let v: Value = serde_json::from_str(&user_file(&e)).unwrap();
    assert_eq!(v["workbench.colorTheme"], name.as_str());
}

#[test]
fn density_changes_the_row_heights() {
    let e = env(None);
    let st = run(&e, "settle\nkey ctrl+,\ntype density\nsettle\nclick-at /settingsEditor/segments/ferrum.density/compact\nsettle");
    assert_eq!(st["layout"]["density"], "compact");
    assert_eq!(st["layout"]["rowH"], 22.0);
    let v: Value = serde_json::from_str(&user_file(&e)).unwrap();
    assert_eq!(v["ferrum.density"], "compact");
}

#[test]
fn navigation_jumps_to_a_category() {
    let e = env(None);
    let st = run(&e, "settle\nkey ctrl+,\nsettle\nclick-at /settingsEditor/nav/terminal\nsettle");
    let s = &st["settingsEditor"];
    assert_eq!(s["category"], "terminal", "{s}");
    assert!(s["scroll"].as_f64().unwrap() > 0.0, "{s}");
}

#[test]
fn the_keyboard_alone_reaches_a_switch() {
    let e = env(Some("{}"));
    // Search (focused on open) -> scope -> Edit as JSON -> navigation -> the list. In the
    // list, Down moves between settings and Space toggles a switch.
    let st = run(
        &e,
        "settle\nkey ctrl+,\nsettle\nassert-state /settingsEditor/focusPart \"search\"\nkey tab\nassert-state /settingsEditor/focusPart \"scope\"\nkey tab\nassert-state /settingsEditor/focusPart \"editAsJson\"\nkey tab\nassert-state /settingsEditor/focusPart \"nav\"\nkey tab\nassert-state /settingsEditor/focusPart \"list\"\nassert-state /settingsEditor/focused \"workbench.colorTheme\"\nkey down\nkey down\nkey down\nassert-state /settingsEditor/focused \"editor.minimap.enabled\"\nkey space\nsettle\nkey ctrl+f\nassert-state /settingsEditor/focusPart \"search\"",
    );
    let v: Value = serde_json::from_str(&user_file(&e)).unwrap();
    assert_eq!(v["editor.minimap.enabled"], false, "{v}");
    assert_eq!(st["settingsEditor"]["focused"], "editor.minimap.enabled");
}

#[test]
fn the_settings_tab_is_idle() {
    let e = env(None);
    let a = e.root.join("a.json");
    let st = run(&e, &format!("key ctrl+,\nblur\nsettle\ndump-state {}\nwait 4000", a.display()));
    let a: Value = serde_json::from_str(&std::fs::read_to_string(&a).unwrap()).unwrap();
    assert!(a["settingsEditor"].is_object());
    assert_eq!(a["redraws"], st["redraws"], "the idle Settings tab repainted");
    assert_eq!(a["wakes"], st["wakes"], "the idle Settings tab woke the UI");
}

#[test]
fn closing_the_settings_tab_needs_no_prompt() {
    let e = env(None);
    let st = run(&e, "settle\nkey ctrl+,\nsettle\nkey ctrl+w\nsettle");
    assert_eq!(st["editorGroups"][0]["tabs"], json!([]));
    assert!(st["settingsEditor"].is_null());
    assert!(st["modal"].is_null());
}

/// The window state keeps the Settings tab as a tab kind; reopening the folder restores it
/// (the journal never sees it: it is not a document).
#[test]
fn the_window_state_restores_the_settings_tab() {
    let e = env(None);
    let (code, out, _) = run_args(&e, &[&e.ws, &e.ws.join("src/main.rs")], "settle\nkey ctrl+,\nsettle", None);
    assert_eq!(code, 0, "{out}");
    // Reopen the folder from an empty window (the welcome page's recent list).
    let (code, out, st) = run_args(&e, &[], "settle\nwait-state 5000 /welcome/recent/0/name \"proj\"\nclick-at /welcome/recent/0/rect\nsettle", None);
    assert_eq!(code, 0, "{out}");
    let tabs = st["editorGroups"][0]["tabs"].as_array().unwrap();
    let kinds: Vec<&str> = tabs.iter().map(|t| t["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["editor", "settings"], "{tabs:?}");
    assert_eq!(tabs[1]["active"], true, "{tabs:?}");
    assert_eq!(st["settingsEditor"]["scope"], "user");
}

#[test]
#[ignore]
fn screenshots() {
    let dir = PathBuf::from(std::env::var("FERRUM_SHOTS").expect("FERRUM_SHOTS"));
    std::fs::create_dir_all(&dir).unwrap();
    let e = env(Some("// mine\n{\n  \"editor.tabSize\": 2,\n  \"files.autoSave\": \"afterDelay\"\n}\n"));
    let shot = |name: &str, script: &str| {
        let path = dir.join(format!("d7-{name}.png"));
        let (code, out, _) = run_args(&e, &[&e.ws], script, Some(&path));
        if code != 0 {
            eprintln!("shot {name} failed: {out}");
        }
    };
    shot("settings", "settle\nkey ctrl+,\nsettle");
    shot("settings-search", "settle\nkey ctrl+,\ntype minimap\nsettle");
    shot("settings-modified", "settle\nkey ctrl+,\ntype @modified\nsettle\nkey tab\nkey tab\nkey tab\nkey tab\nsettle");
    shot("settings-editor", "settle\nkey ctrl+,\nsettle\nclick-at /settingsEditor/nav/editor\nsettle");
    shot("settings-workspace", "settle\nkey ctrl+,\nclick-at /settingsEditor/scopes/workspace\nsettle");
}

/// A click on a built-in feature's switch in the Settings editor asks first when the feature is in use.
#[cfg(target_os = "linux")]
#[test]
fn the_feature_switch_in_the_editor_asks_before_ending_a_session() {
    let e = env(Some(r#"{"ferrum.collab.listen": "loopback"}"#));
    let set = |v: bool| format!("cmd settings.action.setValue {{\"key\": \"ferrum.features.collaboration\", \"value\": {v}}}\n");
    let host = "cmd workbench.test.featureEntry {\"feature\": \"collaboration\"}\nwait-state 10000 /collab/role \"host\"\n";
    // Cancel: the session goes on and the file does not say off
    let script = format!("settle\n{host}{}wait-for 5000 /modal != null\nadvance 500\nkey enter\nwait 500", set(false));
    let (code, out, st) = run_args(&e, &[&e.ws], &script, None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(st["collab"]["role"], "host", "{}", st["collab"]);
    assert_eq!(st["features"]["collaboration"]["on"], true);
    let file: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    assert_ne!(file["ferrum.features.collaboration"], json!(false), "{file}");
    // the question, and its primary button
    let modal = e.root.join("modal.json");
    let script = format!(
        "settle\n{host}{}wait-for 5000 /modal != null\ndump-state {}\nadvance 500\nkey left\nkey enter\nwait-state 10000 /collab/role \"none\"\nwait 500",
        set(false),
        modal.display()
    );
    let (code, out, st) = run_args(&e, &[&e.ws], &script, None);
    assert_eq!(code, 0, "{out}");
    let m: Value = serde_json::from_str(&std::fs::read_to_string(&modal).unwrap()).unwrap();
    assert_eq!(m["modal"]["message"], "End the collaboration session to turn Collaboration off?", "{}", m["modal"]);
    assert_eq!(st["features"]["collaboration"]["on"], false);
    let file: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
    assert_eq!(file["ferrum.features.collaboration"], false);
}

/// Reset on a feature switch removes the key (also when the feature is already on) and turns an off
/// feature on, with no question.
#[cfg(target_os = "linux")]
#[test]
fn reset_on_a_feature_switch_removes_the_key() {
    let reset = "cmd settings.action.resetSetting {\"key\": \"ferrum.features.collaboration\"}\nwait 500\n";
    for (user, on_before) in [(r#"{"ferrum.features.collaboration": false}"#, false), (r#"{"ferrum.features.collaboration": true}"#, true)] {
        let e = env(Some(user));
        let (code, out, st) = run_args(&e, &[&e.ws], &format!("settle\n{reset}"), None);
        assert_eq!(code, 0, "{out}");
        let file: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
        assert!(file.get("ferrum.features.collaboration").is_none(), "{on_before}: {file}");
        assert_eq!(st["features"]["collaboration"]["on"], true, "{on_before}");
        assert!(st["modal"].is_null());
    }
}

/// The older switch `ferrum.agent.enabled: false` keeps Agents off: ticking the Agents switch (or
/// resetting it) in the editor turns Agents on and clears the old key.
#[cfg(target_os = "linux")]
#[test]
fn the_agents_switch_in_the_editor_clears_the_old_agent_enabled_key() {
    let steps = [
        "cmd settings.action.setValue {\"key\": \"ferrum.features.agents\", \"value\": true}\n",
        "cmd settings.action.resetSetting {\"key\": \"ferrum.features.agents\"}\n",
    ];
    for step in steps {
        let e = env(Some(r#"{"ferrum.agent.enabled": false}"#));
        let (code, out, st) = run_args(&e, &[&e.ws], &format!("settle\n{step}wait 800"), None);
        assert_eq!(code, 0, "{out}");
        assert_eq!(st["features"]["agents"]["on"], true, "{step}: Agents stayed off");
        let file: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap()).unwrap();
        assert!(file.get("ferrum.agent.enabled").is_none(), "{step}: {file}");
        if step.contains("reset") {
            assert!(file.get("ferrum.features.agents").is_none(), "{file}");
        }
    }
}

/// The older key `ferrum.agent.enabled` set to false in the editor is the Agents switch: with a
/// scheduled routine enabled it asks the same question first, and Cancel leaves Agents on and writes
/// nothing.
#[cfg(target_os = "linux")]
#[test]
fn the_old_agent_enabled_key_set_to_false_asks_like_the_switch() {
    use ferrum_agent::routines::{AgentKind, Routine, Schedule, Where};
    let e = env(None);
    let r = Routine {
        id: "r0000000000a1".into(),
        name: "Tidy".into(),
        folder: e.ws.display().to_string(),
        host: None,
        agent: AgentKind::Claude,
        prompt: "x".into(),
        mode: "acceptEdits".into(),
        schedule: Schedule::Weekdays { hh: 9, mm: 0 },
        enabled: true,
        run_if_missed: false,
        notify_success: false,
        when_closed: false,
        place: Where::Local,
        since: 0,
        created: 0,
    };
    ferrum_agent::routines::store::Store::at_config(&e.cfg).save(&[r]).unwrap();
    let set = "cmd settings.action.setValue {\"key\": \"ferrum.agent.enabled\", \"value\": false}\n";
    let (code, out, st) = run_args(&e, &[&e.ws], &format!("settle\n{set}wait 800"), None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(st["modal"]["message"], "1 scheduled routine will stop.", "no question: {}", st["modal"]);
    assert_eq!(st["features"]["agents"]["on"], true, "Agents went off before the answer");
    // Cancel: Agents stays on and the file does not turn it off
    let (code, out, st) = run_args(&e, &[&e.ws], &format!("settle\n{set}wait-for 5000 /modal != null\nadvance 500\nkey enter\nwait 500"), None);
    assert_eq!(code, 0, "{out}");
    assert_eq!(st["features"]["agents"]["on"], true);
    let file: Value = serde_json::from_str(&user_file(&e)).unwrap();
    assert!(file.get("ferrum.agent.enabled").is_none(), "{file}");
    assert_ne!(file["ferrum.features.agents"], json!(false), "{file}");
}

/// "Agents may propose keys" is a user setting: the user scope lists it with
/// its title, the Workspace scope does not.
#[test]
fn the_workspace_scope_does_not_list_the_setting() {
    let e = env(None);
    let key = "ferrum.vault.agentsProposeKeys";
    let st = run(&e, "settle\nkey ctrl+,\nclick-at /settingsEditor/scopes/workspace\nsettle\nclick-at /settingsEditor/search\ntype propose keys\nsettle");
    let s = &st["settingsEditor"];
    assert_eq!(s["scope"], "workspace", "{s}");
    assert!(!keys(&s["visible"]).contains(&key.to_string()), "{s}");
    let st = run(&e, "settle\nkey ctrl+,\nclick-at /settingsEditor/search\ntype propose keys\nsettle");
    assert!(keys(&st["settingsEditor"]["visible"]).contains(&key.to_string()), "{}", st["settingsEditor"]);
    assert_eq!(st["settingsEditor"]["values"][key], true);
}
