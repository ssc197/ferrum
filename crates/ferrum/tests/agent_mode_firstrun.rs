//! Agent Mode: the startup
//! choice and the first-run page, the Customize and Settings pages, the title bar, the
//! command filter and the Agent Mode keys.
//!
//! A scripted run never asks, so the page is forced over the started window with the
//! test-only command `ferrum.test.firstRun`; the conditions under which a real start asks are
//! the table-driven unit test of `agent_mode::firstrun::resolve`.
#![cfg(target_os = "linux")]

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;

const SETTLE: &str = "settle\nwait 100\nsettle\n";

fn home(e: &Env) -> std::path::PathBuf {
    e.root.join("home")
}

/// The real binary with the test's HOME and data folders; `args` as given (`--agent` or not).
fn run_am(e: &Env, script: &str, args: &[&str]) -> (i32, String) {
    let script_path = e.root.join("script.txt");
    std::fs::write(&script_path, script).unwrap();
    std::fs::create_dir_all(home(e)).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render")
        .arg("--script")
        .arg(&script_path)
        .args(args)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_SCRATCH_DIR", e.root.join("scratch"))
        .env("FERRUM_LOG", "warn")
        .env("HOME", home(e))
        .env("FERRUM_ROUTINES_OS_LOG", e.root.join("os.log"))
        .env("XDG_CONFIG_HOME", e.root.join("xdg-config"))
        .env("SHELL", "/bin/sh")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .env("XDG_DATA_HOME", e.root.join("xdg"))
        .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()));
    let out = agent_env::common::output(&mut cmd);
    (out.status.code().unwrap_or(-1), format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

fn ok(e: &Env, s: &str, args: &[&str]) {
    let (code, out) = run_am(e, s, args);
    assert_eq!(code, 0, "{out}");
}

fn user_settings(e: &Env) -> Value {
    ferrum_workspace::settings::parse_jsonc(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap_or_default()).unwrap_or(Value::Null)
}

/// A click at the centre of the rect at a dump-state pointer.
fn click(ptr: &str) -> String {
    format!("click-at {ptr}\n")
}

fn notifications(st: &Value) -> Vec<String> {
    st["notifications"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect()
}


// ---------------------------------------------------------------- the features step

/// The ids the page offers: all six with a Vault switch, else five.
fn offered() -> Vec<&'static str> {
    let mut v = vec!["agents", "terminalAgents", "collaboration"];
    if ferrum::features::VAULT_SWITCH_BUILT {
        v.push("vault");
    }
    v.extend(["remote", "languageServers"]);
    v
}

fn feature_keys(e: &Env) -> std::collections::BTreeMap<String, Value> {
    user_settings(e).as_object().unwrap().iter().filter(|(k, _)| k.starts_with("ferrum.features.")).map(|(k, v)| (k.clone(), v.clone())).collect()
}

/// After the mode question a second step lists the features: Collaboration unchecked, the rest
/// checked; [Continue] writes exactly the keys of the checkboxes shown, and the mode answer still
/// applies.
#[test]
fn first_run_offers_features_with_collaboration_unchecked() {
    let e = env(true, "generic", json!([]));
    let s = format!(
        "cmd ferrum.test.firstRunFeatures\n{SETTLE}{}{}{SETTLE}{}{}{SETTLE}{}",
        dump(&e, "mode.json"),
        click("/firstRun/cards/0/rect"),
        dump(&e, "step2.json"),
        click("/firstRun/continue/rect"),
        dump(&e, "done.json"),
    );
    ok(&e, &s, &[]);
    let st = state(&e, "mode.json");
    assert_eq!(st["firstRun"]["step"], "mode", "{}", st["firstRun"]);
    let page = state(&e, "step2.json");
    let fr = &page["firstRun"];
    assert_eq!(fr["step"], "features", "{fr}");
    let list = fr["features"].as_array().unwrap_or_else(|| panic!("{fr}"));
    let ids: Vec<&str> = list.iter().map(|f| f["id"].as_str().unwrap()).collect();
    assert_eq!(ids, offered(), "{fr}");
    for f in list {
        assert_eq!(f["checked"], f["id"] != "collaboration", "{f}");
        assert_eq!(f["enabled"], true, "{f}");
    }
    let done = state(&e, "done.json");
    assert!(done["firstRun"].is_null(), "{}", done["firstRun"]);
    assert_eq!(done["mode"], "ide");
    let keys = feature_keys(&e);
    let want: std::collections::BTreeMap<String, Value> = offered().into_iter().map(|id| (format!("ferrum.features.{id}"), json!(id != "collaboration"))).collect();
    assert_eq!(keys, want);
    assert_eq!(user_settings(&e)["ferrum.startupMode"], "ide");
    assert_eq!(done["features"]["collaboration"]["on"], false, "applied to the window at once");
}

/// Vault does not need Agents: with Agents unticked on the page the Vault box stays ticked and
/// usable, without a note. Continue writes what the boxes show.
#[test]
fn the_vault_box_does_not_need_agents_on_the_features_step() {
    let e = env(true, "generic", json!([]));
    let s = format!(
        "cmd ferrum.test.firstRunFeatures\n{SETTLE}key enter\n{SETTLE}{}{}{SETTLE}{}{}{SETTLE}{}{SETTLE}{}",
        dump(&e, "ticked.json"),
        click("/firstRun/features/0/rect"),
        dump(&e, "unticked.json"),
        click("/firstRun/features/0/rect"),
        dump(&e, "reticked.json"),
        click("/firstRun/continue/rect"),
    );
    ok(&e, &s, &[]);
    let vault = |f: &str| state(&e, f)["firstRun"]["features"][3].clone();
    assert_eq!(vault("ticked.json")["id"], "vault");
    assert_eq!((vault("ticked.json")["checked"].clone(), vault("ticked.json")["enabled"].clone()), (json!(true), json!(true)));
    let v = vault("unticked.json");
    assert_eq!((v["checked"].clone(), v["enabled"].clone()), (json!(true), json!(true)), "{v}");
    assert_eq!(state(&e, "unticked.json")["firstRun"]["features"][0]["checked"], false, "Agents is unticked");
    let v = vault("reticked.json");
    assert_eq!((v["checked"].clone(), v["enabled"].clone()), (json!(true), json!(true)), "{v}");
    assert_eq!(feature_keys(&e)["ferrum.features.vault"], true);
}

/// With Agents off at the page's start (no mode question) the page lists the features as the
/// install chose them; the Vault box is its own.
#[test]
fn the_vault_box_is_its_own_when_the_mode_question_is_skipped() {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.features.agents": false}));
    let s = format!("cmd ferrum.test.firstRunFeatures\n{SETTLE}{}{SETTLE}{}{}{SETTLE}", click("/firstRun/features/0/rect"), dump(&e, "step.json"), click("/firstRun/continue/rect"));
    ok(&e, &s, &[]);
    let list = state(&e, "step.json")["firstRun"]["features"].clone();
    let v = list.as_array().unwrap().iter().find(|f| f["id"] == "vault").unwrap();
    assert_eq!((v["checked"].clone(), v["enabled"].clone()), (json!(true), json!(true)), "{v}");
    assert_eq!(feature_keys(&e)["ferrum.features.vault"], true, "Continue writes the Vault tick");
}

/// Vault unticked first, then Agents: Continue writes `vault: false`; Vault left ticked, Agents
/// unticked: `vault: true`.
#[test]
fn continue_writes_the_users_own_vault_tick() {
    let e = env(true, "generic", json!([]));
    let s = format!("cmd ferrum.test.firstRunFeatures\n{SETTLE}key enter\n{SETTLE}{}{}{SETTLE}{}{SETTLE}", click("/firstRun/features/3/rect"), click("/firstRun/features/0/rect"), click("/firstRun/continue/rect"));
    ok(&e, &s, &[]);
    assert_eq!(feature_keys(&e)["ferrum.features.vault"], false);
    assert_eq!(feature_keys(&e)["ferrum.features.agents"], false);
    let e = env(true, "generic", json!([]));
    let s = format!("cmd ferrum.test.firstRunFeatures\n{SETTLE}key enter\n{SETTLE}{}{SETTLE}{}{SETTLE}", click("/firstRun/features/0/rect"), click("/firstRun/continue/rect"));
    ok(&e, &s, &[]);
    assert_eq!(feature_keys(&e)["ferrum.features.vault"], true);
    assert_eq!(feature_keys(&e)["ferrum.features.agents"], false);
}

/// A box can be ticked; with Agent mode chosen, Agents is on and cannot be unticked.
#[test]
fn agent_mode_forces_agents_on_in_the_features_step() {
    let e = env(true, "generic", json!([]));
    let s = format!(
        "cmd ferrum.test.firstRunFeatures\n{SETTLE}{}{SETTLE}{}{}{SETTLE}{}{SETTLE}{}",
        click("/firstRun/cards/1/rect"),
        dump(&e, "step2.json"),
        click("/firstRun/features/0/rect"),
        click("/firstRun/features/2/rect"),
        dump(&e, "toggled.json"),
    );
    ok(&e, &s, &[]);
    let list = state(&e, "toggled.json")["firstRun"]["features"].clone();
    assert_eq!(list[0]["id"], "agents");
    assert_eq!((list[0]["checked"].clone(), list[0]["enabled"].clone()), (json!(true), json!(false)), "{list}");
    assert_eq!(list[0]["note"], "Agent Mode needs Agents.");
    assert_eq!((list[2]["id"].clone(), list[2]["checked"].clone()), (json!("collaboration"), json!(true)), "Collaboration was ticked");
}

/// Escape on the features step goes back to the mode question when it was asked: choosing IDE
/// there makes the Agents checkbox usable again. Escape on the mode question leaves the page and
/// writes nothing.
#[test]
fn escape_on_the_features_step_goes_back_to_the_mode_question() {
    let e = env(true, "generic", json!([]));
    let s = format!(
        "cmd ferrum.test.firstRunFeatures\n{SETTLE}key right\nkey enter\n{SETTLE}{}key escape\n{SETTLE}{}key left\nkey enter\n{SETTLE}{}key escape\n{SETTLE}{}",
        dump(&e, "agent-step.json"),
        dump(&e, "back.json"),
        dump(&e, "ide-step.json"),
        dump(&e, "mode-again.json"),
    );
    ok(&e, &s, &[]);
    let st = state(&e, "agent-step.json");
    assert_eq!((st["firstRun"]["step"].clone(), st["firstRun"]["features"][0]["enabled"].clone()), (json!("features"), json!(false)));
    assert_eq!(state(&e, "back.json")["firstRun"]["step"], "mode");
    let st = state(&e, "ide-step.json");
    assert_eq!((st["firstRun"]["step"].clone(), st["firstRun"]["features"][0]["enabled"].clone()), (json!("features"), json!(true)), "IDE: Agents can be unticked again");
    // The second Escape went back to the mode question again. Now leave the page from there:
    // Escape on the mode question closes it as the IDE (here a fresh run, the question is asked).
    assert_eq!(state(&e, "mode-again.json")["firstRun"]["step"], "mode");
    ok(&e, &format!("cmd ferrum.test.firstRunFeatures\n{SETTLE}key escape\n{SETTLE}{}", dump(&e, "left.json")), &[]);
    assert!(state(&e, "left.json")["firstRun"].is_null());
    assert!(feature_keys(&e).is_empty(), "{:?}", feature_keys(&e));
    assert!(user_settings(&e).get("ferrum.startupMode").is_none());
}

/// With Agents off the mode question was never asked: Escape on the features step leaves the page
/// and the defaults already written stand.
#[test]
fn escape_on_the_features_step_without_the_mode_question_leaves_the_page() {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.features.agents": false}));
    ok(&e, &format!("cmd ferrum.test.firstRunFeatures\n{SETTLE}key escape\n{SETTLE}{}", dump(&e, "after.json")), &[]);
    let st = state(&e, "after.json");
    assert!(st["firstRun"].is_null(), "the page is left: {}", st["firstRun"]);
    assert_eq!(st["mode"], "ide");
    let want: std::collections::BTreeMap<String, Value> = [("ferrum.features.agents".to_string(), json!(false))].into();
    assert_eq!(feature_keys(&e), want, "the choice standing before the page is unchanged");
    assert!(user_settings(&e).get("ferrum.startupMode").is_none());
}

/// Agent mode forces the Agents checkbox on; going back and choosing IDE restores the value it
/// had (unticked here).
#[test]
fn agent_mode_then_back_then_ide_restores_the_agents_checkbox() {
    let e = env(true, "generic", json!([]));
    let s = format!(
        "cmd ferrum.test.firstRunFeatures\n{SETTLE}key enter\n{SETTLE}{}{SETTLE}{}key escape\n{SETTLE}key right\nkey enter\n{SETTLE}{}key escape\n{SETTLE}key left\nkey enter\n{SETTLE}{}",
        click("/firstRun/features/0/rect"),
        dump(&e, "unticked.json"),
        dump(&e, "agent.json"),
        dump(&e, "ide-again.json"),
    );
    ok(&e, &s, &[]);
    let agents = |f: &str| {
        let a = state(&e, f)["firstRun"]["features"][0].clone();
        (a["checked"].clone(), a["enabled"].clone())
    };
    assert_eq!(agents("unticked.json"), (json!(false), json!(true)));
    assert_eq!(agents("agent.json"), (json!(true), json!(false)), "Agent mode forces it on");
    assert_eq!(agents("ide-again.json"), (json!(false), json!(true)), "IDE restores the unticked value");
}

/// Tab goes round the checkboxes and Continue; Space toggles a checkbox and runs Continue.
#[test]
fn the_features_step_is_driven_by_tab_and_space() {
    let e = env(true, "generic", json!([]));
    // IDE; focus starts on Agents: Tab twice to Collaboration (past Terminal agents), Space ticks it;
    // Tab x (n-2) to Continue; Space.
    let n = offered().len();
    let tabs = "key tab\n".repeat(n - 2);
    let s = format!(
        "cmd ferrum.test.firstRunFeatures\n{SETTLE}key enter\n{SETTLE}key tab\nkey tab\nkey space\n{SETTLE}{}{tabs}key space\n{SETTLE}{}",
        dump(&e, "ticked.json"),
        dump(&e, "done.json"),
    );
    ok(&e, &s, &[]);
    assert_eq!(state(&e, "ticked.json")["firstRun"]["features"][2]["checked"], true);
    assert!(state(&e, "done.json")["firstRun"].is_null());
    assert_eq!(feature_keys(&e)["ferrum.features.collaboration"], true);
}

/// Terminal agents needs Agents: with the Agents box unticked its box is disabled, keeps its tick
/// as last shown and says why; ticking Agents again makes it usable; Continue writes its own value.
#[test]
fn the_terminal_agents_box_is_disabled_while_agents_is_unticked_and_keeps_its_tick() {
    let e = env(true, "generic", json!([]));
    let s = format!(
        "cmd ferrum.test.firstRunFeatures\n{SETTLE}key enter\n{SETTLE}{}{}{SETTLE}{}{}{SETTLE}{}{}{SETTLE}{}{}{SETTLE}{}{}{SETTLE}{}{SETTLE}",
        dump(&e, "ticked.json"),
        click("/firstRun/features/0/rect"),
        dump(&e, "agents-off.json"),
        click("/firstRun/features/1/rect"),
        dump(&e, "clicked.json"),
        click("/firstRun/features/0/rect"),
        dump(&e, "agents-on.json"),
        click("/firstRun/features/1/rect"),
        dump(&e, "unticked.json"),
        click("/firstRun/features/0/rect"),
        click("/firstRun/continue/rect"),
    );
    ok(&e, &s, &[]);
    let ta = |f: &str| state(&e, f)["firstRun"]["features"][1].clone();
    assert_eq!(ta("ticked.json")["id"], "terminalAgents");
    assert_eq!(ta("ticked.json")["title"], "Terminal in chat");
    assert_eq!((ta("ticked.json")["checked"].clone(), ta("ticked.json")["enabled"].clone()), (json!(true), json!(true)), "ticked by the default choice");
    let t = ta("agents-off.json");
    assert_eq!((t["checked"].clone(), t["enabled"].clone()), (json!(true), json!(false)), "Agents unticked: disabled, keeps its tick: {t}");
    assert_eq!(t["note"], ferrum::features::TERMINAL_AGENTS_NEED_AGENTS);
    let t = ta("clicked.json");
    assert_eq!((t["checked"].clone(), t["enabled"].clone()), (json!(true), json!(false)), "a click on the disabled box changes nothing: {t}");
    let t = ta("agents-on.json");
    assert_eq!((t["checked"].clone(), t["enabled"].clone()), (json!(true), json!(true)), "{t}");
    assert_eq!(ta("unticked.json")["checked"], false);
    // Agents unticked again before Continue: Terminal agents writes its own (unticked) value
    let keys = feature_keys(&e);
    assert_eq!((keys["ferrum.features.agents"].clone(), keys["ferrum.features.terminalAgents"].clone()), (json!(false), json!(false)), "{keys:?}");
    assert_eq!(keys.len(), offered().len(), "{keys:?}");
    // and a tick kept while Agents is unticked is written as shown
    let e = env(true, "generic", json!([]));
    ok(&e, &format!("cmd ferrum.test.firstRunFeatures\n{SETTLE}key enter\n{SETTLE}{}{SETTLE}{}{SETTLE}", click("/firstRun/features/0/rect"), click("/firstRun/continue/rect")), &[]);
    assert_eq!((feature_keys(&e)["ferrum.features.agents"].clone(), feature_keys(&e)["ferrum.features.terminalAgents"].clone()), (json!(false), json!(true)));
}

// ---------------------------------------------------------------- what is written at start

/// A scripted run with `FERRUM_INSTALL_DIR` set and the given `settings.json` (none when `None`).
fn start_with(install: &Path, settings: Option<&str>) -> Env {
    let e = env(true, "generic", json!([]));
    match settings {
        Some(t) => std::fs::write(e.cfg.join("settings.json"), t).unwrap(),
        None => std::fs::remove_file(e.cfg.join("settings.json")).unwrap(),
    }
    let script_path = e.root.join("script.txt");
    std::fs::write(&script_path, "settle\n").unwrap();
    std::fs::create_dir_all(home(&e)).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render")
        .arg("--script")
        .arg(&script_path)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_SCRATCH_DIR", e.root.join("scratch"))
        .env("FERRUM_INSTALL_DIR", install)
        .env("FERRUM_LOG", "warn")
        .env("HOME", home(&e))
        .env("FERRUM_ROUTINES_OS_LOG", e.root.join("os.log"))
        .env("XDG_CONFIG_HOME", e.root.join("xdg-config"))
        .env("SHELL", "/bin/sh")
        .env("XDG_DATA_HOME", e.root.join("xdg"))
        .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()));
    let out = agent_env::common::output(&mut cmd);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    e
}

fn install_dir_with(markers: &[&str]) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("features")).unwrap();
    for m in markers {
        std::fs::write(d.path().join("features").join(m), "").unwrap();
    }
    d
}

#[test]
fn a_first_start_copies_the_markers_into_the_user_settings() {
    let inst = install_dir_with(&["installed", "agents"]);
    let e = start_with(inst.path(), None);
    let want: std::collections::BTreeMap<String, Value> = offered().into_iter().map(|id| (format!("ferrum.features.{id}"), json!(id == "agents"))).collect();
    assert_eq!(feature_keys(&e), want);
}

#[test]
fn a_start_with_a_settings_file_adds_no_feature_key() {
    let inst = install_dir_with(&["installed", "agents"]);
    let e = start_with(inst.path(), Some("{\"editor.fontSize\": 15}"));
    assert!(feature_keys(&e).is_empty(), "{:?}", feature_keys(&e));
}

#[test]
fn a_first_start_without_markers_writes_the_defaults_with_collaboration_off() {
    let inst = install_dir_with(&[]);
    let e = start_with(inst.path(), None);
    let want: std::collections::BTreeMap<String, Value> = offered().into_iter().map(|id| (format!("ferrum.features.{id}"), json!(id != "collaboration"))).collect();
    assert_eq!(feature_keys(&e), want);
}

/// The config folder is a plain file, so the first-start write and Continue's writes both fail: the
/// window follows the user's last choice (Collaboration ticked on the page), not the first defaults.
#[test]
fn a_choice_that_cannot_be_saved_stands_in_memory() {
    let e = env(true, "generic", json!([]));
    std::fs::remove_dir_all(&e.cfg).unwrap();
    std::fs::write(&e.cfg, "not a directory").unwrap();
    let n = offered().len();
    let tabs = "key tab\n".repeat(n - 2);
    let s = format!(
        "cmd ferrum.test.firstRunFeatures\n{SETTLE}key enter\n{SETTLE}key tab\nkey tab\nkey space\n{SETTLE}{tabs}key space\n{SETTLE}{}",
        dump(&e, "done.json"),
    );
    ok(&e, &s, &[]);
    let done = state(&e, "done.json");
    assert!(done["firstRun"].is_null(), "{}", done["firstRun"]);
    assert_eq!(done["features"]["collaboration"]["on"], true, "the ticked box stands: {}", done["features"]);
    assert_eq!(done["features"]["agents"]["on"], true);
}

/// With Agents off there is no mode question: the page opens on the features step.
#[test]
fn first_run_with_agents_off_skips_the_mode_question() {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.features.agents": false}));
    ok(&e, &format!("cmd ferrum.test.firstRunFeatures\n{SETTLE}{}", dump(&e, "page.json")), &[]);
    let fr = state(&e, "page.json")["firstRun"].clone();
    assert_eq!(fr["step"], "features", "{fr}");
    assert!(fr["cards"].as_array().is_none_or(|c| c.is_empty()), "no mode cards: {fr}");
}

// ---------------------------------------------------------------- the startup choice

/// A scripted run is the IDE and never shows the page, whatever the setting says (existing
/// existing tests and scripts are unaffected).
#[test]
fn a_scripted_run_never_asks_and_starts_in_the_ide() {
    let e = env(true, "generic", json!([]));
    ok(&e, &format!("{SETTLE}{}", dump(&e, "plain.json")), &[]);
    let st = state(&e, "plain.json");
    assert_eq!(st["mode"], "ide");
    assert!(st["firstRun"].is_null(), "{}", st["firstRun"]);
    let e = env_with(true, "generic", json!([]), json!({"ferrum.startupMode": "agent"}));
    ok(&e, &format!("{SETTLE}{}", dump(&e, "agent-setting.json")), &[]);
    let st = state(&e, "agent-setting.json");
    assert_eq!(st["mode"], "ide", "a script is the IDE even with the setting \"agent\"");
    assert!(st["firstRun"].is_null());
}

/// The page: the IDE card focused first; Right moves to Agent mode; Enter writes the
/// setting and continues in that mode. Enter on IDE writes "ide" and stays the IDE.
#[test]
fn enter_on_each_card_writes_the_setting_and_continues_in_that_mode() {
    let e = env(true, "generic", json!([]));
    let s = format!(
        "cmd ferrum.test.firstRun\n{SETTLE}{}key right\n{}key enter\n{SETTLE}{}",
        dump(&e, "page.json"),
        dump(&e, "right.json"),
        dump(&e, "agent.json")
    );
    ok(&e, &s, &[]);
    let page = state(&e, "page.json");
    let fr = &page["firstRun"];
    assert_eq!(fr["focused"], "ide", "{fr}");
    assert_eq!(fr["cards"].as_array().map(Vec::len), Some(2), "{fr}");
    assert_eq!(fr["cards"][0]["title"], "IDE");
    assert_eq!(fr["cards"][1]["title"], "Agent mode");
    let (a, b) = (fr["cards"][0]["rect"].as_array().unwrap().clone(), fr["cards"][1]["rect"].as_array().unwrap().clone());
    assert_eq!((a[2].as_f64(), a[3].as_f64()), (Some(348.0), Some(208.0)), "3.8: 348 x 208");
    assert_eq!(b[0].as_f64().unwrap() - (a[0].as_f64().unwrap() + 348.0), 24.0, "24 px apart, side by side");
    assert_eq!(state(&e, "right.json")["firstRun"]["focused"], "agent");
    let agent = state(&e, "agent.json");
    assert!(agent["firstRun"].is_null());
    assert_eq!(agent["mode"], "agent");
    assert_eq!(user_settings(&e)["ferrum.startupMode"], "agent");
    assert_eq!(user_settings(&e)["ferrum.agent.defaultAgent"], "fake", "the rest of the file is kept");

    let e = env(true, "generic", json!([]));
    ok(&e, &format!("cmd ferrum.test.firstRun\n{SETTLE}key enter\n{SETTLE}{}", dump(&e, "ide.json")), &[]);
    let ide = state(&e, "ide.json");
    assert!(ide["firstRun"].is_null());
    assert_eq!(ide["mode"], "ide");
    assert_eq!(user_settings(&e)["ferrum.startupMode"], "ide");
}

/// Escape closes the page as the IDE without writing the setting (the question returns at
/// the next plain start). A click on a card chooses it.
#[test]
fn escape_writes_nothing_and_a_click_chooses() {
    let e = env(true, "generic", json!([]));
    ok(&e, &format!("cmd ferrum.test.firstRun\n{SETTLE}key right\nkey escape\n{SETTLE}{}", dump(&e, "esc.json")), &[]);
    let st = state(&e, "esc.json");
    assert!(st["firstRun"].is_null());
    assert_eq!(st["mode"], "ide");
    assert!(user_settings(&e).get("ferrum.startupMode").is_none(), "{}", user_settings(&e));

    let e = env(true, "generic", json!([]));
    ok(&e, &format!("cmd ferrum.test.firstRun\n{SETTLE}{}{SETTLE}{}", click("/firstRun/cards/1/rect"), dump(&e, "clicked.json")), &[]);
    let st = state(&e, "clicked.json");
    assert_eq!(st["mode"], "agent");
    assert_eq!(user_settings(&e)["ferrum.startupMode"], "agent");
}

/// "Choose How Ferrum Starts..." is a Quick Pick (IDE, Agent Mode, Ask every time) that
/// writes the setting; in Agent Mode too.
#[test]
fn choose_how_ferrum_starts_writes_the_setting() {
    let e = env(true, "generic", json!([]));
    let s = format!("cmd ferrum.mode.chooseStartup\n{SETTLE}{}key down\nkey enter\n{SETTLE}", dump(&e, "pick.json"));
    ok(&e, &s, &["--agent", &p(&e.ws)]);
    let pick = state(&e, "pick.json");
    assert_eq!(pick["quickInput"]["items"], json!(["IDE", "Agent Mode", "Ask every time"]), "{}", pick["quickInput"]);
    assert_eq!(user_settings(&e)["ferrum.startupMode"], "agent");
}

// ---------------------------------------------------------------- the command filter

/// The palette in Agent Mode lists only the commands flagged for it; the IDE lists them all.
#[test]
fn the_palette_in_agent_mode_lists_only_flagged_commands() {
    let e = env(true, "generic", json!([]));
    let s = format!("cmd workbench.action.showCommands\n{SETTLE}type file\n{SETTLE}{}", dump(&e, "palette.json"));
    ok(&e, &s, &["--agent", &p(&e.ws)]);
    let agent = state(&e, "palette.json");
    let ids: Vec<String> = agent["quickInput"]["ids"].as_array().unwrap_or_else(|| panic!("{}", agent["quickInput"])).iter().filter_map(|v| v.as_str().map(String::from)).collect();
    for unflagged in ["workbench.action.quickOpen", "workbench.action.files.newUntitledFile", "workbench.action.files.openFile", "workbench.action.files.save"] {
        assert!(!ids.contains(&unflagged.to_string()), "{unflagged} listed in Agent Mode: {ids:?}");
    }
    assert!(ids.iter().any(|i| i == "workbench.action.files.openFolder"), "Open Folder is flagged: {ids:?}");
    ok(&e, &s, &["--ide", &p(&e.ws)]);
    let ide = state(&e, "palette.json");
    let ids: Vec<String> = ide["quickInput"]["ids"].as_array().unwrap().iter().filter_map(|v| v.as_str().map(String::from)).collect();
    assert!(ids.iter().any(|i| i == "workbench.action.files.save"), "the IDE lists every command: {ids:?}");
}

/// An unflagged keybinding does nothing in Agent Mode (no Quick Open, no notice); the same
/// command run any other way is refused with a notice naming Open in Editor.
#[test]
fn an_unflagged_key_does_nothing_and_an_unflagged_command_is_refused() {
    let e = env(true, "generic", json!([]));
    let s = format!("{SETTLE}key ctrl+p\n{SETTLE}{}cmd workbench.action.quickOpen\n{SETTLE}{}", dump(&e, "key.json"), dump(&e, "cmd.json"));
    ok(&e, &s, &["--agent", &p(&e.ws)]);
    let k = state(&e, "key.json");
    assert!(k["quickInput"].is_null(), "ctrl+p opened {}", k["quickInput"]);
    assert!(notifications(&k).iter().all(|n| !n.contains("not available")), "{:?}", notifications(&k));
    let c = state(&e, "cmd.json");
    assert!(c["quickInput"].is_null());
    let n = notifications(&c);
    assert!(n.iter().any(|n| n.contains("is not available in Agent Mode") && n.contains("Open in Editor")), "{n:?}");
}

/// `ctrl+alt+e` switches to the IDE and back; `ctrl+k` (a single key in Agent Mode, not the
/// start of the editor's chords) moves the keyboard to Search chats.
#[test]
fn ctrl_alt_e_toggles_and_ctrl_k_searches() {
    let e = env(true, "generic", json!([]));
    let s = format!(
        "{SETTLE}key ctrl+k\n{SETTLE}{}key escape\nkey ctrl+alt+e\n{SETTLE}{}key ctrl+alt+e\n{SETTLE}{}",
        dump(&e, "k.json"),
        dump(&e, "ide.json"),
        dump(&e, "agent.json")
    );
    ok(&e, &s, &["--agent", &p(&e.ws)]);
    let k = state(&e, "k.json");
    assert_eq!(k["agentMode"]["nav"]["focus"], "search", "{}", k["agentMode"]["nav"]);
    assert_eq!(k["chord"], "", "ctrl+k does not wait for a second key");
    assert_eq!(state(&e, "ide.json")["mode"], "ide");
    assert_eq!(state(&e, "agent.json")["mode"], "agent");
}

// ---------------------------------------------------------------- pages

/// The Settings row shows the Settings editor in the centre; its "Start in" control writes
/// `ferrum.startupMode`; Escape returns to the chat.
#[test]
fn the_settings_page_hosts_the_settings_editor_and_writes_the_setting() {
    let e = env(true, "generic", json!([]));
    // the page, then `workbench.action.openSettings` with a query (in Agent Mode: the page's search)
    const QUERY: &str = "cmd workbench.action.openSettings {\"query\": \"startup\"}\n";
    let first = format!("{SETTLE}cmd ferrum.agentMode.showSettings\n{SETTLE}{}{QUERY}{SETTLE}{}", dump(&e, "all.json"), dump(&e, "page.json"));
    ok(&e, &first, &["--agent", &p(&e.ws)]);
    let page = state(&e, "page.json");
    let am = &page["agentMode"];
    assert_eq!(am["page"], "settings", "{}", am["pages"]);
    let st = &am["pages"]["settings"];
    assert_eq!(state(&e, "all.json")["agentMode"]["page"], "settings");
    assert_eq!(st["query"], "startup");
    let visible: Vec<&str> = st["visible"].as_array().unwrap_or_else(|| panic!("{st}")).iter().filter_map(Value::as_str).collect();
    assert!(visible.contains(&"ferrum.startupMode"), "{visible:?}");
    assert!(st["segments"]["ferrum.startupMode"]["agent"].is_array(), "{}", st["segments"]);
    // the nav row click opens the same page; a click on the segment writes the setting
    let s = format!(
        "{SETTLE}{}{SETTLE}{}{QUERY}{SETTLE}{}{SETTLE}key escape\nkey escape\nkey escape\n{SETTLE}{}",
        click("/agentMode/nav/settings"),
        dump(&e, "clicked.json"),
        click("/agentMode/pages/settings/segments/ferrum.startupMode/agent"),
        dump(&e, "back.json")
    );
    ok(&e, &s, &["--agent", &p(&e.ws)]);
    assert_eq!(state(&e, "clicked.json")["agentMode"]["page"], "settings");
    assert_eq!(user_settings(&e)["ferrum.startupMode"], "agent", "{}", user_settings(&e));
    let back = state(&e, "back.json");
    // (Escape peels the editor first: the list focus, then the search text, then the page)
    assert_eq!(back["agentMode"]["page"], "chat", "Escape returned to the chat");
    assert_eq!(back["mode"], "agent");
}

fn w(p: &Path, t: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, t).unwrap();
}

/// The Customize page shows the Agent Customizations view's sections in the centre and runs
/// its operations: "Turn off" on a fixture MCP server of the project.
#[test]
fn the_customize_page_shows_the_sections_and_turns_off_an_mcp_server() {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    w(&e.ws.join(".mcp.json"), "{\"mcpServers\": {\"github\": {\"command\": \"/usr/bin/true\", \"args\": []}}}\n");
    w(&home(&e).join(".claude/skills/pdf/SKILL.md"), "---\nname: pdf\ndescription: Fill PDF forms\n---\nBody\n");
    let key = "claude:project:mcp:github";
    let s = format!(
        "cmd ferrum.agentMode.showCustomize\nwait-for 15000 /agent/customize/scanned == true\nwait-for 15000 /agent/customize/scanning == false\n{SETTLE}{}cmd agentCustomizations.turnOn {}\n{SETTLE}{}cmd agentCustomizations.turnOff {}\n{SETTLE}{}",
        dump(&e, "page.json"),
        json!({"key": key}),
        dump(&e, "on.json"),
        json!({"key": key}),
        dump(&e, "off.json")
    );
    ok(&e, &s, &["--agent", &p(&e.ws)]);
    let page = state(&e, "page.json");
    assert_eq!(page["agentMode"]["page"], "customize");
    assert!(page["agentMode"]["pages"]["rect"].is_array());
    let counts = &page["agent"]["customize"]["counts"];
    assert!(counts["MCP servers"][0].as_u64().unwrap_or(0) >= 1 || counts.as_object().is_some_and(|o| o.iter().any(|(k, v)| k.contains("MCP") && v[0].as_u64().unwrap_or(0) >= 1)), "{counts}");
    let items = |st: &Value| st["agent"]["customize"]["items"].as_array().cloned().unwrap_or_default();
    let before = items(&page).into_iter().find(|i| i["key"] == key).unwrap_or_else(|| panic!("{:?}", items(&page).iter().map(|i| i["key"].clone()).collect::<Vec<_>>()));
    assert_eq!(before["on"], false, "project servers start off under the safe launch: {before}");
    let on = items(&state(&e, "on.json")).into_iter().find(|i| i["key"] == key).unwrap();
    assert_eq!(on["on"], true, "{on}");
    let after = items(&state(&e, "off.json")).into_iter().find(|i| i["key"] == key).unwrap();
    assert_eq!(after["on"], false, "{after}");
    assert_eq!(state(&e, "off.json")["mode"], "agent", "the operation ran in Agent Mode, no switch");
}

// ---------------------------------------------------------------- the title bar

/// 3.2: the nav toggle at x 44 (26 x 26), New chat only while the nav is hidden, the title
/// is the chat's ("New chat" before one exists), Open in editor at the right.
#[test]
fn the_title_bar_has_the_nav_toggle_new_chat_and_the_chat_title() {
    let e = env(true, "generic", json!([]));
    ok(&e, &format!("{SETTLE}{}", dump(&e, "shown.json")), &["--agent", &p(&e.ws)]);
    let st = state(&e, "shown.json");
    let tb = &st["agentMode"]["titleBar"];
    assert_eq!(tb["navToggle"], json!([44.0, 6.0, 26.0, 26.0]), "{tb}");
    assert!(tb["newChat"].is_null(), "{tb}");
    assert_eq!(tb["title"], "New chat");
    assert!(tb["openInEditor"]["rect"].is_array());
    let s = format!("{SETTLE}{}{SETTLE}{}", click("/agentMode/titleBar/navToggle"), dump(&e, "hidden.json"));
    ok(&e, &s, &["--agent", &p(&e.ws)]);
    let h = state(&e, "hidden.json");
    assert_eq!(h["agentMode"]["nav"]["visible"], false);
    assert_eq!(h["agentMode"]["titleBar"]["newChat"], json!([78.0, 6.0, 26.0, 26.0]), "{}", h["agentMode"]["titleBar"]);
    let ids: Vec<&str> = h["titleBar"]["controls"].as_array().unwrap().iter().filter_map(|c| c["id"].as_str()).collect();
    assert_eq!(ids, ["navToggle", "newChat", "openInEditor"], "keyboard order of section 9");
}

// ---------------------------------------------------------------- screenshots

/// `FERRUM_SHOTS=<dir> cargo test -p ferrum --test agent_mode_firstrun -- --ignored screenshots`
#[test]
#[ignore]
fn screenshots() {
    let dir = std::path::PathBuf::from(std::env::var("FERRUM_SHOTS").unwrap_or_else(|_| "/tmp/ferrum-agent-mode-a5".into()));
    std::fs::create_dir_all(&dir).unwrap();
    let shot = |n: &str| format!("shot {}\n", dir.join(format!("{n}.png")).display());
    let render = |e: &Env, script: &str, size: &str, agent: bool| {
        let sp = e.root.join("script.txt");
        std::fs::write(&sp, script).unwrap();
        std::fs::create_dir_all(home(e)).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
        cmd.arg("--size").arg(size).arg("--screenshot").arg(dir.join("unused.png")).arg("--script").arg(&sp);
        if agent {
            cmd.arg("--agent").arg(&e.ws);
        }
        cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
            .env("FERRUM_STATE_DIR", e.root.join("state"))
            .env("FERRUM_SCRATCH_DIR", e.root.join("scratch"))
            .env("FERRUM_LOG", "warn")
            .env("HOME", home(e))
            .env("FERRUM_ROUTINES_OS_LOG", e.root.join("os.log"))
            .env("XDG_CONFIG_HOME", e.root.join("xdg-config"))
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()));
        let o = agent_env::common::output(&mut cmd);
        assert_eq!(o.status.code(), Some(0), "{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    };
    let e = env(true, "generic", json!([]));
    render(&e, &format!("cmd ferrum.test.firstRun\nsettle\n{}key right\nsettle\n{}", shot("first-run"), shot("first-run-agent-focused")), "1440x900", false);
    render(&e, &format!("cmd ferrum.test.firstRun\nsettle\n{}", shot("first-run-narrow")), "700x900", false);
    let e = env(true, "generic", json!([]));
    render(&e, &format!("cmd ferrum.test.firstRunFeatures\nsettle\nkey enter\nsettle\n{}", shot("first-run-features")), "1440x900", false);
    let e = env_with(true, "generic", json!([]), json!({"workbench.colorTheme": "Default Light Modern"}));
    render(&e, &format!("cmd ferrum.test.firstRunFeatures\nsettle\nkey enter\nsettle\n{}", shot("first-run-features-light")), "1440x900", false);
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    w(&e.ws.join(".mcp.json"), "{\"mcpServers\": {\"github\": {\"command\": \"/usr/bin/true\", \"args\": []}}}\n");
    w(&home(&e).join(".claude/skills/pdf/SKILL.md"), "---\nname: pdf\ndescription: Fill PDF forms\n---\nBody\n");
    let s = format!(
        "settle\nwait 300\nsettle\n{}cmd ferrum.agentMode.showSettings\nsettle\n{}cmd ferrum.agentMode.showCustomize\nwait-for 15000 /agent/customize/scanned == true\nwait-for 15000 /agent/customize/scanning == false\nsettle\n{}key escape\ncmd workbench.action.toggleSidebarVisibility\nsettle\n{}cmd workbench.action.quickOpen\nsettle\n{}",
        shot("agent-mode-title-bar"),
        shot("agent-mode-settings-page"),
        shot("agent-mode-customize-page"),
        shot("agent-mode-nav-hidden"),
        shot("agent-mode-refused-command")
    );
    render(&e, &s, "1440x900", true);
}
