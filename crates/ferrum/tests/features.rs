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
fn run(settings: &str, files: &[(&str, &str)], body: &str, args: &[&str]) -> ((Option<i32>, String), Value) {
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
    for a in args.iter().map(std::path::Path::new).filter(|a| a.is_dir()) {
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
        // The flag is refused, no window starts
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
    // With Collaboration off the flag is refused with exit code 2 (the window never starts)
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
    // interim rule
    assert_eq!(st.pointer("/toasts/0/buttons").cloned().unwrap_or(Value::Null), serde_json::json!(["Cancel"]), "{}", st["toasts"]);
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
    assert_eq!(st.pointer("/toasts/0/buttons").cloned().unwrap_or(Value::Null), serde_json::json!(["Cancel"]), "{}", st["toasts"]);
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
    // What the first run itself writes (the window layout) does not turn the next start into an
    // ordinary one: only a settings file or a state store file does.
    assert!(cfg.join("ui-state.json").exists(), "the first run wrote its layout");
    let (_, st) = run_on(&root, &cfg, "settle");
    assert_eq!(st["firstStart"], true, "the layout file is not a settings or state file");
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
