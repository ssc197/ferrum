//! The feature switches in the state dump, on the
//! real `ferrum` binary in scripted headless mode, with every directory a temporary one.

mod common;
mod vault_env;

use serde_json::Value;
use std::process::Command;

fn dump(settings: &str) -> Value {
    run(settings, &[], "settle", &[]).1
}

/// Run `body` (a script) on the real binary with the user settings `settings` and extra
/// files (relative to the config directory); returns (exit code and stderr, the final state).
fn run(settings: &str, files: &[(&str, &str)], body: &str, args: &[&str]) -> ((Option<i32>, String), Value) {
    run_x(settings, files, body, args, false, &[])
}

/// [`run`] with the folder arguments trusted (or not) and extra environment variables.
fn run_x(settings: &str, files: &[(&str, &str)], body: &str, args: &[&str], trusted: bool, envs: &[(&str, &str)]) -> ((Option<i32>, String), Value) {
    let (status, st, _) = run_cfg(settings, files, body, args, trusted, envs);
    (status, st)
}

/// [`run_x`] that also returns the user `settings.json` as the run left it, and gets the path of the
/// configuration directory in the script as `$CFG` (so that a step can rewrite the file).
fn run_cfg(settings: &str, files: &[(&str, &str)], body: &str, args: &[&str], trusted: bool, envs: &[(&str, &str)]) -> ((Option<i32>, String), Value, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let (cfg, install) = (root.join("cfg"), root.join("install"));
    for d in [&cfg, &install, &root.join("home")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(cfg.join("settings.json"), settings).unwrap();
    for (name, text) in files {
        if let Some(dir) = cfg.join(name).parent() {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(cfg.join(name), text).unwrap();
    }
    // Restricted Mode for a folder argument (a folder with no decision gets the trust prompt).
    for a in args.iter().map(std::path::Path::new).filter(|a| a.is_dir()) {
        ferrum::trust::record_to(&cfg.join("workspace-trust.json"), a, trusted).unwrap();
    }
    let state = root.join("state-dump.json");
    let script = root.join("script.txt");
    let body = body.replace("$CFG", &cfg.display().to_string()).replace("$ROOT", &root.display().to_string());
    std::fs::write(&script, format!("{body}\ndump-state {}\n", state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--size").arg("1440x900").arg("--script").arg(&script).args(args);
    cmd.env("FERRUM_CONFIG_DIR", &cfg)
        .env("FERRUM_STATE_DIR", cfg.join("state"))
        .env("FERRUM_COMPONENTS_DIR", root.join("components"))
        .env("FERRUM_INSTALL_DIR", &install)
        .env("HOME", root.join("home"))
        .env("FERRUM_ROUTINES_OS_LOG", root.join("os.log"))
        .env("XDG_CONFIG_HOME", root.join("xdg-config"))
        .env("FERRUM_LOG", "warn")
        .env_remove("FERRUM_TEST_COMPONENTS_MANIFEST");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = common::output(&mut cmd);
    let status = (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned());
    let st = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let settings_now = std::fs::read_to_string(cfg.join("settings.json")).unwrap_or_default();
    (status, st, settings_now)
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
fn dump_lists_the_six_switches() { // six since Terminal agents became a feature of its own
    let st = dump("{}");
    for id in ["agents", "terminalAgents", "collaboration", "vault", "remote", "languageServers"] {
        assert_eq!(st["features"][id]["on"], Value::Bool(true), "{id}");
        // every entry has one shape: on, own, needs, commands, registered
        let keys: Vec<&String> = st["features"][id].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["commands", "needs", "on", "own", "registered"], "{id}");
        assert_eq!(st["features"][id]["own"], Value::Bool(true), "{id}");
        assert_eq!(st["features"][id]["needs"], if id == "terminalAgents" { serde_json::json!("agents") } else { Value::Null }, "{id}");
    }
    assert_eq!(st["features"].as_object().unwrap().len(), 6);
    assert_eq!(st.pointer("/features/collaboration/on"), Some(&Value::Bool(true)));
}

// ---- Terminal agents: a feature of its own that needs Agents

/// Terminal agents off alone: Agents stays on, the chat view is there and the fake ACP agent
/// still answers a prompt.
#[cfg(target_os = "linux")]
#[test]
fn terminal_agents_can_be_turned_off_alone_and_agents_keep_working() {
    let (_d, ws, _a, _b) = two_files();
    let w = ws.to_str().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let settings = agent_settings(scratch.path(), r#""ferrum.features.terminalAgents": false,"#);
    let script = "settle
cmd workbench.action.chat.open
wait-for 60000 /agent/availKind/fake == \"ready\"
cmd workbench.action.chat.submit {\"text\": \"hi\"}
wait-for 120000 /agent/conns/0/turns/0/running == false
";
    let ((code, err), st) = run_x(&settings, &[], script, &[w], true, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(st.pointer("/features/terminalAgents/on"), Some(&Value::Bool(false)));
    assert_eq!(st.pointer("/features/terminalAgents/own"), Some(&Value::Bool(false)));
    assert_eq!(st.pointer("/features/agents/on"), Some(&Value::Bool(true)));
    let views = format!("{} {}", st["sidebarViews"], st["auxViews"]);
    assert!(views.contains("workbench.panel.chat"), "the chat view is there: {views}");
    assert!(st["agent"]["conns"][0]["transcript"].to_string().contains("done"), "the agent answered: {}", st["agent"]["conns"]);
}

/// Agents off: Terminal agents is off in effect, its own switch still on, and nothing wrote a
/// `terminalAgents` key (turning Agents off writes only Agents' own key).
#[test]
fn turning_agents_off_shows_terminal_agents_as_needing_agents() {
    let ((code, err), st, file) = run_cfg("{}", &[], &format!("settle
{}settle", disable("agents")), &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!((st["features"]["terminalAgents"]["on"].clone(), st["features"]["terminalAgents"]["own"].clone()), (Value::Bool(false), Value::Bool(true)), "{}", st["features"]);
    assert_eq!(st["features"]["agents"]["on"], false);
    assert_eq!(file_says(&file, "agents"), Some(false), "{file}");
    assert_eq!(file_says(&file, "terminalAgents"), None, "no terminalAgents key written by the switch: {file}");
    assert!(!file.contains("terminalAgents"), "{file}");
}

/// Agents on again: Terminal agents comes back with it (its own switch said on), no second click.
#[test]
fn turning_agents_on_again_brings_terminal_agents_back_without_a_click() {
    let script = format!("settle
{}settle
{}settle", disable("agents"), enable("agents"));
    let ((code, err), st, file) = run_cfg("{}", &[], &script, &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(st["features"]["agents"]["on"], true);
    assert_eq!(st["features"]["terminalAgents"]["on"], true, "{}", st["features"]);
    assert_eq!(file_says(&file, "terminalAgents"), None, "{file}");
    // and with its own switch off it stays off
    let ((code, err), st, _) = run_cfg(&off("terminalAgents"), &[], &script, &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!((st["features"]["agents"]["on"].clone(), st["features"]["terminalAgents"]["on"].clone()), (Value::Bool(true), Value::Bool(false)));
}

/// `ferrum.features.enable {"id": "terminalAgents"}` while Agents is off writes nothing (the file
/// unchanged byte for byte) and says why; disabling it then sets its own switch off and changes
/// nothing in effect.
#[test]
fn enabling_terminal_agents_while_agents_is_off_changes_nothing_and_says_why() {
    let settings = r#"{"ferrum.features.agents": false, "ferrum.features.terminalAgents": false}"#;
    let ((code, err), st, file) = run_cfg(settings, &[], &format!("settle
{}settle", enable("terminalAgents")), &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(file, settings, "the settings file is unchanged byte for byte");
    assert!(st["notifications"].to_string().contains(ferrum::features::TERMINAL_AGENTS_NEED_AGENTS) || has_toast(&st, ferrum::features::TERMINAL_AGENTS_NEED_AGENTS), "{} {}", st["notifications"], st["toasts"]);
    assert_eq!(ferrum::features::TERMINAL_AGENTS_NEED_AGENTS, "Terminal in chat needs Agents. Turn on Agents first.");
    assert_eq!((st["features"]["terminalAgents"]["on"].clone(), st["features"]["terminalAgents"]["own"].clone()), (Value::Bool(false), Value::Bool(false)));
    // the pick does not offer it then
    let ((code, err), st, _) = run_cfg(settings, &[], "settle
cmd ferrum.features.enable
settle", &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(st["quickInput"]["ids"], serde_json::json!(["agents"]), "only Agents is offered, not Terminal agents: {}", st["quickInput"]);
    // disable while Agents is off: its own switch off, nothing changes in effect
    let ((code, err), st, file) = run_cfg(&off("agents"), &[], &format!("settle
{}settle", disable("terminalAgents")), &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(file_says(&file, "terminalAgents"), Some(false), "{file}");
    assert_eq!((st["features"]["terminalAgents"]["on"].clone(), st["features"]["terminalAgents"]["own"].clone()), (Value::Bool(false), Value::Bool(false)));
    assert_eq!(st["features"]["agents"]["on"], false);
}

/// `ferrum.feature.terminalAgents` follows the state in effect: false while Agents is off.
#[test]
fn the_context_key_follows_the_state_in_effect() {
    let has = |st: &Value| st["context"].as_array().unwrap().iter().any(|k| k == "ferrum.feature.terminalAgents");
    assert!(has(&dump("{}")), "on by default");
    assert!(!has(&dump(&off("agents"))), "Agents off");
    assert!(!has(&dump(&off("terminalAgents"))), "its own switch off");
    let st = run_ok("{}", &[], &format!("settle
{}settle", disable("agents")));
    assert!(!has(&st), "Agents turned off live");
    let st = run_ok("{}", &[], &format!("settle
{}settle
{}settle", disable("agents"), enable("agents")));
    assert!(has(&st), "Agents turned on again live");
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
    let dir = tempfile::tempdir().unwrap();
    let ws = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let w = ws.to_str().unwrap();
    // control: with a folder open and Collaboration on, the Share button is there
    let ((code, err), on) = run("{}", &[], "settle", &[w]);
    assert_eq!(code, Some(0), "{err}");
    assert!(ids(&on["titleBar"]["controls"]).contains(&"share".to_string()), "{}", on["titleBar"]["controls"]);
    let ((code, err), st) = run(&off("collaboration"), &[], "settle\ntry-cmd ferrum.collab.start\nsettle", &[w]);
    assert_eq!(code, Some(0), "{err}");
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
    for id in ["agents", "collaboration", "vault", "remote", "languageServers"] {
        let f = &st["features"][id];
        assert!(f["registered"].as_u64().unwrap() > 0, "{id}: {f}");
        assert_eq!(f["registered"], f["commands"], "{id}");
    }
    let ctx = st["context"].as_array().unwrap();
    for id in ["agents", "collaboration", "vault", "remote", "languageServers"] {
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
        cmd workbench.view.scm\nwait-state /sidebarViews/2/state/repo true\n\
        advance 500\nkey ctrl+`\nwait-term 20000 $\ntype echo core-works\\n\nwait-term 10000 \\ncore-works";
    let ((code, err), st) = run(settings, &[], body, &[ws.to_str().unwrap(), ws.join("a.txt").to_str().unwrap()]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(std::fs::read_to_string(ws.join("a.txt")).unwrap(), "typed-needle one\n");
    for id in ["agents", "collaboration", "remote", "languageServers"] {
        assert_eq!(st["features"][id]["on"], false);
        assert_eq!(st["features"][id]["commands"], 0, "{id}");
    }
    assert_eq!(st["panelActive"], "terminal");
    // source control really works: the repository is found and the changed file is listed
    assert_eq!(st["sidebarViews"][2]["state"]["repo"], true);
    let changes = st["sidebarViews"][2]["state"]["changes"].to_string();
    assert!(changes.contains("a.txt"), "{changes}");
}

fn two_files() -> (tempfile::TempDir, std::path::PathBuf, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let ws = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    std::fs::write(ws.join("a.txt"), "first\n").unwrap();
    std::fs::write(ws.join("b.txt"), "second\n").unwrap();
    let (a, b) = (ws.join("a.txt").display().to_string(), ws.join("b.txt").display().to_string());
    (dir, ws, a, b)
}

#[test]
fn go_back_and_forward_are_core_with_language_servers_off() {
    let (_d, ws, a, b) = two_files();
    let w = ws.to_str().unwrap();
    let open = format!("settle\ndrop {a}\nsettle\ndrop {b}\nsettle\nassert-state /active/title \"b.txt\"\n");
    let st = run_ok_args(&off("languageServers"), &format!("{open}cmd workbench.action.navigateBack\nsettle"), &[w]);
    assert_eq!(st["active"]["title"], "a.txt", "{}", st["active"]["title"]);
    // the title-bar Back button does the same
    let st = run_ok_args(&off("languageServers"), &format!("{open}click-at /titleBar/back/rect\nsettle"), &[w]);
    assert_eq!(st["active"]["title"], "a.txt");
    assert_eq!(st["toasts"].as_array().unwrap().len(), 0, "{}", st["toasts"]);
    // forward goes on
    let st = run_ok_args(&off("languageServers"), &format!("{open}cmd workbench.action.navigateBack\ncmd workbench.action.navigateForward\nsettle"), &[w]);
    assert_eq!(st["active"]["title"], "b.txt");
}

fn run_ok_args(settings: &str, body: &str, args: &[&str]) -> Value {
    let ((code, err), st) = run(settings, &[], body, args);
    assert_eq!(code, Some(0), "ferrum failed: {err}");
    st
}

#[test]
fn secondary_side_bar_is_core_layout_with_agents_off() {
    let ui = r#"{"layout": {"auxiliaryBarVisible": true}}"#;
    let on = run_ok("{}", &[("ui-state.json", ui)], "settle");
    assert_eq!(on["auxVisible"], true, "control: a saved visible state is restored when there are views");
    assert!(ids(&on["titleBar"]["controls"]).contains(&"auxiliaryBar".to_string()));
    let st = run_ok(&off("agents"), &[("ui-state.json", ui)], "settle\ntry-cmd workbench.action.toggleAuxiliaryBar\ntry-cmd workbench.action.focusAuxiliaryBar\nsettle");
    assert!(!ids(&st["titleBar"]["controls"]).contains(&"auxiliaryBar".to_string()), "{}", st["titleBar"]["controls"]);
    assert_eq!(st["toasts"].as_array().unwrap().len(), 0, "the commands exist: {}", st["toasts"]);
    assert_eq!(st["auxVisible"], false, "the commands do nothing while the bar has no view");
    let st = run_ok(&off("agents"), &[("ui-state.json", ui)], "settle");
    assert_eq!(st["auxVisible"], false, "a saved visible state does not show an empty bar");
    // the default key does not open an empty bar or move the focus into it
    let st = run_ok(&off("agents"), &[], "settle\nadvance 500\nkey ctrl+alt+b\nsettle");
    assert_eq!(st["auxVisible"], false);
    assert_ne!(st["focus"], "aux");
    let st = run_ok("{}", &[], "settle\nadvance 500\nkey ctrl+alt+b\nsettle");
    assert_eq!(st["auxVisible"], true, "control: with Agents on the key opens the bar");
}

fn remote_run(settings: &str, files: &[(&str, &str)], body: &str, args: &[&str]) -> Value {
    let ((code, err), st) = run(settings, files, body, args);
    assert_eq!(code, Some(0), "ferrum failed: {err}");
    st
}

fn assert_no_remote(st: &Value) {
    assert_eq!(st["remote"]["host"], "local", "{}", st["remote"]);
    let names = st["process"]["threadNames"].to_string();
    assert!(!names.contains("remote-boot") && !names.contains("ferrum-remote"), "a remote thread: {names}");
    assert_eq!(st["process"]["children"].as_array().map_or(0, Vec::len), 0, "{}", st["process"]["children"]);
}

#[cfg(target_os = "linux")]
#[test]
fn remote_off_starts_no_connection_from_any_start_argument() {
    let (_d, ws, _a, _b) = two_files();
    let w = ws.to_str().unwrap();
    for args in [vec!["--remote", "test+direct:Ubuntu", w], vec!["--agent", "--remote", "test+direct:Ubuntu", w]] {
        // the flag is refused, no window starts
        let ((code, err), st) = run(&off("remote"), &[], "settle", &args);
        assert_eq!(code, Some(2), "{err}");
        assert!(err.contains(ferrum::features::Feature::Remote.off_text()), "{err}");
        assert!(st.is_null(), "no window ran");
    }
    // control: with Remote on the same start connects
    let st = remote_run("{}", &[], "wait-state /remote/state \"connected\"", &["--remote", "test+direct:Ubuntu", w]);
    assert_eq!(st["remote"]["host"], "remote");
}

#[cfg(target_os = "linux")]
#[test]
fn remote_off_refuses_every_caller_of_switch_host() {
    // Open Recent / the welcome list hold a remote entry; a direct host switch is refused
    let state = r#"{"recent_remote_folders": ["wsl+Ubuntu:/home/u/gamma"], "recent_folders": []}"#;
    let st = remote_run(&off("remote"), &[("state.json", state)], "settle\ntry-cmd workbench.action.remote.showMenu\ntry-cmd remote-wsl.connect\nsettle", &[]);
    assert_no_remote(&st);
    assert!(st["welcome"]["recent"].as_array().unwrap().is_empty(), "no remote entry in the welcome list: {}", st["welcome"]["recent"]);
    let on = remote_run("{}", &[("state.json", state)], "settle", &[]);
    assert_eq!(on["welcome"]["recent"].as_array().unwrap().len(), 1, "control: {}", on["welcome"]["recent"]);
    // the Open Recent picker
    let st = remote_run(&off("remote"), &[("state.json", state)], "settle\ncmd workbench.action.openRecent\nsettle", &[]);
    assert!(st["quickInput"]["items"].as_array().unwrap().is_empty(), "{}", st["quickInput"]);
}

#[test]
fn welcome_page_has_no_agent_card_with_agents_off() {
    let on = run_ok("{}", &[], "settle");
    assert!(on["welcome"]["agentCard"].is_object() || on["welcome"]["agentCard"].is_array(), "control: {}", on["welcome"]);
    let st = run_ok(&off("agents"), &[], "settle");
    assert!(st["welcome"]["agentCard"].is_null(), "{}", st["welcome"]["agentCard"]);
    assert!(st["welcome"]["agents"].as_array().unwrap().is_empty());
}

const KB: &str = r#"[{"key": "ctrl+alt+k", "command": "ferrum.collab.copyLink"},
                        {"key": "ctrl+alt+u ctrl+alt+i", "command": "ferrum.collab.copyLink"}]"#;
const HINT: &str = "Start a collaboration session first.";

fn has_hint(st: &Value) -> bool {
    st["toasts"].to_string().contains(HINT)
}

#[test]
fn a_chord_whose_command_is_off_is_not_a_pending_prefix() {
    let body = "settle\nadvance 500\nkey ctrl+alt+u\nsettle";
    let on = run_ok("{}", &[("keybindings.json", KB)], &format!("{body}\nassert-state /chord \"Ctrl+Alt+U\"\nkey ctrl+alt+i\nsettle"));
    assert!(has_hint(&on), "control: the chord runs the command: {}", on["toasts"]);
    let st = run_ok(&off("collaboration"), &[("keybindings.json", KB)], &format!("{body}\nassert-state /chord \"\""));
    assert_eq!(st["toasts"].as_array().unwrap().len(), 0);
}

#[test]
fn a_key_of_a_disabled_command_does_nothing_while_the_quick_input_is_open() {
    let body = "settle\nadvance 500\ncmd workbench.action.showCommands\nadvance 500\nkey ctrl+alt+k\nsettle";
    let on = run_ok("{}", &[("keybindings.json", KB)], body);
    assert!(has_hint(&on), "control: {}", on["toasts"]);
    let st = run_ok(&off("collaboration"), &[("keybindings.json", KB)], body);
    assert_eq!(st["toasts"].as_array().unwrap().len(), 0, "{}", st["toasts"]);
}

/// With the terminal focused the shell owns every chord but the skip-shell commands, and
/// Problems (ctrl+shift+m) is one of them: it is the Language servers' command.
#[cfg(unix)]
#[test]
fn a_key_of_a_disabled_command_does_nothing_in_the_terminal() {
    let bash = r#""terminal.integrated.shell.linux": "/bin/bash", "terminal.integrated.shellArgs.linux": ["--norc", "--noprofile"]"#;
    let body = "settle\nadvance 500\nkey ctrl+`\nwait-term 20000 $\nadvance 500\nkey ctrl+shift+m\nsettle";
    let on = run_ok(&format!("{{{bash}}}"), &[], body);
    assert_eq!(on["panelActive"], "workbench.panel.markers", "control: the chord reaches the workbench");
    let st = run_ok(&format!("{{{bash}, \"ferrum.features.languageServers\": false}}"), &[], body);
    assert_eq!(st["panelActive"], "terminal", "{}", st["panelActive"]);
    assert_eq!(st["toasts"].as_array().unwrap().len(), 0, "{}", st["toasts"]);
}

#[test]
fn a_toast_action_and_a_status_item_of_a_disabled_feature() {
    let body = r#"settle
cmd workbench.test.statusItem {"id": "t.off", "text": "OffItem", "command": "ferrum.collab.copyLink"}
cmd workbench.test.statusItem {"id": "t.core", "text": "CoreItem", "command": "workbench.action.quickOpen"}
cmd workbench.test.notify {"message": "hello", "actions": [{"label": "Go", "command": "ferrum.collab.start"}]}
settle
click-toast Go
settle"#;
    let st = run_ok(&off("collaboration"), &[], body);
    assert!(st["statusRects"].get("t.core").is_some(), "control: {}", st["statusRects"]);
    assert!(st["statusRects"].get("t.off").is_none(), "{}", st["statusRects"]);
    assert!(st["statusById"].get("t.off").is_some(), "the item is only not painted");
    assert!(st["collab"].to_string().find("\"host\":true").is_none(), "{}", st["collab"]);
    let on = run_ok("{}", &[], body.replace("click-toast Go\nsettle", "settle").as_str());
    assert!(on["statusRects"].get("t.off").is_some(), "control: shown with the feature on: {}", on["statusRects"]);
}

#[test]
fn the_default_command_set_is_pinned() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("commands.txt");
    run_ok("{}", &[], &format!("settle\ndump-commands {}", out.display()));
    let got = std::fs::read_to_string(&out).unwrap();
    let want = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/commands.txt")).unwrap_or_default();
    if got != want {
        let (g, w): (std::collections::BTreeSet<&str>, std::collections::BTreeSet<&str>) = (got.lines().collect(), want.lines().collect());
        let added: Vec<_> = g.difference(&w).collect();
        let removed: Vec<_> = w.difference(&g).collect();
        panic!("the command set changed (id feature-or-core).\nadded: {added:#?}\nremoved: {removed:#?}\nIf intended, replace tests/commands.txt with:\n{got}");
    }
}

/// Every core menu entry (menu bar and the literal entries of context menus) names a command
/// that exists with all features on, so the filtering cannot silently drop one.
#[test]
fn every_core_menu_entry_has_a_command() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("commands.txt");
    run_ok("{}", &[], &format!("settle\ndump-commands {}", out.display()));
    let ids: std::collections::HashSet<String> = std::fs::read_to_string(&out).unwrap().lines().filter_map(|l| l.split(' ').next()).map(str::to_string).collect();
    let mut missing = Vec::new();
    for m in ferrum::menu::menubar() {
        for e in m.entries {
            if let ferrum::menu::MenuEntry::Item { command, .. } = e
                && !ids.contains(&command)
            {
                missing.push(format!("menu bar {}: {command}", m.title));
            }
        }
    }
    fn walk(d: &std::path::Path, ids: &std::collections::HashSet<String>, missing: &mut Vec<String>) {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, ids, missing);
            } else if p.extension().is_some_and(|x| x == "rs") {
                let text = std::fs::read_to_string(&p).unwrap();
                for pat in ["MenuEntry::item(", "MenuEntry::with_args("] {
                    for (i, _) in text.match_indices(pat) {
                        // MenuEntry::item("label", "command"...
                        let rest = &text[i + pat.len()..];
                        let mut lits = Vec::new();
                        let mut it = rest.split('"');
                        it.next();
                        while let Some(l) = it.next() {
                            lits.push(l);
                            it.next();
                            if lits.len() == 2 {
                                break;
                            }
                        }
                        // only a plain `"label", "command"` pair
                        let head: String = rest.chars().take(200).collect();
                        let plain = head.trim_start().starts_with('"') && head.split('"').nth(2).is_some_and(|g| g.trim() == ",");
                        if plain && lits.len() == 2 && !ids.contains(lits[1]) {
                            missing.push(format!("{}: {}", p.display(), lits[1]));
                        }
                    }
                }
            }
        }
    }
    walk(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &ids, &mut missing);
    assert!(missing.is_empty(), "menu entries without a command: {missing:#?}");
}

/// With every switch off, every core command of the pinned list is still there, and nothing
/// of a feature is.
#[test]
fn everything_off_keeps_every_core_command() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("commands.txt");
    let all_off = r#"{"ferrum.features.agents": false, "ferrum.features.collaboration": false, "ferrum.features.vault": false,
        "ferrum.features.remote": false, "ferrum.features.languageServers": false}"#;
    run_ok(all_off, &[], &format!("settle\ndump-commands {}", out.display()));
    let got: std::collections::BTreeSet<String> = std::fs::read_to_string(&out).unwrap().lines().map(str::to_string).collect();
    let pinned = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/commands.txt")).unwrap();
    let core: Vec<&str> = pinned.lines().filter(|l| l.ends_with(" core")).collect();
    let missing: Vec<&&str> = core.iter().filter(|l| !got.contains(**l)).collect();
    assert!(missing.is_empty(), "core commands missing with every feature off: {missing:#?}");
    let leaked: Vec<&String> = got.iter().filter(|l| !l.ends_with(" core")).collect();
    assert!(leaked.is_empty(), "feature commands installed while off: {leaked:#?}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_join_link_is_dropped_with_collaboration_off() {
    let bad = "ferrum://join?x=1";
    let on = remote_run("{}", &[], "settle", &["--join", bad]);
    let shown = on["toasts"].to_string() + &on["notifications"].to_string();
    assert!(shown.to_lowercase().contains("link"), "control: the link is looked at and refused: {shown}");
    // with Collaboration off the flag is refused with exit code 2 (the window never starts)
    let ((code, err), st) = run(&off("collaboration"), &[], "settle", &["--join", bad]);
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains(ferrum::features::Feature::Collaboration.off_text()), "{err}");
    assert!(!err.contains(bad), "the link is not echoed: {err}");
    assert!(st.is_null());
}

/// The guard in `switch_host` itself: a remote target that got past every filter (Open Recent's
/// handler given a remote id directly) starts nothing with Remote off.
#[cfg(target_os = "linux")]
#[test]
fn the_switch_host_guard_stops_a_remote_target_that_got_past_the_filters() {
    let (_d, ws, _a, _b) = two_files();
    let id = format!("\\u0000test+Ubuntu:{}", ws.display());
    let body = format!("settle\ncmd workbench.test.openRecent {{\"id\": \"{id}\"}}\nsettle\nwait 500");
    let st = remote_run(&off("remote"), &[], &body, &[]);
    assert_no_remote(&st);
    let on = remote_run("{}", &[], &format!("settle\ncmd workbench.test.openRecent {{\"id\": \"{id}\"}}\nwait-state /remote/state \"connected\""), &[]);
    assert_eq!(on["remote"]["host"], "remote", "control: with Remote on the same call connects");
}

#[test]
fn a_server_download_is_refused_with_remote_off() {
    let st = run_ok(&off("remote"), &[], r#"settle
try-cmd ferrum.components.install {"id": "server-x86_64"}
settle"#);
    let shown = st["toasts"].to_string();
    assert!(shown.contains("Remote development is turned off"), "{shown}");
    assert!(st["components"].to_string().find("\"downloading\":true").is_none(), "{}", st["components"]);
    let on = run_ok("{}", &[], "settle\ntry-cmd ferrum.components.install {\"id\": \"server-x86_64\"}\nsettle");
    assert!(!on["toasts"].to_string().contains("Remote development is turned off"), "control: {}", on["toasts"]);
}

#[test]
fn workbench_test_open_is_a_core_test_command() {
    let (_d, ws, a, _b) = two_files();
    let body = format!("settle\ncmd workbench.test.open {{\"path\": \"{a}\"}}\nsettle");
    let st = run_ok(&off("remote"), &[], &body);
    let _ = ws;
    assert_eq!(st["active"]["title"], "a.txt");
}

const LINK: &str = "ferrum://collab/join?v=1&s=aaaaaaaaaaaaaaaaaaaaaaaaaa&k=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&p=4000&a=192.168.1.20&n=proj";

/// The real binary with exactly `args` (no script) and temporary directories only.
fn raw(settings: &str, args: &[&str]) -> (Option<i32>, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let cfg = root.join("cfg");
    for d in [&cfg, &root.join("install"), &root.join("home")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(cfg.join("settings.json"), settings).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.args(args)
        .env("FERRUM_CONFIG_DIR", &cfg)
        .env("FERRUM_STATE_DIR", cfg.join("state"))
        .env("FERRUM_COMPONENTS_DIR", root.join("components"))
        .env("FERRUM_INSTALL_DIR", root.join("install"))
        .env("HOME", root.join("home"))
        .env("FERRUM_ROUTINES_OS_LOG", root.join("os.log"))
        .env("XDG_CONFIG_HOME", root.join("xdg-config"))
        .env("FERRUM_LOG", "warn")
        .env_remove("FERRUM_TEST_COMPONENTS_MANIFEST");
    let out = common::output(&mut cmd);
    (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn join_flag_is_refused_when_collaboration_is_off() {
    let (code, err) = raw(&off("collaboration"), &["--join", LINK]);
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains(ferrum::features::Feature::Collaboration.off_text()), "{err}");
    assert!(!err.contains("192.168.1.20"), "the link is not echoed: {err}");
    assert!(err.lines().any(|l| l.contains("WARN") && l.contains("--join was refused")), "no warning in the log: {err}");
    assert!(!err.contains("aaaaaaaaaaaaaaaaaaaaaaaaaa"), "no part of the invite is logged: {err}");
    // control: with Collaboration on the same flag is accepted and the window runs
    let ((code, err), st) = run("{}", &[], "settle", &["--join", LINK]);
    assert_eq!(code, Some(0), "control: {err}");
    assert!(!st.is_null());
}

#[test]
fn remote_flag_is_refused_when_remote_is_off() {
    for args in [vec!["--remote", "wsl+Ubuntu", "/home/u"], vec!["--folder-uri", "vscode-remote://wsl+Ubuntu/home/u"]] {
        let (code, err) = raw(&off("remote"), &args);
        assert_eq!(code, Some(2), "{err}");
        assert!(err.contains(ferrum::features::Feature::Remote.off_text()), "{err}");
        assert!(err.lines().any(|l| l.contains("WARN") && l.contains("--remote was refused")), "no warning in the log: {err}");
    }
    // control: with Remote on `--remote` is accepted and the window runs
    let ((code, err), st) = run("{}", &[], "wait-state /remote/state \"connected\"", &["--remote", "test+direct:Ubuntu", "/tmp"]);
    assert_eq!(code, Some(0), "control: {err}");
    assert_eq!(st["remote"]["host"], "remote");
}

#[test]
fn run_routine_is_refused_when_agents_are_off() {
    for settings in [off("agents"), r#"{"ferrum.agent.enabled": false}"#.to_string()] {
        let (code, err) = raw(&settings, &["--run-routine", "nope"]);
        assert_eq!(code, Some(2), "{err}");
        assert!(err.contains(ferrum::features::Feature::Agents.off_text()), "{err}");
        assert!(err.lines().any(|l| l.contains("WARN") && l.contains("--run-routine was refused")), "no warning in the log: {err}");
    }
    // control: with Agents on the routine runner itself answers (an unknown routine), not the refusal
    let (_code, err) = raw("{}", &["--run-routine", "nope"]);
    assert!(!err.contains("turned off"), "control: {err}");
}

#[cfg(target_os = "linux")]
#[test]
fn agent_flag_with_agents_off_opens_the_ide_with_a_notice() {
    let st = remote_run(&off("agents"), &[], "settle", &["--agent"]);
    assert_eq!(st.pointer("/toasts/0/message").and_then(Value::as_str), Some("Agents is turned off."), "{}", st["toasts"]);
    assert_eq!(st.pointer("/toasts/0/buttons").cloned().unwrap_or(Value::Null), serde_json::json!(["Turn on", "Cancel"]), "{}", st["toasts"]);
    assert_eq!(st["mode"], "ide");
    assert!(st["auxViews"].as_array().is_none_or(Vec::is_empty), "{}", st["auxViews"]);
    assert_eq!(st["firstRun"], Value::Null);
    // control: with Agents on the same flag is Agent Mode and says nothing
    let on = remote_run("{}", &[], "settle", &["--agent"]);
    assert_eq!(on["mode"], "agent");
    assert!(!on["toasts"].to_string().contains("turned off"), "control: {}", on["toasts"]);
}

#[cfg(target_os = "linux")]
#[test]
fn open_url_with_collaboration_off_offers_turn_on() {
    let st = remote_run(&off("collaboration"), &[], "settle", &["--open-url", LINK]);
    assert_eq!(st.pointer("/toasts/0/message").and_then(Value::as_str), Some("Collaboration is turned off."), "{}", st["toasts"]);
    assert_eq!(st.pointer("/toasts/0/buttons").cloned().unwrap_or(Value::Null), serde_json::json!(["Turn on", "Cancel"]), "{}", st["toasts"]);
    assert_eq!(st["quickInput"], Value::Null);
    let names = st["process"]["threadNames"].to_string().to_lowercase();
    assert!(!names.contains("collab"), "{names}");
    assert!(!st.to_string().contains("192.168.1.20"), "the link is not kept");
    // a hostile or malformed link says nothing of itself
    let st = remote_run(&off("collaboration"), &[], "settle", &["--open-url", "ferrum://collab/join?<b>evil</b>"]);
    assert_eq!(st.pointer("/toasts/0/message").and_then(Value::as_str), Some("Collaboration is turned off."), "{}", st["toasts"]);
    // control: with Collaboration on the same link opens the join prompt
    let on = remote_run("{}", &[], "settle", &["--open-url", LINK]);
    assert!(!on["quickInput"].is_null(), "control: {}", on["toasts"]);
}

// ---- the first-start flag and the warning for a switch that is not a boolean

/// The real binary on the config directory `cfg` as it is (nothing is written into it first).
fn run_on(root: &std::path::Path, cfg: &std::path::Path, body: &str) -> (String, Value) {
    for d in [root.join("install"), root.join("home")] {
        std::fs::create_dir_all(d).unwrap();
    }
    let state = root.join("state-dump.json");
    let script = root.join("script.txt");
    std::fs::write(&script, format!("{body}\ndump-state {}\n", state.display())).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--size").arg("1440x900").arg("--script").arg(&script);
    cmd.env("FERRUM_CONFIG_DIR", cfg)
        .env("FERRUM_STATE_DIR", cfg.join("state"))
        .env("FERRUM_COMPONENTS_DIR", root.join("components"))
        .env("FERRUM_INSTALL_DIR", root.join("install"))
        .env("HOME", root.join("home"))
        .env("FERRUM_ROUTINES_OS_LOG", root.join("os.log"))
        .env("XDG_CONFIG_HOME", root.join("xdg-config"))
        .env("FERRUM_LOG", "warn")
        .env_remove("FERRUM_TEST_COMPONENTS_MANIFEST");
    let out = common::output(&mut cmd);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let st = std::fs::read_to_string(&state).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    (String::from_utf8_lossy(&out.stderr).into_owned(), st)
}

#[test]
fn the_first_start_is_recorded_before_anything_writes_settings_or_state() {
    let dir = tempfile::tempdir().unwrap();
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let cfg = root.join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let (_, st) = run_on(&root, &cfg, "settle");
    assert_eq!(st["firstStart"], true, "an empty config directory is a first start");
    // The window layout alone would not turn the next start into an ordinary one, but the first
    // start writes the feature defaults into settings.json, which does.
    assert!(cfg.join("ui-state.json").exists(), "the first run wrote its layout");
    assert!(cfg.join("settings.json").exists(), "the first run wrote the feature defaults");
    let (_, st) = run_on(&root, &cfg, "settle");
    assert_eq!(st["firstStart"], false, "the next start is an ordinary one");
    // control: a user settings file alone, and a state file alone, are not first starts
    for file in ["settings.json", "state.json"] {
        let dir = tempfile::tempdir().unwrap();
        let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(cfg.join(file), "{}").unwrap();
        let (_, st) = run_on(&root, &cfg, "settle");
        assert_eq!(st["firstStart"], false, "{file}");
    }
}

#[test]
fn a_switch_that_is_not_a_boolean_puts_one_warning_in_the_log() {
    let ((code, err), st) = run(r#"{"ferrum.features.collaboration": "false", "ferrum.features.remote": 0}"#, &[], "settle", &[]);
    assert_eq!(code, Some(0), "{err}");
    for key in ["ferrum.features.collaboration", "ferrum.features.remote"] {
        let n = err.lines().filter(|l| l.contains("WARN") && l.contains(&format!("{key} must be true or false; using the default"))).count();
        assert_eq!(n, 1, "{key}: {err}");
    }
    // the feature keeps its default
    assert_eq!(st["features"]["collaboration"]["on"], true);
    assert_eq!(st["features"]["remote"]["on"], true);
    // control: booleans warn about nothing
    let ((code, err), _) = run(r#"{"ferrum.features.collaboration": false}"#, &[], "settle", &[]);
    assert_eq!(code, Some(0), "{err}");
    assert!(!err.contains("must be true or false"), "{err}");
}

// ---- the entry points of a switched-off feature refuse before they start anything

const FAKE_ACP: &str = env!("CARGO_BIN_EXE_ferrum-fake-acp-agent");
const FAKE_LSP: &str = env!("CARGO_BIN_EXE_ferrum-fake-lsp");

fn entry(feature: &str, extra: &str) -> String {
    format!("cmd workbench.test.featureEntry {{\"feature\": \"{feature}\"{extra}}}\n")
}

fn names(st: &Value) -> String {
    st["process"]["threadNames"].to_string().to_lowercase()
}

fn children(st: &Value) -> usize {
    st["process"]["children"].as_array().map_or(0, Vec::len)
}

fn sockets(st: &Value) -> u64 {
    st["process"]["sockets"].as_u64().unwrap_or(0)
}

fn has_toast(st: &Value, text: &str) -> bool {
    st["toasts"].to_string().contains(text)
}

/// Settings with the fake ACP agent as the default agent (its program file is `turns`).
fn agent_settings(dir: &std::path::Path, extra: &str) -> String {
    let turns = dir.join("fake-acp.json");
    std::fs::write(&turns, r#"{"profile": "claude", "turns": [[{"text": "done"}]]}"#).unwrap();
    format!(
        r#"{{{extra}"ferrum.collab.listen": "loopback", "ferrum.agent.defaultAgent": "fake",
        "ferrum.agent.customAgents": [{{"id": "fake", "name": "Fake Agent", "command": "{FAKE_ACP}", "args": ["{}"], "preferredMode": "acceptEdits", "usesClientFs": true, "usesClientTerminal": false}}]}}"#,
        turns.display()
    )
}

#[cfg(target_os = "linux")]
#[test]
fn collaboration_off_opens_no_listener() {
    let (_d, ws, _a, _b) = two_files();
    let w = ws.to_str().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let before_path = scratch.path().join("before.json");
    let script = format!("settle\ndump-state {}\n{}wait 300", before_path.display(), entry("collaboration", ""));
    let go = |settings: &str| {
        let ((code, err), st) = run_x(settings, &[], &script, &[w], true, &[]);
        assert_eq!(code, Some(0), "{err}");
        let before: Value = serde_json::from_str(&std::fs::read_to_string(&before_path).unwrap()).unwrap();
        (before, st)
    };
    let (before, st) = go(r#"{"ferrum.collab.listen": "loopback", "ferrum.features.collaboration": false}"#);
    assert_eq!(sockets(&st), sockets(&before), "a socket was opened");
    assert_eq!(st["collab"]["role"], "none", "{}", st["collab"]);
    assert!(st["collab"]["host"].is_null());
    assert!(!names(&st).contains("collab"), "{}", names(&st));
    assert!(has_toast(&st, ferrum::features::Feature::Collaboration.off_text()), "{}", st["toasts"]);
    // control: with Collaboration on the same call opens the listener
    let (before, st) = go(r#"{"ferrum.collab.listen": "loopback"}"#);
    assert!(sockets(&st) > sockets(&before), "control: no listener: {} vs {}", sockets(&st), sockets(&before));
    assert_eq!(st["collab"]["role"], "host", "{}", st["collab"]);
}

#[cfg(target_os = "linux")]
#[test]
fn collaboration_off_joins_nothing() {
    let st = run_ok(&off("collaboration"), &[], &format!("settle\n{}wait 300", entry("collaboration", &format!(r#", "entry": "join", "link": "{LINK}""#))));
    assert!(has_toast(&st, ferrum::features::Feature::Collaboration.off_text()), "{}", st["toasts"]);
    assert_eq!(st["remote"]["host"], "local");
    assert!(!names(&st).contains("collab"), "{}", names(&st));
    assert_eq!(st["collab"]["role"], "none");
}

#[cfg(target_os = "linux")]
#[test]
fn agents_off_spawns_no_agent() {
    let (_d, ws, _a, _b) = two_files();
    let w = ws.to_str().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let settings = agent_settings(scratch.path(), r#""ferrum.features.agents": false,"#);
    let script = format!("settle\n{}wait 500\n{}wait 500", entry("agents", r#", "entry": "detect""#), entry("agents", r#", "entry": "start""#));
    let ((code, err), st) = run_x(&settings, &[], &script, &[w], true, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(children(&st), 0, "{}", st["process"]["children"]);
    assert_eq!(st["agent"]["detectRuns"], 0, "a detection ran");
    assert!(!names(&st).contains("ferrum-agent") && !names(&st).contains("acp-"), "{}", names(&st));
    assert_eq!(st["agent"]["conns"].as_array().map_or(0, Vec::len), 0);
    assert_eq!(st["agent"]["unavailable"], ferrum::features::Feature::Agents.off_text(), "{}", st["agent"]["unavailable"]);
    // control: with Agents on the agent is found and started
    let settings = agent_settings(scratch.path(), "");
    let script = format!("settle\n{}wait-for 15000 /agent/availKind/fake == \"ready\"\n{s}wait 1500\n{s}wait 1500", entry("agents", r#", "entry": "detect""#), s = entry("agents", r#", "entry": "start""#));
    let ((code, err), on) = run_x(&settings, &[], &script, &[w], true, &[]);
    assert_eq!(code, Some(0), "control: {err}");
    assert!(on["agent"]["detectRuns"].as_u64().unwrap_or(0) >= 1, "control");
    assert!(on["agent"]["conns"].as_array().map_or(0, Vec::len) >= 1 || children(&on) >= 1, "control: no agent started: {} {}", on["agent"]["conns"], on["toasts"]);
}

#[cfg(target_os = "linux")]
fn lsp_run(settings: &str, ws_settings: Option<&str>, install: bool) -> (Value, bool) {
    let dir = tempfile::tempdir().unwrap();
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("ws");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(ws.join(".vscode")).unwrap();
    std::fs::write(ws.join("src/main.rs"), "fn main() {}\n").unwrap();
    if let Some(w) = ws_settings {
        std::fs::write(ws.join(".vscode/settings.json"), w).unwrap();
    }
    let (log, cfgf) = (root.join("fake.jsonl"), root.join("fake.json"));
    std::fs::write(&cfgf, serde_json::json!({"doc_dir": root.join("docs").to_string_lossy(), "log": log.to_string_lossy()}).to_string()).unwrap();
    std::fs::create_dir_all(root.join("docs")).unwrap();
    let mut s: Value = serde_json::from_str(settings).unwrap();
    s["ferrum.lsp.servers"] = serde_json::json!({"rust": {"command": FAKE_LSP, "args": []}});
    let body = format!("settle\n{}cmd workbench.test.open {{\"path\": \"{}\"}}\nwait 800", if install { entry("languageServers", "") } else { String::new() }, ws.join("src/main.rs").display());
    let ((code, err), st) = run_x(&s.to_string(), &[], &body, &[ws.to_str().unwrap()], true, &[("FERRUM_FAKE_LSP", cfgf.to_str().unwrap())]);
    assert_eq!(code, Some(0), "{err}");
    (st, log.exists())
}

#[cfg(target_os = "linux")]
#[test]
fn language_servers_off_starts_no_server() {
    // The entry point called directly (the command table would not find it).
    let (st, started) = lsp_run(&off("languageServers"), None, true);
    assert_eq!(children(&st), 0, "{}", st["process"]["children"]);
    assert!(!started, "the fake server ran");
    // control: the same with the feature on starts the server
    let (st, started) = lsp_run("{}", None, true);
    assert!(started || children(&st) > 0, "control: no server started");
}

#[cfg(target_os = "linux")]
#[test]
fn workspace_cannot_reenable_language_servers() {
    let (st, started) = lsp_run(&off("languageServers"), Some(r#"{"ferrum.features.languageServers": true, "ferrum.lsp.enabled": true}"#), true);
    assert_eq!(children(&st), 0, "{}", st["process"]["children"]);
    assert!(!started, "a workspace value started the server");
}

// ---- every starter refuses by name, and the controls do not

fn refused_list(st: &Value) -> Vec<String> {
    st["featuresRefused"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect()
}

fn routine_json(host: Option<&str>) -> Value {
    use ferrum_agent::routines::{AgentKind, Routine, Schedule, Where};
    Routine {
        id: "r0000000000f3".into(),
        name: "Tidy".into(),
        folder: "/tmp".into(),
        host: host.map(str::to_string),
        agent: AgentKind::Claude,
        prompt: "x".into(),
        mode: "acceptEdits".into(),
        schedule: Schedule::Weekdays { hh: 9, mm: 0 },
        enabled: true,
        run_if_missed: false,
        notify_success: false,
        when_closed: true,
        place: Where::Local,
        since: 0,
        created: 0,
    }
    .to_json()
}

fn entries(feature: &str, names: &[&str], extra: &str) -> String {
    names.iter().map(|n| entry(feature, &format!(r#", "entry": "{n}"{extra}"#))).collect()
}

/// Agents: the guarded starters of the agent service, history, the `@` search, the customize
/// requests, Agent Mode's new window and the routines (`guard::project_gate`, `new_session`, `warm`,
/// `spawn_snapshot`, `prompt_check`; `history::save`, `claude_request`; `at_files::search`;
/// `customize::submit`; `spawn_window`; `routines::start_run`, `ensure_timer`, `os_job`, the cloud
/// `job` and `start_remote_run`). `attach::query` has no entry here: it needs a remote agent host
/// (an `Arc<RemoteAgents>`), which `ensure_remote` never opens with Agents off.
#[cfg(target_os = "linux")]
#[test]
fn agents_off_refuses_every_starter_by_name() {
    let (_d, ws, _a, _b) = two_files();
    let w = ws.to_str().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let rj = routine_json(Some("wsl+Ubuntu")).to_string();
    let extra = format!(r#", "id": "r0000000000f3", "routine": {rj}"#);
    let local_extra = format!(r#", "id": "r0000000000f3", "routine": {}"#, routine_json(None));
    let script = format!(
        "settle\n{}{}{}{}wait 500",
        entries("agents", &["probe", "spawnWindow"], ""),
        entries("agents", &["routine:run", "routine:timer", "routine:cloud"], &extra),
        entries("agents", &["routine:register"], &local_extra),
        ""
    );
    let sites = ["save", "claude_request", "search", "submit", "project_gate", "new_session", "warm", "spawn_snapshot", "prompt_check", "spawn_window", "start_run", "ensure_timer", "os_job", "job", "start_remote_run"];
    let settings = agent_settings(scratch.path(), r#""ferrum.features.agents": false,"#);
    let ((code, err), st) = run_x(&settings, &[], &script, &[w], true, &[]);
    assert_eq!(code, Some(0), "{err}");
    let got = refused_list(&st);
    for s in sites {
        assert!(got.iter().any(|g| g == s), "no refusal at {s}: {got:?}");
    }
    assert_eq!(children(&st), 0, "{}", st["process"]["children"]);
    let n = names(&st);
    assert!(!n.contains("ferrum-agent") && !n.contains("ferrum-routine") && !n.contains("ferrum-customize"), "{n}");
    // control: with Agents on none of them is refused
    let settings = agent_settings(scratch.path(), "");
    let ((code, err), on) = run_x(&settings, &[], &script, &[w], true, &[]);
    assert_eq!(code, Some(0), "control: {err}");
    assert_eq!(refused_list(&on), Vec::<String>::new(), "control");
}

/// The harness keeps a routine registration off the real OS scheduler: with fake `systemctl` and
/// `crontab` first on `PATH` that record every call, registering a `when_closed` routine with
/// Agents on never runs either of them (the harness sends the commands to its own log).
#[cfg(target_os = "linux")]
#[test]
fn a_registered_routine_never_reaches_the_real_scheduler() {
    use std::os::unix::fs::PermissionsExt;
    let (_d, ws, _a, _b) = two_files();
    let w = ws.to_str().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let fakes = tempfile::tempdir().unwrap();
    let calls = fakes.path().join("calls.log");
    let bin = fakes.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for (name, code) in [("systemctl", 1), ("crontab", 0)] {
        let p = bin.join(name);
        std::fs::write(&p, format!("#!/bin/sh\necho \"{name} $*\" >> '{}'\ncat > /dev/null\nexit {code}\n", calls.display())).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let local_extra = format!(r#", "id": "r0000000000f3", "routine": {}"#, routine_json(None));
    let script = format!("settle\n{}wait 500", entries("agents", &["routine:register"], &local_extra));
    let settings = agent_settings(scratch.path(), "");
    let ((code, err), _st) = run_x(&settings, &[], &script, &[w], true, &[("PATH", &path)]);
    assert_eq!(code, Some(0), "{err}");
    let got = std::fs::read_to_string(&calls).unwrap_or_default();
    assert_eq!(got, "", "the test ran the scheduler commands on PATH");
}

/// Agents turned off while Ferrum was closed (a settings edit): at the next start the stored routines
/// that run while Ferrum is closed leave the OS scheduler, once, off the UI thread. Only the fake
/// scheduler log is used (and fake `systemctl` / `crontab` first on `PATH` prove nothing real ran).
#[cfg(target_os = "linux")]
#[test]
fn a_start_with_agents_off_takes_the_routines_out_of_the_scheduler() {
    use std::os::unix::fs::PermissionsExt;
    let (_d, ws, _a, _b) = two_files();
    let w = ws.to_str().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let rdir = scratch.path().join("store");
    let r = ferrum_agent::routines::Routine::from_json(&routine_json(None)).unwrap();
    ferrum_agent::routines::store::Store::at_config(&rdir).save(&[r]).unwrap();
    let rel = std::path::Path::new("routines").join("routines.json");
    let text = std::fs::read_to_string(rdir.join(&rel)).unwrap();
    let log = scratch.path().join("os.log");
    let calls = scratch.path().join("calls.log");
    let bin = scratch.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for name in ["systemctl", "crontab"] {
        let p = bin.join(name);
        std::fs::write(&p, format!("#!/bin/sh\necho \"{name} $*\" >> '{}'\nexit 1\n", calls.display())).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let envs = [("FERRUM_ROUTINES_OS_LOG", log.to_str().unwrap()), ("PATH", path.as_str())];
    let settings = agent_settings(scratch.path(), r#""ferrum.features.agents": false,"#);
    let ((code, err), _) = run_x(&settings, &[(rel.to_str().unwrap(), &text)], "settle\nwait 1500", &[w], true, &envs);
    assert_eq!(code, Some(0), "{err}");
    let got = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(got.contains("\"disable\"") && got.contains("ferrum-routine-r0000000000f3.timer"), "the routine stayed in the scheduler: {got:?}");
    assert_eq!(got.matches("\"disable\"").count(), 1, "once: {got}");
    assert_eq!(std::fs::read_to_string(&calls).unwrap_or_default(), "", "a real scheduler command ran");
    // control: with Agents on nothing is taken out at start
    std::fs::remove_file(&log).unwrap();
    let settings = agent_settings(scratch.path(), "");
    let ((code, err), _) = run_x(&settings, &[(rel.to_str().unwrap(), &text)], "settle\nwait 1500", &[w], true, &envs);
    assert_eq!(code, Some(0), "{err}");
    assert!(!std::fs::read_to_string(&log).unwrap_or_default().contains("\"disable\""), "control");
}

/// Collaboration: `copy_link_ssh`, `begin`, `retry`, `start_join_via` and `start` each refuse by name.
#[cfg(target_os = "linux")]
#[test]
fn collaboration_off_refuses_every_starter_by_name() {
    let script = format!("settle\n{}wait 300", entries("collaboration", &["copyLinkSsh", "begin", "retry", "start"], "") + &entry("collaboration", &format!(r#", "entry": "join", "link": "{LINK}""#)));
    let st = run_ok(&off("collaboration"), &[], &script);
    let got = refused_list(&st);
    for s in ["copy_link_ssh", "begin", "retry", "start", "start_join_via"] {
        assert!(got.iter().any(|g| g == s), "no refusal at {s}: {got:?}");
    }
    assert_eq!(st["collab"]["role"], "none");
    // control: with it on none is refused
    let on = run_ok("{}", &[], &script);
    assert_eq!(refused_list(&on), Vec::<String>::new(), "control");
}

/// Remote: the two listing threads and the scratch flow's WSL listing refuse by name (the sign-in,
/// reconnect and resume refusals are in `remote_launchers.rs`, which has a remote window).
#[cfg(target_os = "linux")]
#[test]
fn remote_off_refuses_the_listing_threads_by_name() {
    let script = format!("settle\n{}wait 300", entries("remote", &["listing", "distroList", "listDistros"], ""));
    let st = run_ok(&off("remote"), &[], &script);
    let got = refused_list(&st);
    for s in ["spawn_listing", "start_distro_list", "list_distros"] {
        assert!(got.iter().any(|g| g == s), "no refusal at {s}: {got:?}");
    }
    assert!(!names(&st).contains("ferrum-wsl-list") && !names(&st).contains("ferrum-test-listing"), "{}", names(&st));
    let on = run_ok("{}", &[], &script);
    assert_eq!(refused_list(&on), Vec::<String>::new(), "control");
}

/// Language servers: no manager on any path. The two guards are tested alone: `new_manager`'s
/// (the dumped `manager`) and the `enabled` conjunct of `install` (the dumped `enabled`); a folder
/// switch's `stop_all` and a remote window's connect are the paths that used to make one.
#[cfg(target_os = "linux")]
#[test]
fn language_servers_off_makes_no_manager_on_any_path() {
    let (_d, ws, _a, _b) = two_files();
    let w = ws.to_str().unwrap();
    let script = format!("settle\n{}{}wait 300", entry("languageServers", r#", "entry": "install""#), entry("languageServers", r#", "entry": "stopAll""#));
    let st = run_ok_args(&off("languageServers"), &script, &[w]);
    assert_eq!(st["lsp"]["manager"], false, "{}", st["lsp"]);
    assert_eq!(st["lsp"]["enabled"], false, "{}", st["lsp"]);
    assert!(refused_list(&st).iter().any(|s| s == "new_manager"));
    assert_eq!(children(&st), 0);
    // a remote window: the connect and the stop make no hosted manager either
    let remote = format!("wait-state /remote/state \"connected\"\n{script}");
    let st = remote_run(&off("languageServers"), &[], &remote, &["--remote", "test+direct:Ubuntu", w]);
    assert_eq!(st["lsp"]["manager"], false, "{}", st["lsp"]);
    // control: with the feature on the same path has a manager
    let on = run_ok_args("{}", &script, &[w]);
    assert_eq!(on["lsp"]["manager"], true, "control: {}", on["lsp"]);
    assert_eq!(on["lsp"]["enabled"], true);
}


// ---- a switch takes effect in the running window

/// The modal's primary button (first; the default is Cancel): after the input guard, Left then Enter.
const PRESS_PRIMARY: &str = "wait-for 5000 /modal != null\nadvance 500\nkey left\nkey enter\n";
/// Cancel: the default button.
const PRESS_CANCEL: &str = "wait-for 5000 /modal != null\nadvance 500\nkey enter\n";

fn disable(id: &str) -> String {
    format!("cmd ferrum.features.disable {{\"id\": \"{id}\"}}\n")
}

fn enable(id: &str) -> String {
    format!("cmd ferrum.features.enable {{\"id\": \"{id}\"}}\n")
}

/// What the settings file says about a switch: `Some(bool)`, or `None` when it names none.
fn file_says(text: &str, id: &str) -> Option<bool> {
    serde_json::from_str::<Value>(text).ok()?.get(format!("ferrum.features.{id}")).and_then(Value::as_bool)
}

fn dump_to(path: &std::path::Path) -> String {
    format!("dump-state {}\n", path.display())
}

fn read(path: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).unwrap()
}

fn url_calls(st: &Value) -> Vec<String> {
    st["urlHandler"]["calls"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect()
}

#[cfg(target_os = "linux")]
#[test]
fn turning_collaboration_off_while_hosting_asks_then_ends() {
    let (_d, ws, _a, _b) = two_files();
    let w = ws.to_str().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let (before, modal) = (scratch.path().join("before.json"), scratch.path().join("modal.json"));
    let script = format!(
        "settle\n{}{}wait-state 10000 /collab/role \"host\"\n{}wait-for 5000 /modal != null\n{}{PRESS_PRIMARY}wait-state 10000 /collab/role \"none\"\nwait 800",
        dump_to(&before),
        entry("collaboration", ""),
        disable("collaboration"),
        dump_to(&modal)
    );
    let ((code, err), st, file) = run_cfg(r#"{"ferrum.collab.listen": "loopback"}"#, &[], &script, &[w], true, &[]);
    assert_eq!(code, Some(0), "{err}");
    let (before, m) = (read(&before), read(&modal));
    assert_eq!(m["modal"]["message"], "End the collaboration session to turn Collaboration off?", "{}", m["modal"]);
    assert_eq!(m["modal"]["buttons"], serde_json::json!(["End session and turn off", "Cancel"]));
    assert_eq!(m["features"]["collaboration"]["on"], true, "nothing changed before the answer");
    assert!(sockets(&m) > sockets(&before), "the session listens while the question is open");
    // after the answer
    assert!(st["collab"]["host"].is_null(), "{}", st["collab"]);
    assert_eq!(sockets(&st), sockets(&before), "the listener is gone");
    assert_eq!(file_says(&file, "collaboration"), Some(false), "{file}");
    assert_eq!(st["features"]["collaboration"]["commands"], 0);
    assert_eq!(st["features"]["collaboration"]["on"], false);
    assert!(st["modal"].is_null());
    assert!(!names(&st).contains("collab") && !names(&st).contains("ferrum-url-handl"), "{}", names(&st));
    // the URL handler: registered at start-up, removed with the switch
    let calls = url_calls(&st);
    assert!(calls.first().is_some_and(|c| c.starts_with("register ")) && calls.last().map(String::as_str) == Some("unregister"), "{calls:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn cancel_keeps_everything() {
    let (_d, ws, _a, _b) = two_files();
    let w = ws.to_str().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let before = scratch.path().join("before.json");
    let script = format!("settle\n{}{}wait-state 10000 /collab/role \"host\"\n{}{PRESS_CANCEL}wait 800", dump_to(&before), entry("collaboration", ""), disable("collaboration"));
    let ((code, err), st, file) = run_cfg(r#"{"ferrum.collab.listen": "loopback"}"#, &[], &script, &[w], true, &[]);
    assert_eq!(code, Some(0), "{err}");
    let before = read(&before);
    assert_eq!(st["collab"]["role"], "host", "{}", st["collab"]);
    assert!(sockets(&st) > sockets(&before), "the listener is still there");
    assert_eq!(st["features"]["collaboration"]["on"], true);
    assert!(st["features"]["collaboration"]["commands"].as_u64().unwrap() > 0);
    assert_ne!(file_says(&file, "collaboration"), Some(false), "the file must not say off: {file}");
    assert!(st["modal"].is_null());
    assert_eq!(url_calls(&st).len(), 1, "{:?}", url_calls(&st));
    // asking for the same thing again with nothing to ask about changes nothing either
    let script = format!("settle\n{}wait 300", enable("collaboration"));
    let ((code, err), st, file) = run_cfg("{}", &[], &script, &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(st["features"]["collaboration"]["on"], true);
    assert_eq!(file_says(&file, "collaboration"), None, "an already-on switch writes nothing: {file}");
}

#[cfg(target_os = "linux")]
#[test]
fn turning_agents_on_live_installs_once() {
    let scratch = tempfile::tempdir().unwrap();
    let (first, offp, again, cmds) = (scratch.path().join("first.json"), scratch.path().join("off.json"), scratch.path().join("again.json"), scratch.path().join("commands.txt"));
    let script = format!(
        "settle\n{enable}settle\n{}{disable}settle\n{}{enable}settle\n{}dump-commands {}\n",
        dump_to(&first),
        dump_to(&offp),
        dump_to(&again),
        cmds.display(),
        enable = enable("agents"),
        disable = disable("agents")
    );
    let ((code, err), _, file) = run_cfg(&off("agents"), &[], &script, &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert!(!err.contains("registered twice"), "{err}");
    let (first, off_st, again) = (read(&first), read(&offp), read(&again));
    // enabled live: the chat view and the commands are there
    assert!(!first["auxViews"].as_array().unwrap().is_empty(), "{}", first["auxViews"]);
    let n = first["features"]["agents"]["registered"].as_u64().unwrap();
    assert!(n > 0 && first["features"]["agents"]["commands"].as_u64() == Some(n), "{}", first["features"]["agents"]);
    // disabled again: no view, no command, nothing registered twice later
    assert!(off_st["auxViews"].as_array().unwrap().is_empty(), "{}", off_st["auxViews"]);
    assert_eq!(off_st["features"]["agents"]["commands"], 0);
    assert_eq!(off_st["features"]["agents"]["registered"], n);
    assert_eq!(again["features"]["agents"]["registered"], n, "no duplicates");
    assert_eq!(again["features"]["agents"]["commands"], n);
    assert_eq!(again["auxViews"], first["auxViews"]);
    assert_eq!(file_says(&file, "agents"), Some(true));
    // the same commands as a start with Agents on (the pinned list)
    let want = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/commands.txt")).unwrap();
    let mut got: Vec<&str> = std::fs::read_to_string(&cmds).unwrap().leak().lines().collect();
    let mut want: Vec<&str> = want.leak().lines().collect();
    got.sort();
    want.sort();
    assert_eq!(got, want);
}

/// Vault does not need Agents (it has a view of its own): turning Agents off leaves the vault
/// service thread and its commands as they were, and the service can be started again.
#[cfg(target_os = "linux")]
#[test]
fn agents_off_leaves_the_vault_service_running() {
    let scratch = tempfile::tempdir().unwrap();
    let (on, offp) = (scratch.path().join("on.json"), scratch.path().join("off.json"));
    let start = "cmd workbench.test.featureEntry {\"feature\": \"agents\", \"entry\": \"vaultStart\"}\n";
    let script = format!(
        "settle\ncmd vault.refresh\nwait-for 10000 /vault/loaded == true\n{}{}settle\nwait 800\n{start}wait 300\n{}",
        dump_to(&on),
        disable("agents"),
        dump_to(&offp),
    );
    let ((code, err), _, _) = run_cfg("{}", &[], &script, &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    let (on, off_st) = (read(&on), read(&offp));
    let threads = |st: &Value| st["process"]["threadNames"].to_string();
    assert!(threads(&on).contains("vault-service"), "control: the service ran: {}", threads(&on));
    assert_eq!(off_st["features"]["agents"]["on"], false);
    assert_eq!(off_st["features"]["vault"]["on"], true);
    assert!(threads(&off_st).contains("vault-service"), "the vault service stopped with Agents: {}", threads(&off_st));
    assert!(!off_st["featuresRefused"].to_string().contains("vault_service"), "{}", off_st["featuresRefused"]);
    assert!(!off_st["toasts"].to_string().contains("vault service stopped"), "{}", off_st["toasts"]);
}

#[cfg(target_os = "linux")]
#[test]
fn hand_edit_turns_collaboration_off_live() {
    let script = format!("settle\nwrite-file $CFG/settings.json {}\nwait-state 10000 /features/collaboration/on false\nwait 500", r#"{"ferrum.features.collaboration": false}"#);
    let ((code, err), st, file) = run_cfg("{}", &[], &script, &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(st["features"]["collaboration"]["on"], false);
    assert_eq!(st["features"]["collaboration"]["commands"], 0);
    assert!(st["modal"].is_null(), "nobody clicked: {}", st["modal"]);
    assert_eq!(st["collab"]["role"], "none");
    assert_eq!(file_says(&file, "collaboration"), Some(false));
    assert_eq!(url_calls(&st).last().map(String::as_str), Some("unregister"), "{:?}", url_calls(&st));
    let ctx = st["context"].as_array().unwrap();
    assert!(!ctx.iter().any(|k| k == "ferrum.feature.collaboration"), "{ctx:?}");
    // and back on by hand
    let script = format!(
        "settle\nwrite-file $CFG/settings.json {}\nwait-state 10000 /features/collaboration/on true\nwait 500",
        r#"{"ferrum.features.collaboration": true}"#
    );
    let ((code, err), st, _) = run_cfg(&off("collaboration"), &[], &script, &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(st["features"]["collaboration"]["on"], true);
    assert!(st["features"]["collaboration"]["commands"].as_u64().unwrap() > 0);
    assert!(url_calls(&st).last().is_some_and(|c| c.starts_with("register ")), "{:?}", url_calls(&st));
}

#[cfg(target_os = "linux")]
#[test]
fn a_workspace_value_changes_no_switch_live() {
    let (_d, ws, _a, _b) = two_files();
    std::fs::create_dir_all(ws.join(".vscode")).unwrap();
    let w = ws.to_str().unwrap();
    let wsfile = ws.join(".vscode/settings.json");
    let script = format!(
        "settle\nwrite-file {} {}\nwait 1500\n",
        wsfile.display(),
        r#"{"window.zoomLevel": 2, "ferrum.features.collaboration": false, "ferrum.features.agents": false, "ferrum.features.languageServers": false, "ferrum.features.remote": false}"#
    );
    let ((code, err), st, file) = run_cfg("{}", &[], &script, &[w], true, &[]);
    assert_eq!(code, Some(0), "{err}");
    for id in ["agents", "collaboration", "remote", "languageServers"] {
        assert_eq!(st["features"][id]["on"], true, "{id}");
    }
    assert!(st["modal"].is_null());
    assert_eq!(file_says(&file, "agents"), None);
    // control: the workspace file was read and applied (another key of it took effect)
    assert_eq!(st["zoom"], 2.0, "the reload did not happen: {}", st["zoom"]);
    // and a workspace `true` cannot turn back on what the user turned off
    let script = format!("settle\nwrite-file {} {}\nwait 1500\n", wsfile.display(), r#"{"ferrum.features.collaboration": true}"#);
    let ((code, err), st, _) = run_cfg(&off("collaboration"), &[], &script, &[w], true, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(st["features"]["collaboration"]["on"], false);
}

#[cfg(target_os = "linux")]
#[test]
fn turning_collaboration_on_registers_the_url_handler() {
    let script = format!(
        "settle\n{}wait-state 10000 /features/collaboration/on true\nwait-state 10000 /urlHandler/calls/0 {}\n{}wait-state 10000 /features/collaboration/on false\nwait 500",
        enable("collaboration"),
        "\"__REGISTER__\"",
        disable("collaboration")
    );
    // the exact exe path is the test binary's: ask for the prefix through a pointer on the state instead
    let script = script.replace("wait-state 10000 /urlHandler/calls/0 \"__REGISTER__\"\n", "wait-for 10000 /urlHandler/calls/0 contains \"register \"\n");
    let ((code, err), st, _) = run_cfg(&off("collaboration"), &[], &script, &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    let calls = url_calls(&st);
    assert!(calls.len() == 2 && calls[0].starts_with("register ") && calls[1] == "unregister", "{calls:?}");
    // nothing at start-up with it off: no call, no thread
    let ((code, err), st, _) = run_cfg(&off("collaboration"), &[], "settle\nwait 500", &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert!(url_calls(&st).is_empty(), "{:?}", url_calls(&st));
    assert!(!names(&st).contains("ferrum-url-handl"));
}

#[cfg(target_os = "linux")]
#[test]
fn collaboration_on_at_startup_registers_once() {
    let script = format!("settle\nwait-for 10000 /urlHandler/calls/0 contains \"register \"\n{}{}wait 500", enable("collaboration"), enable("collaboration"));
    let ((code, err), st, _) = run_cfg("{}", &[], &script, &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    let calls = url_calls(&st);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].starts_with("register "));
    // not a fake in a window that is not scripted is covered by the unit tests; here it is a fake
    assert!(st["urlHandler"].is_object());
}

#[cfg(target_os = "linux")]
#[test]
fn turn_on_in_a_notice_changes_only_the_setting() {
    // where the notice's first button (Turn on) is
    let ((code, err), st, _) = run_cfg(&off("collaboration"), &[], "settle", &["--open-url", LINK], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    let r = st.pointer("/toasts/0/buttonRects/0").and_then(Value::as_array).cloned().unwrap_or_else(|| panic!("{}", st["toasts"]));
    let (x, y) = (r[0].as_f64().unwrap() + r[2].as_f64().unwrap() / 2.0, r[1].as_f64().unwrap() + r[3].as_f64().unwrap() / 2.0);
    // press it
    let script = format!("settle\nclick {x} {y}\nwait-state 10000 /features/collaboration/on true\nwait 500");
    let ((code, err), st, file) = run_cfg(&off("collaboration"), &[], &script, &["--open-url", LINK], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(file_says(&file, "collaboration"), Some(true));
    // the link that was refused is not followed: no join prompt, no dial, no session
    assert!(st["quickInput"].is_null(), "{}", st["quickInput"]);
    assert_eq!(st["collab"]["role"], "none", "{}", st["collab"]);
    assert!(!names(&st).contains("collab-"), "{}", names(&st));
    assert!(!st.to_string().contains("192.168.1.20"), "the link is not kept");
    // and the command the button runs does the same
    let script = format!("settle\n{}wait-state 10000 /features/collaboration/on true\nwait 500", enable("collaboration"));
    let ((code, err), st, file) = run_cfg(&off("collaboration"), &[], &script, &["--open-url", LINK], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(file_says(&file, "collaboration"), Some(true));
    assert!(st["quickInput"].is_null());
}

/// A change from the settings file asks nothing, but says what it ended.
#[cfg(target_os = "linux")]
#[test]
fn hand_edit_while_hosting_ends_the_session_and_says_so() {
    let (_d, ws, _a, _b) = two_files();
    let w = ws.to_str().unwrap();
    let script = format!(
        "settle\n{}wait-state 10000 /collab/role \"host\"\nwrite-file $CFG/settings.json {}\nwait-state 10000 /features/collaboration/on false\nwait 800",
        entry("collaboration", ""),
        r#"{"ferrum.collab.listen": "loopback", "ferrum.features.collaboration": false}"#
    );
    let ((code, err), st, _) = run_cfg(r#"{"ferrum.collab.listen": "loopback"}"#, &[], &script, &[w], true, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert!(st["modal"].is_null(), "{}", st["modal"]);
    assert_eq!(st["collab"]["role"], "none", "{}", st["collab"]);
    assert!(has_toast(&st, "Collaboration was turned off in the settings. The collaboration session ended."), "{}", st["toasts"]);
}

/// What a window shows of its features: views, tabs, status items, title-bar controls, commands.
fn shape(st: &Value) -> Value {
    let ids = |v: &Value, k: &str| -> Vec<String> { v.as_array().into_iter().flatten().filter_map(|x| x[k].as_str().map(str::to_string)).collect() };
    let feats: Vec<Value> = ["agents", "collaboration", "vault", "remote", "languageServers"].iter().map(|f| serde_json::json!([st["features"][f]["on"], st["features"][f]["commands"], st["features"][f]["registered"]])).collect();
    serde_json::json!({
        "sidebar": st["sidebarViews"].as_array().into_iter().flatten().filter_map(|v| v["id"].as_str()).collect::<Vec<_>>(),
        "aux": st["auxViews"].as_array().into_iter().flatten().filter_map(|v| v["id"].as_str()).collect::<Vec<_>>(),
        "panel": st["panelViews"].as_array().into_iter().flatten().filter_map(|v| v["id"].as_str()).collect::<Vec<_>>(),
        "status": st["statusById"].as_object().map(|o| { let mut k: Vec<_> = o.keys().cloned().collect(); k.sort(); k }),
        "controls": ids(&st["titleBar"]["controls"], "id"),
        "features": feats,
    })
}

/// Every feature off at start, then each turned on live, is the window of a start with all on; and a
/// feature switched off and on again leaves nothing behind (by name), with every feature idle.
#[cfg(target_os = "linux")]
#[test]
fn every_feature_on_live_is_the_window_of_a_start_with_it_on() {
    let (_d, ws, _a, _b) = two_files();
    let w = ws.to_str().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let (cmds_a, cmds_b) = (scratch.path().join("a.txt"), scratch.path().join("b.txt"));
    let all_off = r#"{"ferrum.features.agents": false, "ferrum.features.collaboration": false, "ferrum.features.remote": false, "ferrum.features.languageServers": false}"#;
    let ids = ["agents", "collaboration", "remote", "languageServers"];
    let on_script: String = ids.iter().map(|i| enable(i)).collect();
    let ((code, err), live, _) = run_cfg(all_off, &[], &format!("settle\n{on_script}settle\nwait 800\ndump-commands {}", cmds_a.display()), &[w], true, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert!(!err.contains("registered twice"), "{err}");
    let ((code, err), start, _) = run_cfg("{}", &[], &format!("settle\nwait 800\ndump-commands {}", cmds_b.display()), &[w], true, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(shape(&live), shape(&start));
    assert_eq!(std::fs::read_to_string(&cmds_a).unwrap(), std::fs::read_to_string(&cmds_b).unwrap());
    assert_eq!(std::fs::read_to_string(&cmds_a).unwrap(), std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/commands.txt")).unwrap());
    // off and on again, with everything idle: the same, and no thread of any feature, no child, no new socket
    let off_on: String = ids.iter().map(|i| format!("{}settle\n{}settle\n{}settle\n{}settle\n", disable(i), enable(i), disable(i), enable(i))).collect();
    let after = scratch.path().join("after.json");
    let ((code, err), cycled, _) = run_cfg("{}", &[], &format!("settle\nwait 800\n{off_on}wait 1500\n{}", dump_to(&after)), &[w], true, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert!(!err.contains("registered twice"), "{err}");
    assert_eq!(shape(&cycled), shape(&start));
    assert_eq!(children(&cycled), 0, "{}", cycled["process"]["children"]);
    assert_eq!(cycled["timers"], serde_json::json!([]), "a timer is armed");
    assert_eq!(cycled["agent"]["customize"]["routines"]["timers"], start["agent"]["customize"]["routines"]["timers"]);
    assert!(cycled["agent"]["customize"]["routines"]["armed"].is_null(), "{}", cycled["agent"]["customize"]["routines"]);
    assert_eq!(sockets(&cycled), sockets(&start));
    for gone in ["ferrum-routines", "ferrum-agent", "acp-", "collab", "ferrum-url-handl", "ferrum-remote-bo"] {
        assert!(!names(&cycled).contains(gone), "{gone} left behind: {}", names(&cycled));
    }
    // no thread by a name the window did not have at start-up
    let set = |st: &Value| -> std::collections::BTreeSet<String> { st["process"]["threadNames"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect() };
    let extra: Vec<_> = set(&cycled).difference(&set(&start)).cloned().collect();
    assert!(extra.is_empty(), "threads left behind: {extra:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn language_servers_off_stops_the_server_and_on_starts_it_again() {
    let dir = tempfile::tempdir().unwrap();
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let ws = root.join("ws");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(ws.join("src/main.rs"), "fn main() {}\n").unwrap();
    let (log, cfgf) = (root.join("fake.jsonl"), root.join("fake.json"));
    std::fs::write(&cfgf, serde_json::json!({"doc_dir": root.join("docs").to_string_lossy(), "log": log.to_string_lossy()}).to_string()).unwrap();
    std::fs::create_dir_all(root.join("docs")).unwrap();
    let settings = serde_json::json!({"ferrum.lsp.servers": {"rust": {"command": FAKE_LSP, "args": []}}}).to_string();
    let (a, b, c) = (root.join("a.json"), root.join("b.json"), root.join("c.json"));
    let script = format!(
        "settle\ncmd workbench.test.open {{\"path\": \"{}\"}}\nwait-for 15000 /process/children/0 == \"ferrum-fake-lsp\"\n{}{}wait-for 15000 /process/children == []\nwait 800\n{}{}wait-for 15000 /process/children/0 == \"ferrum-fake-lsp\"\nwait 500\n",
        ws.join("src/main.rs").display(),
        dump_to(&a),
        disable("languageServers"),
        dump_to(&b),
        enable("languageServers"),
    );
    let script = format!("{script}{}", dump_to(&c));
    let ((code, err), st, file) = run_cfg(&settings, &[], &script, &[ws.to_str().unwrap()], true, &[("FERRUM_FAKE_LSP", cfgf.to_str().unwrap())]);
    assert_eq!(code, Some(0), "{err}");
    let (a, b, c) = (read(&a), read(&b), read(&c));
    assert_eq!(children(&a), 1, "{}", a["process"]["children"]);
    assert!(names(&a).contains("lsp-supervisor"), "{}", names(&a));
    // off: the server and its supervisor are gone, the commands and the Problems tab too
    assert_eq!(children(&b), 0, "{}", b["process"]["children"]);
    assert!(!names(&b).contains("lsp-"), "{}", names(&b));
    assert_eq!(b["features"]["languageServers"]["commands"], 0);
    assert_eq!(b["features"]["languageServers"]["on"], false);
    assert!(!b["panelViews"].to_string().contains("workbench.panel.markers"), "{}", b["panelViews"]);
    // on again: the same server for the open file, the tab and the commands back
    assert_eq!(children(&c), 1, "{}", c["process"]["children"]);
    assert!(a["features"]["languageServers"]["commands"].as_u64().unwrap() > 0);
    assert_eq!(c["features"]["languageServers"]["commands"], a["features"]["languageServers"]["commands"]);
    assert_eq!(c["features"]["languageServers"]["registered"], a["features"]["languageServers"]["registered"]);
    assert!(c["panelViews"].to_string().contains("workbench.panel.markers"), "{}", c["panelViews"]);
    assert_eq!(file_says(&file, "languageServers"), Some(true));
    assert_eq!(st["features"]["languageServers"]["on"], true);
}

/// A local window with Remote off lists none of the commands that leave a remote window (they are core,
/// so that a connected window keeps them), and the Remote menu does nothing there; with Remote on the
/// menu command is listed.
#[test]
fn a_local_window_with_remote_off_lists_none_of_the_ways_out() {
    let scratch = tempfile::tempdir().unwrap();
    let ids = ["workbench.action.remote.showMenu", "workbench.action.remote.close", "ferrum.remote.reopenLocally", "remote-wsl.reopenInWindows", "remote-wsl.showLog"];
    let titles = ["Show Remote Menu", "Close Remote Connection", "Reopen Folder Locally", "Reopen Folder in Windows", "Show Log"];
    let mut script = String::new();
    for (i, t) in titles.iter().enumerate() {
        script += &format!("cmd workbench.action.showCommands\nsettle\ntype {t}\nsettle\ndump-state {}\nkey escape\n", scratch.path().join(format!("p{i}.json")).display());
    }
    script += "cmd workbench.action.remote.showMenu\nsettle";
    let run_with = |settings: &str| {
        let ((code, err), st) = run(settings, &[], &script, &[]);
        assert_eq!(code, Some(0), "{err}");
        let listed: Vec<Vec<String>> = (0..5).map(|i| {
            let v: Value = serde_json::from_str(&std::fs::read_to_string(scratch.path().join(format!("p{i}.json"))).unwrap()).unwrap();
            v["quickInput"]["ids"].as_array().unwrap().iter().filter_map(|x| x.as_str().map(str::to_string)).collect()
        }).collect();
        (listed, st)
    };
    let (listed, st) = run_with(&off("remote"));
    for (i, l) in listed.iter().enumerate() {
        assert!(!l.iter().any(|x| x == ids[i]), "{} listed with Remote off: {l:?}", ids[i]);
    }
    assert!(st["quickInput"].is_null(), "the menu does nothing in a local window: {}", st["quickInput"]);
    // control: with Remote on they are listed (the palette's own ids are the command ids)
    let (listed, _) = run_with("{}");
    assert!(listed[0].iter().any(|x| x == ids[0]), "{:?}", listed[0]);
}

/// A genuine first start whose configuration folder cannot be written (its parent is a file): the
/// first-run defaults cannot be saved, so the window must run with what the first-run page shows
/// (Collaboration off), not with the built-in default, and say so once.
#[cfg(target_os = "linux")]
#[test]
fn a_failed_first_start_write_leaves_the_window_with_the_defaults_the_page_shows() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    let install = root.join("install");
    for d in [&install, &root.join("home"), &root.join("state")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(root.join("blocker"), "a file, not a folder").unwrap();
    let state = root.join("state-dump.json");
    let script = root.join("script.txt");
    std::fs::write(&script, format!("settle\nwait 700\n{}", dump_to(&state))).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.arg("--no-render").arg("--size").arg("1440x900").arg("--script").arg(&script);
    cmd.env("FERRUM_CONFIG_DIR", root.join("blocker/cfg"))
        .env("FERRUM_STATE_DIR", root.join("state"))
        .env("FERRUM_COMPONENTS_DIR", root.join("components"))
        .env("FERRUM_INSTALL_DIR", &install)
        .env("HOME", root.join("home"))
        .env("FERRUM_ROUTINES_OS_LOG", root.join("os.log"))
        .env("XDG_CONFIG_HOME", root.join("xdg-config"))
        .env("FERRUM_LOG", "warn")
        .env_remove("FERRUM_TEST_COMPONENTS_MANIFEST");
    let out = common::output(&mut cmd);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let st = read(&state);
    assert_eq!(st["features"]["collaboration"]["on"], false, "the window matches the page: {}", st["features"]);
    assert_eq!(st["features"]["agents"]["on"], true);
    assert!(url_calls(&st).is_empty(), "no handler is registered: {:?}", url_calls(&st));
    let shown = st["notifications"].to_string();
    assert_eq!(shown.matches("Could not save the chosen features").count(), 1, "the warning is shown once: {shown}");
}


// ---- Vault: a stopped service forgets what it knew

/// A vault that was open when the feature went off and on again is locked again: the new service's
/// `Load` says so, and a command that needs an open vault asks for the passphrase (it never reads the
/// old snapshot's `Open`). Not on Windows, where the key store opens the vault silently.
#[cfg(not(windows))]
#[test]
fn a_service_started_again_does_not_trust_the_old_snapshot() {
    use vault_env as v;
    let e = v::env();
    v::seed(&e, &[v::catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-zq7canary"), ("secret_key", "sk-zq7canary")])]);
    let script = format!(
        "{}{}{}{}{}cmd vault.test.needOpen\nwait-for 5000 /quickInput/mode == \"secret\"\n{}key escape\nsettle\n{}",
        v::SHOWN,
        v::unlock(),
        v::dump(&e, "open.json"),
        disable("vault"),
        enable("vault"),
        v::dump(&e, "prompt.json"),
        v::dump(&e, "after.json"),
    );
    let (code, out) = v::run(&e, &script);
    assert_eq!(code, 0, "{out}");
    assert_eq!(v::state(&e, "open.json")["vault"]["file"]["state"], "open", "control: it was open");
    let p = v::state(&e, "prompt.json");
    assert_eq!(p["vault"]["unlock"]["asking"], "unlock", "{}", p["vault"]["unlock"]);
    assert_eq!(p["vault"]["unlock"]["testOk"], 0, "the action did not run on the old Open");
    assert_eq!(v::state(&e, "after.json")["vault"]["unlock"]["testAborted"], 1, "Escape aborted it");
}

// ---- the Vault switch

/// Vault off at start: no `vault.*` command in the registry or the dump, no service thread and no
/// connection however the entry point is reached, the Agent Customizations view has no section; the
/// rest of Agents is there.
#[cfg(target_os = "linux")]
#[test]
fn vault_off_has_no_commands_and_no_https() {
    let scratch = tempfile::tempdir().unwrap();
    let (before, after, cmds) = (scratch.path().join("before.json"), scratch.path().join("after.json"), scratch.path().join("commands.txt"));
    let script = format!(
        "settle\n{}try-cmd vault.refresh\ntry-cmd vault.unlock\ncmd workbench.view.agentCustomizations\nsettle\n{}{}settle\ndump-commands {}\n{}",
        dump_to(&before),
        entry("agents", r#", "entry": "vaultStart""#),
        "try-cmd vault.test.needOpen\n",
        cmds.display(),
        dump_to(&after),
    );
    let ((code, err), _, _) = run_cfg(&off("vault"), &[], &script, &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    let (b, a) = (read(&before), read(&after));
    assert_eq!(a["features"]["vault"]["on"], false);
    assert_eq!(a["features"]["vault"]["commands"], 0);
    assert_eq!(a["features"]["agents"]["on"], true);
    assert!(a["features"]["agents"]["commands"].as_u64().unwrap() > 0, "Agents is untouched");
    let listed = std::fs::read_to_string(&cmds).unwrap();
    assert!(!listed.lines().any(|l| l.starts_with("vault.")), "no vault command: {listed}");
    let toasts = a["toasts"].to_string();
    assert!(toasts.contains("command 'vault.refresh' not found"), "{toasts}");
    assert!(!names(&a).contains("vault-service"), "{}", names(&a));
    assert_eq!(a["vault"]["started"], false);
    assert!(a["featuresRefused"].to_string().contains("vault_service"), "the entry point refused: {}", a["featuresRefused"]);
    assert_eq!(sockets(&a), sockets(&b), "no socket was opened");
    assert_eq!(children(&a), children(&b));
}

/// Vault on (the default): its commands are registered, all of them tagged `vault`, and the rest of
/// Agents does not count them.
#[test]
fn vault_on_registers_its_commands() {
    let st = dump("{}");
    assert_eq!(st["features"]["vault"]["on"], true);
    let registered = st["features"]["vault"]["registered"].as_u64().unwrap();
    // The pinned count follows commands.txt: it includes vault.confirmSettings, the test-only
    // vault.test.* commands, the four vault.openApi.*, and the hidden vault.openRequest,
    // vault.restoreSettings and vault.setAgentMode.
    assert!(registered >= 49, "the 49 vault commands (and the test-only ones): {registered}");
    assert_eq!(st["features"]["vault"]["commands"], registered);
    let pinned = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/commands.txt")).unwrap();
    assert_eq!(pinned.lines().filter(|l| l.starts_with("vault.") && l.ends_with(" vault")).count(), 58); // 41 -> 42 -> 46 -> 47 -> 48 (vault.restoreSettings) -> 49 (vault.setAgentMode) -> 52 (vault.addKey, vault.changeKey, vault.removeKey) -> 54 (vault.test.propose; vault.test.proposalRow) -> 52 (both test-only commands removed, the row's buttons replace them) -> 54 (vault.requirePassphrase, vault.removeLeftoverKey) -> 57 (vault.stopRequiringPassphrase, vault.useKeyStoreVault, vault.recoverWithPassphrase) -> 58 (vault.lockWhenIdle)
    assert!(!pinned.lines().any(|l| l.starts_with("vault.") && !l.ends_with(" vault")), "every vault command is tagged vault");
}

/// Turning Vault off live: the commands go (the others stay), the service thread ends, the key says
/// false, and Vault on again brings the commands back; Agents is not touched either way.
#[cfg(target_os = "linux")]
#[test]
fn vault_off_and_on_live_changes_only_vault() {
    let scratch = tempfile::tempdir().unwrap();
    let (on, offp, again) = (scratch.path().join("on.json"), scratch.path().join("off.json"), scratch.path().join("again.json"));
    let script = format!(
        "settle\ncmd vault.refresh\nwait-for 10000 /vault/loaded == true\n{}{}settle\nwait-for 10000 /vault/stopping == 0\n{}{}settle\n{}",
        dump_to(&on),
        disable("vault"),
        dump_to(&offp),
        enable("vault"),
        dump_to(&again),
    );
    let ((code, err), _, file) = run_cfg("{}", &[], &script, &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    let (on, off_st, again) = (read(&on), read(&offp), read(&again));
    assert!(names(&on).contains("vault-service"), "control: {}", names(&on));
    assert_eq!(off_st["features"]["vault"]["on"], false);
    assert_eq!(off_st["features"]["vault"]["commands"], 0);
    assert!(off_st["features"]["vault"]["registered"].as_u64().unwrap() > 0, "registered but filtered");
    assert_eq!(off_st["features"]["agents"]["on"], true);
    assert_eq!(off_st["features"]["agents"]["commands"], on["features"]["agents"]["commands"], "Agents is untouched");
    assert!(!names(&off_st).contains("vault-service"), "{}", names(&off_st));
    assert_eq!(off_st["vault"]["started"], false);
    assert!(off_st["modal"].is_null(), "nothing was in use: no question");
    assert_eq!(again["features"]["vault"]["on"], true);
    assert_eq!(again["features"]["vault"]["commands"], on["features"]["vault"]["commands"]);
    assert_eq!(file_says(&file, "vault"), Some(true));
    assert!(!again["toasts"].to_string().contains("vault service stopped"), "{}", again["toasts"]);
}

#[cfg(not(windows))]
fn vault_seeded() -> vault_env::Env {
    use vault_env as v;
    let e = v::env();
    v::seed(&e, &[v::catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-zq7canary"), ("secret_key", "sk-zq7canary")])]);
    e
}

/// The script lines that leave a passphrase prompt open for an action that needs the vault.
#[cfg(not(windows))]
const PROMPT_OPEN: &str = "cmd vault.test.needOpen\nwait-for 5000 /quickInput/mode == \"secret\"\n";

/// Turning Vault off with an unlock prompt open asks first; Cancel changes nothing at all (the
/// prompt is still open, the setting is not written, the service runs).
#[cfg(not(windows))]
#[test]
fn cancel_keeps_the_vault_and_its_prompt() {
    use vault_env as v;
    let e = vault_seeded();
    let script = format!(
        "{}{PROMPT_OPEN}{}wait-for 5000 /modal != null\n{}{PRESS_CANCEL}{}",
        v::SHOWN,
        disable("vault"),
        v::dump(&e, "asked.json"),
        v::dump(&e, "after.json"),
    );
    let (code, out) = v::run(&e, &script);
    assert_eq!(code, 0, "{out}");
    let asked = v::state(&e, "asked.json");
    assert_eq!(asked["modal"]["message"], "Close what Vault has open and stop its work?", "{}", asked["modal"]);
    assert_eq!(asked["modal"]["buttons"], serde_json::json!(["Stop and turn off", "Cancel"]));
    assert!(asked["modal"]["detail"].as_str().unwrap().starts_with("Vault is being turned off."), "{}", asked["modal"]);
    assert_eq!(asked["features"]["vault"]["on"], true, "nothing changed before the answer");
    let st = v::state(&e, "after.json");
    assert_eq!(st["features"]["vault"]["on"], true);
    assert_eq!(st["quickInput"]["mode"], "secret", "the prompt is still open");
    assert_eq!(st["vault"]["unlock"]["asking"], "unlock");
    assert_eq!(st["vault"]["unlock"]["testAborted"], 0);
    assert!(names(&st).contains("vault-service"), "{}", names(&st));
    assert_ne!(file_says(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap(), "vault"), Some(false));
}

/// The same question, answered "Stop and turn off": the prompt closes through its cancel path (the
/// waiting action is aborted, nothing runs), the service ends, the key says false.
#[cfg(not(windows))]
#[test]
fn turning_vault_off_with_an_unlock_prompt_open_asks_then_closes_it() {
    use vault_env as v;
    let e = vault_seeded();
    let script = format!(
        "{}{PROMPT_OPEN}{}wait-for 5000 /modal != null\n{PRESS_PRIMARY}wait-state 10000 /features/vault/on false\nsettle\nwait-for 10000 /vault/stopping == 0\n{}",
        v::SHOWN,
        disable("vault"),
        v::dump(&e, "after.json"),
    );
    let (code, out) = v::run(&e, &script);
    assert_eq!(code, 0, "{out}");
    let st = v::state(&e, "after.json");
    assert!(st["quickInput"].is_null(), "the prompt is closed: {}", st["quickInput"]);
    assert!(st["modal"].is_null());
    assert_eq!(st["vault"]["unlock"]["testAborted"], 1, "the waiting action was aborted");
    assert!(!st["notifications"].to_string().contains("The vault is locked."), "closing the prompt says nothing: {}", st["notifications"]);
    assert_eq!(st["vault"]["unlock"]["testOk"], 0, "and never ran");
    assert_eq!(st["features"]["vault"]["commands"], 0);
    assert_eq!(st["features"]["agents"]["on"], true);
    assert!(!names(&st).contains("vault-service"), "{}", names(&st));
    assert_eq!(file_says(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap(), "vault"), Some(false));
    // the vault on disk is untouched: its keys are all still there
    assert_eq!(v::vault_ids(&e).len(), 2);
}

/// A change made by editing the settings file asks nothing, closes the prompt and says so in one
/// notice that names what was stopped.
#[cfg(not(windows))]
#[test]
fn a_settings_edit_turning_vault_off_closes_the_prompt_and_says_so() {
    use vault_env as v;
    let e = vault_seeded();
    let script = format!(
        "{}{PROMPT_OPEN}write-file {} {}\nwait-state 10000 /features/vault/on false\nsettle\nwait-for 10000 /vault/stopping == 0\n{}",
        v::SHOWN,
        e.cfg.join("settings.json").display(),
        r#"{"ferrum.features.vault": false}"#,
        v::dump(&e, "after.json"),
    );
    let (code, out) = v::run(&e, &script);
    assert_eq!(code, 0, "{out}");
    let st = v::state(&e, "after.json");
    assert!(st["modal"].is_null(), "nobody clicked: {}", st["modal"]);
    assert!(st["quickInput"].is_null());
    let said: Vec<String> = st["notifications"].as_array().unwrap().iter().filter_map(|n| n.as_str().map(str::to_string)).filter(|n| n.contains("Vault was turned off in the settings.")).collect();
    assert_eq!(said.len(), 1, "one notice: {}", st["notifications"]);
    assert!(said[0].contains("The open Vault prompt was closed."), "{}", said[0]);
    assert_eq!(st["vault"]["unlock"]["testAborted"], 1);
    assert!(!st["notifications"].to_string().contains("The vault is locked."), "{}", st["notifications"]);
    assert!(!names(&st).contains("vault-service"));
    assert!(!st.to_string().contains("zq7canary"), "no secret in the dump");
}

/// A confirmation dialog of Vault is closed with its cancel choice: nothing is forgotten.
#[cfg(not(windows))]
#[test]
fn a_vault_dialog_is_closed_through_its_cancel_choice() {
    use vault_env as v;
    let e = vault_seeded();
    let script = format!(
        "{}{}cmd vault.forgetAllKeys\nwait-for 5000 /modal != null\nwrite-file {} {}\nwait-state 10000 /features/vault/on false\nsettle\n{}",
        v::SHOWN,
        v::unlock(),
        e.cfg.join("settings.json").display(),
        r#"{"ferrum.features.vault": false}"#,
        v::dump(&e, "after.json"),
    );
    let (code, out) = v::run(&e, &script);
    assert_eq!(code, 0, "{out}");
    let st = v::state(&e, "after.json");
    assert!(st["modal"].is_null(), "the dialog is closed: {}", st["modal"]);
    assert_eq!(v::vault_ids(&e).len(), 2, "Cancel was its answer: no key was forgotten");
}

/// Vault off then on again shows the true current state: a passphrase vault that was open is
/// locked (the new service's `Load` says so; the old snapshot is gone).
#[cfg(not(windows))]
#[test]
fn vault_off_then_on_shows_the_current_state() {
    use vault_env as v;
    let e = vault_seeded();
    let script = format!(
        "{}{}{}{}{}{}{}cmd vault.refresh\nwait-for 15000 /vault/loaded == true\n{}",
        v::SHOWN,
        v::unlock(),
        v::dump(&e, "open.json"),
        disable("vault"),
        v::dump(&e, "off.json"),
        enable("vault"),
        v::dump(&e, "on.json"),
        v::dump(&e, "again.json"),
    );
    let (code, out) = v::run(&e, &script);
    assert_eq!(code, 0, "{out}");
    assert_eq!(v::state(&e, "open.json")["vault"]["file"]["state"], "open");
    let off_st = v::state(&e, "off.json");
    assert_eq!(off_st["vault"]["file"]["state"], Value::Null, "no snapshot while off");
    assert_eq!(off_st["vault"]["counts"]["instances"], 0);
    let again = v::state(&e, "again.json");
    assert_eq!(again["vault"]["file"]["state"], "locked", "{}", again["vault"]["file"]);
    assert_eq!(again["vault"]["counts"]["instances"], 1);
}

/// Vault does not need Agents: Agents off leaves Vault (commands, service) as it was, Agents on
/// again changes nothing of it; with Vault's own key false it stays off through both.
#[cfg(target_os = "linux")]
#[test]
fn agents_off_and_on_leave_vault_as_it_was() {
    let scratch = tempfile::tempdir().unwrap();
    let (on, offp, again) = (scratch.path().join("on.json"), scratch.path().join("off.json"), scratch.path().join("again.json"));
    let script = format!(
        "settle\ncmd vault.refresh\nwait-for 10000 /vault/loaded == true\n{}{}settle\nwait-for 10000 /vault/stopping == 0\n{}{}settle\n{}",
        dump_to(&on),
        disable("agents"),
        dump_to(&offp),
        enable("agents"),
        dump_to(&again),
    );
    let ((code, err), _, file) = run_cfg(r#"{"ferrum.features.vault": true}"#, &[], &script, &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    let (on, off_st, again) = (read(&on), read(&offp), read(&again));
    assert!(names(&on).contains("vault-service"));
    assert_eq!(off_st["features"]["agents"]["on"], false);
    assert_eq!(off_st["features"]["vault"]["on"], true, "Vault does not need Agents");
    assert_eq!(off_st["features"]["vault"]["commands"], on["features"]["vault"]["commands"]);
    assert!(names(&off_st).contains("vault-service"), "{}", names(&off_st));
    assert_eq!(again["features"]["agents"]["on"], true);
    assert_eq!(again["features"]["vault"]["on"], true);
    assert_eq!(again["features"]["vault"]["commands"], on["features"]["vault"]["commands"]);
    assert_eq!(file_says(&file, "vault"), Some(true), "the stored key was never changed: {file}");
    // its own switch off: Agents off and on again does not bring it back
    let script = format!("settle\n{}{}settle\n{}", disable("agents"), enable("agents"), dump_to(&again_path(scratch.path())));
    let ((code, err), _, file) = run_cfg(&off("vault"), &[], &script, &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    let st = read(&again_path(scratch.path()));
    assert_eq!(st["features"]["agents"]["on"], true);
    assert_eq!(st["features"]["vault"]["on"], false);
    assert_eq!(file_says(&file, "vault"), Some(false), "{file}");
}

fn again_path(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join("second.json")
}

/// With Agents off the switch commands work on Vault as they do with it on: turning Vault off
/// writes the key (nothing is running to ask about), and Vault on writes it back and is in effect
/// at once; neither starts anything.
#[test]
fn vault_switch_commands_work_while_agents_is_off() {
    let script = format!("settle\n{}settle", disable("vault"));
    let ((code, err), st, file) = run_cfg(r#"{"ferrum.features.agents": false}"#, &[], &script, &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(file_says(&file, "vault"), Some(false), "{file}");
    assert_eq!(st["features"]["vault"]["on"], false);
    assert!(st["modal"].is_null());
    let script = format!("settle\n{}settle", enable("vault"));
    let ((code, err), st, file) = run_cfg(r#"{"ferrum.features.agents": false, "ferrum.features.vault": false}"#, &[], &script, &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(file_says(&file, "vault"), Some(true), "{file}");
    assert_eq!(st["features"]["vault"]["on"], true, "in effect with Agents off");
    assert!(!st["notifications"].to_string().contains("needs Agents"), "{}", st["notifications"]);
}

/// A window with Agents on and Vault off shows no Vault view and no link to it in the Agent
/// Customizations view.
#[cfg(target_os = "linux")]
#[test]
fn the_customize_view_has_no_vault_rows_with_vault_off() {
    let scratch = tempfile::tempdir().unwrap();
    let out = scratch.path().join("v.json");
    let script = format!("settle\ncmd workbench.view.agentCustomizations\nsettle\n{}", dump_to(&out));
    let ((code, err), _, _) = run_cfg(&off("vault"), &[], &script, &[], false, &[]);
    assert_eq!(code, Some(0), "{err}");
    let st = read(&out);
    assert_eq!(st["vault"]["started"], false);
    assert_eq!(st["vault"]["tree"]["painted"], 0, "{}", st["vault"]["tree"]);
    assert_eq!(st["vault"]["tree"]["rows"], 0, "{}", st["vault"]["tree"]);
    assert!(!st["sidebarViews"].to_string().contains("workbench.view.vault"), "no view");
    assert_eq!(st["agent"]["customize"]["vaultLink"], false, "no link row: {}", st["agent"]["customize"]);
}

/// Turning Agents off while Vault has a prompt open asks nothing (Vault does not stop with
/// Agents): both stay on, the prompt and the service are kept.
#[cfg(not(windows))]
#[test]
fn agents_off_with_an_unlock_prompt_open_leaves_vault_and_its_prompt() {
    use vault_env as v;
    let e = vault_seeded();
    let script = format!("{}{PROMPT_OPEN}{}wait-state 10000 /features/agents/on false\nsettle\n{}", v::SHOWN, disable("agents"), v::dump(&e, "after.json"));
    let (code, out) = v::run(&e, &script);
    assert_eq!(code, 0, "{out}");
    let st = v::state(&e, "after.json");
    assert!(st["modal"].is_null(), "no question: {}", st["modal"]);
    assert_eq!((st["features"]["agents"]["on"].clone(), st["features"]["vault"]["on"].clone()), (Value::Bool(false), Value::Bool(true)));
    assert_eq!(st["quickInput"]["mode"], "secret", "the prompt is kept");
    assert_eq!(st["vault"]["unlock"]["testAborted"], 0);
    assert!(names(&st).contains("vault-service"));
}

/// Agents turned off by editing the settings file leaves Vault alone: no notice about it.
#[cfg(not(windows))]
#[test]
fn a_settings_edit_turning_agents_off_leaves_vault_alone() {
    use vault_env as v;
    let e = vault_seeded();
    let script = format!(
        "{}{PROMPT_OPEN}write-file {} {}\nwait-state 10000 /features/agents/on false\nsettle\n{}",
        v::SHOWN,
        e.cfg.join("settings.json").display(),
        r#"{"ferrum.features.agents": false}"#,
        v::dump(&e, "after.json"),
    );
    let (code, out) = v::run(&e, &script);
    assert_eq!(code, 0, "{out}");
    let st = v::state(&e, "after.json");
    assert_eq!(st["features"]["vault"]["on"], true);
    assert_eq!(st["quickInput"]["mode"], "secret");
    let all = st["notifications"].to_string();
    assert!(!all.contains("Vault"), "{all}");
}

/// A live switch-off leaves no Vault rows (and no view).
#[cfg(not(windows))]
#[test]
fn a_live_switch_off_leaves_no_vault_rows() {
    use vault_env as v;
    let e = vault_seeded();
    let script = format!(
        "{}wait-for 15000 /vault/tree/rows > 0\nsettle\n{}{}settle\nwait-for 10000 /vault/stopping == 0\n{}",
        v::SHOWN,
        v::dump(&e, "before.json"),
        disable("vault"),
        v::dump(&e, "after.json"),
    );
    let (code, out) = v::run(&e, &script);
    assert_eq!(code, 0, "{out}");
    assert!(v::state(&e, "before.json")["vault"]["tree"]["rows"].as_u64().unwrap() > 0, "control: the view had rows");
    let st = v::state(&e, "after.json");
    assert_eq!(st["vault"]["tree"]["rows"], 0, "{}", st["vault"]["tree"]);
    assert_eq!(st["vault"]["tree"]["painted"], 0);
    assert_eq!(st["vault"]["started"], false);
}

// ---- the startup promise with every feature on

/// Every switch is on (the defaults), a folder is open and the window sits for two seconds, in the
/// default build, which bundles the font and the grammars (nothing is missing here): no socket is
/// open, the fake release gets no request, and no component thread exists. The names are the ones
/// the code gives its threads. A missing component is proved in `components_font.rs` and
/// `components_grammars.rs`, whose builds leave it out.
#[cfg(target_os = "linux")]
#[test]
fn no_socket_at_startup() {
    const { assert!(ferrum::features::VAULT_SWITCH_BUILT, "five switches are proved, not four") };
    use ferrum_components::fake_release::FakeRelease;
    use ferrum_components::hash::{Sha256, to_hex};
    let (file, path) = ("SymbolsNerdFontMono-Regular.ttf", "/v0.1.0/SymbolsNerdFontMono-Regular.ttf");
    let data = b"x".repeat(1000);
    let mut h = Sha256::new();
    h.update(&data);
    let server = FakeRelease::start(vec![(path.to_string(), data.clone())]).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let ws = ferrum_platform::paths::canonicalize(dir.path()).unwrap();
    std::fs::write(ws.join("a.txt"), "hello\n").unwrap();
    let mdir = tempfile::tempdir().unwrap();
    let manifest = mdir.path().join("components.tsv");
    std::fs::write(&manifest, format!("symbols-font\t{file}\t{}\t{}\n", data.len(), to_hex(&h.finish()))).unwrap();
    let settings = format!("{{\"ferrum.components.source\": \"{}\"}}", server.origin());
    let w = ws.to_str().unwrap();
    let ((code, err), st) = run_x(&settings, &[], "settle\nwait 2000", &[w], true, &[("FERRUM_TEST_COMPONENTS_MANIFEST", manifest.to_str().unwrap())]);
    assert_eq!(code, Some(0), "{err}");
    for id in ["agents", "collaboration", "vault", "remote", "languageServers"] {
        assert_eq!(st["features"][id]["on"], Value::Bool(true), "{id}");
    }
    assert_eq!(st["components"]["manifest"], serde_json::json!(["symbols-font"]), "the component list reached the app");
    assert_eq!(sockets(&st), 0, "a socket is open at startup");
    let names = names(&st);
    for t in ["ferrum-download", "ferrum-components-scan", "ferrum-grammar-load", "ferrum-components-install", "ferrum-components-remove", "ferrum-components-font"] {
        assert!(!names.contains(t), "{t} runs at startup: {names}");
    }
    assert_eq!(server.hits(path), 0, "the release was asked for something at startup");
}

// ---- the switch's id and setting key stay, the words change

#[test]
fn the_feature_is_named_terminal_in_chat() {
    use ferrum::features::Feature;
    let t = Feature::TerminalAgents;
    assert_eq!((t.id(), t.setting(), t.context_key()), ("terminalAgents", "ferrum.features.terminalAgents", "ferrum.feature.terminalAgents"));
    assert_eq!(t.title(), "Terminal in chat");
    assert_eq!(t.off_text(), "Terminal in chat is turned off. Turn it on in the Extensions view, Built-in section.");
    assert_eq!(ferrum::features::TERMINAL_AGENTS_NEED_AGENTS, "Terminal in chat needs Agents. Turn on Agents first.");
}
