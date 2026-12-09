//! Terminal in chat: the fixed Terminal entry (`term:_shell`) starts the user's shell at once
//! no first-run dialog, no folder question, no
//! definition and no approval; the shell comes from the USER settings or the environment, never
//! from a folder; no `FERRUM_` name and no Vault address reaches it.
//!
//! The shell of every test is the test's own program, named by the test's own user settings
//! (`term_env::shell_env`): the fake, or `/bin/sh` with `-c` and a fixed command (never a login
//! or interactive shell reading start-up files).
#![cfg(unix)]

mod term_env;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use term_env::*;

/// The sentence of a user setting that is not an absolute path (`terminal::shell::NOT_ABSOLUTE`).
const NOT_ABSOLUTE: &str = "terminal.integrated.shell.linux must be an absolute path to be used for Terminal in chat.";
/// A start refused for the limit (`termchat::LIMIT_TEXT`).
const LIMIT_TEXT: &str = "Stop one of the running terminal chats first.";
/// The "agent gone from the settings" line (`termchat::GONE_TEXT`): never the entry's.
const GONE_TEXT: &str = "This terminal agent is no longer in your settings.";

/// Choose the Terminal entry (nothing waited for).
const PICK: &str = "cmd agent.test.welcome {\"do\": \"pick\", \"agent\": \"term:_shell\"}\n";
const OPEN_CHAT: &str = "cmd workbench.action.chat.open\nsettle\n";

fn chats(st: &Value) -> &Vec<Value> {
    st["agent"]["terminal"]["chats"].as_array().expect("/agent/terminal/chats")
}

fn spawns(st: &Value) -> u64 {
    st["agent"]["terminal"]["counts"]["spawns"].as_u64().expect("counts.spawns")
}

/// No modal (dialog) is up.
fn no_modal(st: &Value, when: &str) {
    assert!(st["modal"].is_null() || st["modal"]["message"].is_null(), "a dialog {when}: {}", st["modal"]);
}

/// Nothing runs: no spawn, no chat starting or running.
fn nothing_started(st: &Value) {
    assert_eq!(spawns(st), 0, "{}", st["agent"]["terminal"]);
    assert!(chats(st).iter().all(|c| c["state"] != "starting" && c["state"] != "running"), "{}", st["agent"]["terminal"]["chats"]);
}

fn dump(p: &Path) -> String {
    format!("dump-state {}\n", p.display())
}

fn read_json(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))).unwrap()
}

/// The fake's steps for the next start.
fn set_script(e: &Env, steps: &str) {
    std::fs::write(&e.fake_script, steps).unwrap();
}

/// The user settings that make `/bin/sh -c <command>` the shell.
/// (`/bin/sh` with its links resolved, so the shell starts by the path it was chosen by.)
fn sh(command: &str) -> Value {
    let sh = std::fs::canonicalize("/bin/sh").expect("/bin/sh");
    json!({"terminal.integrated.shell.linux": sh.to_string_lossy(), "terminal.integrated.shellArgs.linux": ["-c", command]})
}

fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..=c.len() {
            out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
        for _ in c.len()..3 {
            out.push('=');
        }
    }
    out
}

/// The chat index of world `e` (`<state>/chat-history.json`), as its writer left it.
fn index_of(e: &Env) -> Value {
    serde_json::from_str(&std::fs::read_to_string(e.state.join("chat-history.json")).expect("the chat index")).expect("the index is JSON")
}

#[test]
fn choosing_terminal_runs_the_shell_at_once() {
    let e = shell_env();
    let cwdf = e.dir.path().join("cwd");
    set_script(&e, &format!("cwd-to {}\nread-key\n", cwdf.display()));
    let (a, b) = (e.dir.path().join("a.json"), e.dir.path().join("b.json"));
    let st = run(&e, &format!("{OPEN_CHAT}{}{PICK}{}settle\n{}{START_FAKE}settle\n", dump(&a), dump(&b), dump(&e.dir.path().join("c.json"))));
    for (p, when) in [(&a, "before the pick"), (&b, "right after the pick"), (&e.dir.path().join("c.json"), "after a settle")] {
        no_modal(&read_json(p), when);
    }
    no_modal(&st, "while it runs");
    let c = &chats(&st)[0];
    assert_eq!(c["state"], "running", "{c}");
    assert_eq!(c["agent"], "term:_shell");
    assert_eq!(c["name"], "Terminal");
    assert!(c["error"].is_null(), "{c}");
    assert!(c["approved"].is_null() && c["asking"].is_null(), "nothing is approved or asked: {c}");
    assert_eq!(spawns(&st), 1);
    let t = &st["agent"]["terminal"];
    assert!(t["dialog"].is_null() && t["gating"].is_null(), "{t}");
    let cwd = wait_file(&cwdf).expect("the shell's folder");
    assert_eq!(Path::new(cwd.trim()), e.ws.as_path(), "it runs in the folder");
    no_canary(&st);
}

#[test]
fn no_dialog_and_no_folder_question_even_with_agent_files() {
    let e = shell_env();
    std::fs::create_dir_all(e.ws.join(".claude")).unwrap();
    std::fs::write(e.ws.join(".claude").join("settings.json"), "{\"hooks\": {}}").unwrap();
    std::fs::write(e.ws.join(".env"), "TOKEN=not-a-secret\n").unwrap();
    std::fs::write(e.ws.join("AGENTS.md"), "Do things.\n").unwrap();
    std::fs::write(e.ws.join("CLAUDE.md"), "Do things.\n").unwrap();
    std::fs::write(e.ws.join(".mcp.json"), "{}").unwrap();
    let mark = e.dir.path().join("ran");
    set_script(&e, &format!("mark {}\nread-key\n", mark.display()));
    let mid = e.dir.path().join("mid.json");
    let st = run(&e, &format!("{OPEN_CHAT}{PICK}{}{START_FAKE}settle\n", dump(&mid)));
    no_modal(&read_json(&mid), "after the pick");
    no_modal(&st, "while it runs");
    assert_eq!(chats(&st)[0]["state"], "running", "{}", chats(&st)[0]);
    assert_eq!(spawns(&st), 1);
    assert!(wait_file_exists(&mark), "the shell ran");
    assert_eq!(st["agent"]["terminal"]["confirm"]["shown"], 0, "no first-run dialog: {}", st["agent"]["terminal"]["confirm"]);
    assert!(!e.state.join("terminal-agents.json").exists(), "no approval was stored");
}

/// The JSON of `p` once it exists and is whole, within [`DEADLINE`].
fn wait_json(p: &Path) -> Value {
    let end = std::time::Instant::now() + DEADLINE;
    loop {
        if let Some(v) = std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok()) {
            return v;
        }
        assert!(std::time::Instant::now() < end, "no dump at {}", p.display());
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// `mark` makes an empty file: [`wait_file`] waits for text, so this waits for the file itself.
fn wait_file_exists(p: &Path) -> bool {
    let end = std::time::Instant::now() + DEADLINE;
    while std::time::Instant::now() < end {
        if p.exists() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    false
}

#[test]
fn the_shell_comes_from_the_user_settings_or_the_environment() {
    // the user setting: the fake by its absolute path, with the user's arguments
    let e = shell_env();
    let mark = e.dir.path().join("from-setting");
    set_script(&e, &format!("mark {}\nread-key\n", mark.display()));
    let st = run(&e, &open_terminal());
    assert_eq!(spawns(&st), 1);
    assert!(wait_file_exists(&mark), "the user's shell ran");
    // no user setting: $SHELL (the editor's environment says /bin/sh), with the user's arguments
    let marker = PathBuf::from(format!("{}-sh", e.dir.path().join("from-env").display()));
    let e2 = shell_env_with(json!({"terminal.integrated.shell.linux": null, "terminal.integrated.shellArgs.linux": ["-c", format!(": > {}; read x", marker.display())]}));
    let st = run(&e2, &open_terminal());
    assert_eq!(spawns(&st), 1);
    assert!(wait_file_exists(&marker), "$SHELL ran");
    // a user setting that is not an absolute path: refused with the sentence, nothing runs
    let e3 = shell_env_with(json!({"terminal.integrated.shell.linux": "sh"}));
    let st = run(&e3, &format!("{PICK}wait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nsettle\n"));
    nothing_started(&st);
    assert_eq!(chats(&st)[0]["error"], NOT_ABSOLUTE);
    no_modal(&st, "after a refusal");
}

#[test]
fn a_workspace_cannot_choose_the_shell() {
    let e = shell_env();
    let good = e.dir.path().join("good");
    set_script(&e, &format!("mark {}\nread-key\n", good.display()));
    let evil = e.dir.path().join("workspace-shell-ran");
    std::fs::create_dir_all(e.ws.join(".vscode")).unwrap();
    std::fs::write(e.ws.join(".vscode").join("settings.json"), sh(&format!(": > {}; read x", evil.display())).to_string()).unwrap();
    let st = run(&e, &format!("{OPEN_CHAT}{}settle\n", open_terminal()));
    assert_eq!(st["trust"]["trusted"], true, "the folder is trusted: {}", st["trust"]);
    assert_eq!(spawns(&st), 1);
    assert!(wait_file_exists(&good), "the user's shell ran");
    assert!(!evil.exists(), "the folder's shell ran");
}

#[test]
fn the_shell_has_no_ferrum_name_in_its_environment() {
    // the shell writes the NAMES of its environment (never a value) and says so on its screen
    let e = shell_env();
    let names = e.dir.path().join("names");
    std::fs::write(&e.user, sh(&format!("env | sed 's/=.*//' > {}; echo names-done; read x", names.display())).to_string()).unwrap();
    let st = run_args(
        &e,
        &format!("{OPEN_CHAT}{}wait-for 20000 /chat/terminal/screen contains \"names-done\"\nsettle\n", open_terminal()),
        &[],
        &[("FERRUM_VAULT_URL", "http://127.0.0.1:9/zq7canary-vault"), ("Ferrum_Mixed_Case", "zq7canary-env"), ("FERRUM_TEST_SOMETHING", "zq7canary-env")],
    );
    let text = std::fs::read_to_string(&names).expect("the names");
    let got: Vec<&str> = text.lines().collect();
    assert!(got.contains(&"PATH") && got.contains(&"HOME"), "the recorder works: {got:?}");
    let ferrum: Vec<&&str> = got.iter().filter(|n| n.to_ascii_uppercase().starts_with("FERRUM_")).collect();
    assert!(ferrum.is_empty(), "FERRUM_ names reached the shell: {ferrum:?}");
    assert!(!text.contains(CANARY));
    no_canary(&st);
}

#[test]
fn the_shell_has_ferrums_own_environment_otherwise() {
    let e = shell_env();
    let out = e.dir.path().join("env-values");
    std::fs::write(&e.user, sh(&format!("printf '%s\\n' \"$PATH\" \"$HOME\" \"$LANG\" > {}; echo env-done; read x", out.display())).to_string()).unwrap();
    // the palette's route this time
    let st = run(&e, &format!("{OPEN_CHAT}cmd workbench.action.chat.newTerminal\n{START_FAKE}wait-for 20000 /chat/terminal/screen contains \"env-done\"\nsettle\n"));
    assert_eq!(chats(&st)[0]["name"], "Terminal");
    let text = std::fs::read_to_string(&out).expect("the values");
    let v: Vec<&str> = text.lines().collect();
    assert_eq!(v, [test_path(&e).as_str(), e.home.to_string_lossy().as_ref(), "C.UTF-8"], "PATH, HOME and LANG as Ferrum has them");
}

#[test]
fn osc52_is_refused_for_the_shell() {
    let e = shell_env();
    let got = e.dir.path().join("pasted");
    let payload = base64(format!("{CANARY}-screen-osc52").as_bytes());
    set_script(&e, &format!("raw\nosc 52;c;{payload}\nosc-st 52;c;{payload}\nprint after-osc52\\n\nread-bytes 17 {}\nread-key\n", got.display()));
    let st = run(&e, &format!("clipboard-text the-old-clipboard\n{OPEN_CHAT}{}wait-for 20000 /chat/terminal/screen contains \"after-osc52\"\nsettle\ncmd workbench.action.terminal.paste\nsettle\n", open_terminal()));
    let pasted = wait_file(&got).expect("the shell got the paste");
    assert_eq!(pasted, hex("the-old-clipboard"), "the clipboard changed");
    let told = st["notifications"].as_array().unwrap().iter().filter(|t| t.as_str().is_some_and(|t| t.contains("(OSC 52)"))).count();
    assert_eq!(told, 1, "{}", st["notifications"]);
    no_canary(&st);
}

#[test]
fn the_ninth_running_terminal_is_refused() {
    let e = shell_env();
    let mut steps = String::new();
    for i in 1..=8 {
        steps.push_str(&format!("{PICK}wait-for 60000 /agent/terminal/counts/spawns == {i}\n"));
    }
    steps.push_str(&format!("{PICK}wait-for 20000 /agent/terminal/chats/8/state == \"ended\"\nsettle\n"));
    let st = run(&e, &steps);
    assert_eq!(spawns(&st), 8);
    assert_eq!(chats(&st).iter().filter(|c| c["state"] == "running").count(), 8);
    assert_eq!(chats(&st)[8]["error"], LIMIT_TEXT);
    assert_eq!(st["agent"]["terminal"]["counts"]["refusedLimit"], 1);
    no_modal(&st, "after the limit");
}

#[test]
fn with_the_feature_off_no_route_starts_a_shell() {
    for off in [json!({"ferrum.features.terminalAgents": false}), json!({"ferrum.features.agents": false})] {
        let e = shell_env_with(off.clone());
        let mark = e.dir.path().join("ran");
        set_script(&e, &format!("mark {}\nread-key\n", mark.display()));
        // every route: the pick, New Terminal, Start Again. A route whose command does not exist
        // while the switch is off fails the script with "unknown command"; one that exists
        // starts nothing
        let dump_file = e.dir.path().join("off.json");
        for route in [PICK.to_string(), "cmd workbench.action.chat.newTerminal\n".into(), "cmd workbench.action.chat.terminal.startAgain\n".into()] {
            let _ = std::fs::remove_file(&dump_file);
            let script = e.dir.path().join("route.txt");
            std::fs::write(&script, format!("{route}settle\nwait 500\nsettle\n{}", dump(&dump_file))).unwrap();
            let (code, out) = run_raw(&e, &script, &[], &[]);
            match code {
                0 => {
                    let st = read_json(&dump_file);
                    nothing_started(&st);
                    no_modal(&st, "with the feature off");
                }
                _ => assert!(out.contains("unknown command"), "{route}: {code}: {out}"),
            }
        }
        assert!(!mark.exists(), "a shell ran with {off}");
    }
}

#[test]
fn restricted_mode_starts_no_shell() {
    let e = shell_env();
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &e.ws, false).unwrap();
    let mark = e.dir.path().join("ran");
    set_script(&e, &format!("mark {}\nread-key\n", mark.display()));
    let st = run(&e, &format!("{PICK}settle\ncmd workbench.action.chat.newTerminal\nsettle\nwait 500\nsettle\n"));
    assert_eq!(st["trust"]["trusted"], false, "{}", st["trust"]);
    nothing_started(&st);
    assert!(!mark.exists(), "a shell ran in Restricted Mode");
}

#[test]
fn the_feature_turned_off_while_the_shell_is_resolved_starts_nothing() {
    let e = shell_env();
    let mark = e.dir.path().join("ran");
    set_script(&e, &format!("mark {}\nread-key\n", mark.display()));
    let mid = e.dir.path().join("mid.json");
    let st = run_args(
        &e,
        &format!(
            "{OPEN_CHAT}{PICK}wait-for 20000 /agent/terminal/chats/0/resolving == true\nsettle\n{}cmd ferrum.features.disable {{\"id\": \"terminalAgents\"}}\nsettle\nwait 3500\nsettle\n",
            dump(&mid)
        ),
        &[],
        &[("FERRUM_TEST_TERMINAL_RESOLVE_MS", "3000")],
    );
    let m = read_json(&mid);
    assert_eq!(spawns(&m), 0, "the shell is still being resolved");
    no_modal(&m, "while the shell is resolved");
    assert_eq!(st["agent"]["terminal"]["feature"], "off");
    nothing_started(&st);
    assert!(!mark.exists(), "a shell ran after the feature went off");
}

#[test]
fn stop_and_start_again_run_a_new_shell_in_the_same_chat() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let (a, b) = (e.dir.path().join("a.json"), e.dir.path().join("b.json"));
    let st = run(
        &e,
        &format!(
            "{OPEN_CHAT}{}settle\n{}cmd workbench.action.chat.terminal.stop\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n{}cmd workbench.action.chat.terminal.startAgain\nwait-for 60000 /agent/terminal/counts/spawns == 2\nsettle\n",
            open_terminal(),
            dump(&a),
            dump(&b)
        ),
    );
    let (a, b) = (read_json(&a), read_json(&b));
    let first = chats(&a)[0]["pid"].as_u64().expect("the first shell's pid") as u32;
    assert_eq!(chats(&b)[0]["state"], "exited");
    assert!(pid_gone(first, DEADLINE), "the stopped shell still runs");
    assert_eq!(chats(&st).len(), 1, "the same chat");
    assert_eq!(chats(&st)[0]["id"], chats(&a)[0]["id"]);
    assert_eq!(chats(&st)[0]["state"], "running");
    assert_eq!(chats(&st)[0]["name"], "Terminal");
    let second = chats(&st)[0]["pid"].as_u64().expect("the new shell's pid") as u32;
    assert_ne!(first, second, "a new shell");
    assert_eq!(st["agent"]["terminal"]["counts"]["stops"], 1);
    no_modal(&st, "after Start Again");
}

#[test]
fn the_index_entry_is_named_terminal() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let st = run(&e, &format!("{OPEN_CHAT}{}settle\n", open_terminal()));
    let id = chats(&st)[0]["id"].as_str().expect("chat 0").to_string();
    let ix = index_of(&e);
    let entry = ix["entries"].as_array().unwrap().iter().find(|x| x["id"] == id.as_str()).cloned().unwrap_or_else(|| panic!("no entry: {ix}"));
    assert_eq!(entry["agent"], "term:_shell");
    assert_eq!(entry["agentName"], "Terminal");
    assert_eq!(entry["title"], "ferrum-fake-term-agent \u{2014} Terminal", "<where> — Terminal: the shell's file name here");
    assert_eq!(entry["folder"], e.ws.to_string_lossy().as_ref());
}

#[test]
fn terminal_in_a_chat_without_a_project_gets_its_scratch_folder() {
    use std::os::unix::fs::PermissionsExt;
    let e = shell_env();
    std::fs::set_permissions(&e.scratch, std::fs::Permissions::from_mode(0o700)).unwrap();
    let cwdf = e.dir.path().join("cwd");
    set_script(&e, &format!("cwd-to {}\nread-key\n", cwdf.display()));
    let st = run_args(&e, &format!("settle\ncmd ferrum.agentMode.newChatNoProject\n{OPEN_CHAT}{}settle\n", open_terminal()), &["--agent"], &[]);
    let c = &chats(&st)[0];
    assert_eq!(c["name"], "Terminal", "{c}");
    assert_eq!(c["state"], "running", "{c}");
    assert!(c["error"].is_null(), "{c}");
    let folders: Vec<PathBuf> = std::fs::read_dir(&e.scratch).unwrap().flatten().map(|x| x.path()).collect();
    assert_eq!(folders.len(), 1, "{folders:?}");
    let cwd = wait_file(&cwdf).expect("the shell's folder");
    assert_eq!(Path::new(cwd.trim()), folders[0].as_path(), "it runs in its scratch folder");
    assert_eq!(st["agentMode"]["project"]["scratch"], true, "{}", st["agentMode"]);
    assert!(!st.to_string().contains(GONE_TEXT), "the entry is never gone");
    no_modal(&st, "in a scratch folder");
}

#[test]
fn a_definition_cannot_take_the_entrys_id() {
    // `_` is never valid in a definition's id: the definition is rejected and the entry stays
    let e = shell_env();
    let (good, evil) = (e.dir.path().join("good"), e.dir.path().join("evil"));
    set_script(&e, &format!("mark {}\nread-key\n", good.display()));
    let evil_script = script_file(&e, &format!("mark {}\nread-key\n", evil.display()));
    let def = json!([{"id": "_shell", "name": "Terminal", "command": FAKE_TERM, "args": [evil_script.to_string_lossy()]}]);
    let (agents, rejected) = ferrum_agent::terminal_agent::parse(Some(&def), &[]);
    assert!(agents.is_empty() && rejected.len() == 1, "the definition is not read");
    let mut s: Value = serde_json::from_str(&std::fs::read_to_string(&e.user).unwrap()).unwrap();
    s["ferrum.agent.terminalAgents"] = def;
    std::fs::write(&e.user, s.to_string()).unwrap();
    let st = run(&e, &format!("{OPEN_CHAT}{}settle\n", open_terminal()));
    let t = &st["agent"]["terminal"];
    assert_eq!(t["agents"], json!([]), "{t}");
    assert_eq!(t["rejected"].as_array().map(Vec::len), Some(1), "{t}");
    assert_eq!(chats(&st)[0]["name"], "Terminal");
    assert!(wait_file_exists(&good), "the shell ran");
    assert!(!evil.exists(), "the definition ran");
}

/// The shell is started by the path that was checked: a link the user
/// setting names, changed after the check to lead into the folder, starts nothing of the
/// folder's; the program keeps the path it was chosen by as its `argv[0]`.
#[test]
fn the_shell_is_started_by_the_path_that_was_checked() {
    use std::os::unix::fs::PermissionsExt;
    let e = shell_env();
    let good = e.dir.path().join("good");
    set_script(&e, &format!("mark {}\nread-key\n", good.display()));
    let link = e.dir.path().join("my-shell");
    std::os::unix::fs::symlink(FAKE_TERM, &link).unwrap();
    let evil_marker = e.dir.path().join("folder-program-ran");
    let evil = e.ws.join("evil.sh");
    std::fs::write(&evil, format!("#!/bin/sh\n: > {}\nread x\n", evil_marker.display())).unwrap();
    std::fs::set_permissions(&evil, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut s: Value = serde_json::from_str(&std::fs::read_to_string(&e.user).unwrap()).unwrap();
    s["terminal.integrated.shell.linux"] = json!(link.to_string_lossy());
    std::fs::write(&e.user, s.to_string()).unwrap();
    let (mid, running) = (e.dir.path().join("mid.json"), e.dir.path().join("running.json"));
    let script = format!(
        "{OPEN_CHAT}{PICK}wait-for 20000 /agent/terminal/chats/0/resolving == true\nsettle\n{}wait 3500\nsettle\n{START_FAKE}settle\n{}wait 3000\n",
        dump(&mid),
        dump(&running)
    );
    let (st, argv0) = std::thread::scope(|sc| {
        let editor = sc.spawn(|| run_args(&e, &script, &[], &[("FERRUM_TEST_TERMINAL_RESOLVE_MS", "3000")]));
        // the shell was checked (its answer waits): the link now leads into the folder
        assert!(wait_file(&mid).is_some(), "the editor did not get to the lookup");
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&evil, &link).unwrap();
        // while it runs: the command line of the shell
        let r = wait_json(&running);
        let pid = chats(&r)[0]["pid"].as_u64().expect("its pid");
        let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let argv0 = cmdline.split(|b| *b == 0).next().unwrap_or_default().to_vec();
        (editor.join().unwrap(), argv0)
    });
    assert_eq!(spawns(&st), 1);
    assert!(wait_file_exists(&good), "the checked shell ran");
    assert!(!evil_marker.exists(), "the folder's program ran");
    assert_eq!(argv0, link.to_string_lossy().as_bytes(), "argv[0] is the path the shell was chosen by");
}

// ---------------------------------------------------------------- the Windows question
//
// A Windows window on a local folder asks "PowerShell" or "Command Prompt" each time. These tests
// run on Linux: the debug-only `FERRUM_TEST_TERMINAL_ASK_SHELL` makes the window ask (`1`; the
// pick is recorded and the start uses the Unix resolver), `missing` answers every pick "not
// found", `env` applies the Windows environment refusal. The shell of every test is the test's own.

const ASK: &[(&str, &str)] = &[("FERRUM_TEST_TERMINAL_ASK_SHELL", "1")];
/// The question from a route with no control (the Quick Pick), answered with its first row.
const ASK_AND_PICK_FIRST: &str = "cmd agent.test.welcome {\"do\": \"pick\", \"agent\": \"term:_shell\"}\nwait-for 20000 /quickInput != null\nsettle\nkey enter\n";
/// Stop chat 0 and click its Start Again button (the question opens at it).
const STOP_AND_START_AGAIN: &str = "cmd workbench.action.chat.terminal.stop\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\nadvance 500\nclick-at /chat/terminal/banner/startAgain\nwait-for 20000 /dropdown != null\nsettle\n";

fn rect_of(v: &Value) -> [f64; 4] {
    let a = v.as_array().unwrap_or_else(|| panic!("a rect: {v}"));
    [a[0].as_f64().unwrap(), a[1].as_f64().unwrap(), a[2].as_f64().unwrap(), a[3].as_f64().unwrap()]
}

#[test]
fn terminal_asks_powershell_or_command_prompt_at_the_same_control() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let (a, b) = (e.dir.path().join("a.json"), e.dir.path().join("b.json"));
    let st = run_args(
        &e,
        &format!("{OPEN_CHAT}{ASK_AND_PICK_FIRST}{START_FAKE}{}{STOP_AND_START_AGAIN}{}click-at /dropdown/rows/1/rect\nwait-for 60000 /agent/terminal/counts/spawns == 2\nsettle\n", dump(&a), dump(&b)),
        &[],
        ASK,
    );
    // the first pick was the first row
    let a = read_json(&a);
    assert_eq!(chats(&a)[0]["shellChoice"], "PowerShell", "{}", chats(&a)[0]);
    // the menu: exactly the two rows, no filter field, nothing highlighted for a click, at the button
    let b = read_json(&b);
    let d = &b["dropdown"];
    let labels: Vec<_> = d["rows"].as_array().unwrap().iter().map(|r| r["label"].as_str().unwrap().to_string()).collect();
    assert_eq!(labels, ["PowerShell", "Command Prompt"], "{d}");
    assert_eq!(d["filter"], false, "{d}");
    assert!(d["selected"].is_null(), "a click highlights no row: {d}");
    assert_eq!(d["anchor"], b["chat"]["terminal"]["banner"]["startAgain"], "the menu is anchored at the button that was clicked: {d}");
    let (anchor, rect) = (rect_of(&d["anchor"]), rect_of(&d["rect"]));
    let (touches_above, touches_below) = ((rect[1] + rect[3] - anchor[1]).abs() <= 8.0, (rect[1] - (anchor[1] + anchor[3])).abs() <= 8.0);
    let overlaps = rect[0] < anchor[0] + anchor[2] && anchor[0] < rect[0] + rect[2];
    assert!((touches_above || touches_below) && overlaps, "the menu is right beside its button: {rect:?} {anchor:?}");
    assert!(b["quickInput"].is_null(), "not the Quick Pick: {}", b["quickInput"]);
    assert_eq!(chats(&b)[0]["state"], "exited", "nothing starts before the answer");
    assert_eq!(spawns(&b), 1);
    // the second pick: Command Prompt
    assert_eq!(chats(&st)[0]["shellChoice"], "Command Prompt", "{}", chats(&st)[0]);
    assert_eq!(chats(&st)[0]["state"], "running");
    assert_eq!(chats(&st).len(), 1, "the same chat");
    no_modal(&st, "after the answers");
}

#[test]
fn escape_at_the_question_makes_no_chat() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let (a, b) = (e.dir.path().join("a.json"), e.dir.path().join("b.json"));
    let st = run_args(
        &e,
        &format!("{OPEN_CHAT}cmd agent.test.welcome {{\"do\": \"pick\", \"agent\": \"term:_shell\"}}\nwait-for 20000 /quickInput != null\nsettle\n{}key escape\nsettle\nwait 300\nsettle\n{}", dump(&a), dump(&b)),
        &[],
        ASK,
    );
    assert!(!read_json(&a)["quickInput"].is_null(), "the question was open");
    let b = read_json(&b);
    assert!(b["quickInput"].is_null());
    assert!(chats(&b).is_empty(), "no chat: {}", b["agent"]["terminal"]["chats"]);
    nothing_started(&st);
}

#[test]
fn escape_at_the_question_of_start_again_changes_nothing() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let st = run_args(&e, &format!("{OPEN_CHAT}{ASK_AND_PICK_FIRST}{START_FAKE}{STOP_AND_START_AGAIN}key escape\nsettle\nwait 300\nsettle\n"), &[], ASK);
    assert!(st["dropdown"].is_null());
    assert_eq!(chats(&st).len(), 1);
    assert_eq!(chats(&st)[0]["state"], "exited");
    assert_eq!(spawns(&st), 1, "nothing was started");
}

#[test]
fn start_again_asks_again() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let st = run_args(
        &e,
        &format!(
            "{OPEN_CHAT}{ASK_AND_PICK_FIRST}{START_FAKE}{STOP_AND_START_AGAIN}click-at /dropdown/rows/0/rect\nwait-for 60000 /agent/terminal/counts/spawns == 2\nwait-for 20000 /agent/terminal/chats/0/state == \"running\"\n{STOP_AND_START_AGAIN}click-at /dropdown/rows/1/rect\nwait-for 60000 /agent/terminal/counts/spawns == 3\nsettle\n"
        ),
        &[],
        ASK,
    );
    assert_eq!(spawns(&st), 3, "every start was asked for");
    assert_eq!(chats(&st)[0]["shellChoice"], "Command Prompt", "the last answer, not the first");
}

#[test]
fn the_answer_is_not_remembered() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let settings_before = std::fs::read(&e.user).unwrap();
    let st = run_args(&e, &format!("{OPEN_CHAT}{ASK_AND_PICK_FIRST}{START_FAKE}"), &[], ASK);
    assert_eq!(chats(&st)[0]["shellChoice"], "PowerShell");
    assert_eq!(std::fs::read(&e.user).unwrap(), settings_before, "the settings are byte-identical");
    // nothing of the answer is in any file of the config or state folder
    let mut seen = 0;
    let mut stack = vec![e.cfg.clone(), e.state.clone()];
    while let Some(d) = stack.pop() {
        for f in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = f.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(text) = std::fs::read_to_string(&p) {
                seen += 1;
                assert!(!text.contains("PowerShell") && !text.contains("Command Prompt") && !text.contains("shellChoice"), "an answer was written: {}", p.display());
            }
        }
    }
    assert!(seen > 0, "the folders were read");
    // a new process asks again
    let again = run_args(&e, &format!("{OPEN_CHAT}cmd agent.test.welcome {{\"do\": \"pick\", \"agent\": \"term:_shell\"}}\nwait-for 20000 /quickInput != null\nsettle\n"), &[], ASK);
    assert!(!again["quickInput"].is_null(), "the question comes again");
    nothing_started(&again);
}

#[test]
fn a_shell_that_is_not_installed_says_so_and_can_be_started_again() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let st = run_args(
        &e,
        &format!("{OPEN_CHAT}{ASK_AND_PICK_FIRST}wait-for 20000 /agent/terminal/chats/0/error != null\nsettle\nadvance 500\nclick-at /chat/terminal/banner/startAgain\nwait-for 20000 /dropdown != null\nsettle\nclick-at /dropdown/rows/1/rect\nwait-for 20000 /agent/terminal/chats/0/error == \"Command Prompt was not found on this computer.\"\nsettle\n"),
        &[],
        &[("FERRUM_TEST_TERMINAL_ASK_SHELL", "missing")],
    );
    assert_eq!(chats(&st)[0]["error"], "Command Prompt was not found on this computer.");
    assert_eq!(chats(&st)[0]["shellChoice"], "Command Prompt");
    assert_eq!(spawns(&st), 0, "nothing ran");
    assert_eq!(chats(&st).len(), 1);
}

#[test]
fn a_start_that_would_be_refused_asks_nothing() {
    // the feature off, Agents off, Restricted Mode, the Windows environment: no question, the refusal
    for (name, e, env) in [
        ("feature", shell_env_with(json!({"ferrum.features.terminalAgents": false})), ASK[0].1),
        ("agents", shell_env_with(json!({"ferrum.features.agents": false})), ASK[0].1),
        ("restricted", shell_env(), ASK[0].1),
        ("environment", shell_env(), "env"),
    ] {
        if name == "restricted" {
            ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &e.ws, false).unwrap();
        }
        set_script(&e, "read-key\n");
        let dump_file = e.dir.path().join("q.json");
        let script = e.dir.path().join("route.txt");
        std::fs::write(&script, format!("{PICK}settle\nwait 500\nsettle\n{}", dump(&dump_file))).unwrap();
        let (code, out) = run_raw(&e, &script, &[], &[("FERRUM_TEST_TERMINAL_ASK_SHELL", env)]);
        if code != 0 {
            // a route that does not exist while the switch is off
            assert!(out.contains("unknown command"), "{name}: {code}: {out}");
            continue;
        }
        let st = read_json(&dump_file);
        assert!(st["quickInput"].is_null() && st["dropdown"].is_null(), "{name}: a question was asked: {}", st["quickInput"]);
        nothing_started(&st);
        if name == "environment" {
            assert!(chats(&st)[0]["error"].as_str().is_some_and(|t| t.contains("FERRUM_")), "the refusal says why: {}", chats(&st)[0]);
        }
    }
}

#[test]
fn the_limit_is_refused_before_the_question() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let mut s = String::from(OPEN_CHAT);
    for i in 0..8 {
        s.push_str(&format!("{ASK_AND_PICK_FIRST}wait-for 60000 /agent/terminal/chats/{i}/state == \"running\"\n"));
    }
    s.push_str(&format!("{PICK}settle\nwait-for 20000 /agent/terminal/chats/8/state == \"ended\"\nsettle\n"));
    let st = run_args(&e, &s, &[], ASK);
    assert_eq!(chats(&st)[8]["error"], LIMIT_TEXT, "{}", chats(&st)[8]);
    assert!(st["quickInput"].is_null() && st["dropdown"].is_null(), "no question for the ninth");
}

#[test]
fn escape_at_the_question_of_a_chat_without_a_project_leaves_nothing_on_disk() {
    use std::os::unix::fs::PermissionsExt;
    let e = shell_env();
    std::fs::set_permissions(&e.scratch, std::fs::Permissions::from_mode(0o700)).unwrap();
    set_script(&e, "read-key\n");
    let (a, b) = (e.dir.path().join("a.json"), e.dir.path().join("b.json"));
    let st = run_args(
        &e,
        &format!("settle\ncmd ferrum.agentMode.newChatNoProject\nsettle\ncmd workbench.action.chat.open\nsettle\n{PICK}wait-for 20000 /quickInput != null\nsettle\n{}key escape\nsettle\nwait 300\nsettle\n{}", dump(&a), dump(&b)),
        &["--agent"],
        ASK,
    );
    let a = read_json(&a);
    assert!(!a["quickInput"].is_null(), "the question was asked first");
    assert!(chats(&a).is_empty(), "no chat before the answer");
    assert_eq!(a["agentMode"]["scratch"]["created"], 0, "no scratch folder before the answer: {}", a["agentMode"]);
    let b = read_json(&b);
    assert!(b["quickInput"].is_null());
    assert!(chats(&b).is_empty(), "no chat: {}", b["agent"]["terminal"]["chats"]);
    assert_eq!(b["agentMode"]["scratch"]["created"], 0, "{}", b["agentMode"]);
    let left: Vec<_> = std::fs::read_dir(&e.scratch).unwrap().flatten().map(|d| d.path()).collect();
    assert!(left.is_empty(), "nothing in the scratch root: {left:?}");
    nothing_started(&st);
}

#[test]
fn start_again_with_a_refusal_asks_nothing_and_says_why() {
    // Restricted Mode refuses every start: the chat ends with the sentence; Start Again opens no menu
    let e = shell_env();
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &e.ws, false).unwrap();
    set_script(&e, "read-key\n");
    let (a, b) = (e.dir.path().join("a.json"), e.dir.path().join("b.json"));
    let st = run_args(
        &e,
        &format!("{OPEN_CHAT}{PICK}wait-for 20000 /agent/terminal/chats/0/error != null\nsettle\n{}advance 500\nclick-at /chat/terminal/banner/startAgain\nsettle\nwait 300\nsettle\n{}", dump(&a), dump(&b)),
        &[],
        ASK,
    );
    let a = read_json(&a);
    let sentence = chats(&a)[0]["error"].as_str().expect("the refusal's sentence").to_string();
    assert!(!sentence.is_empty());
    let b = read_json(&b);
    assert!(b["dropdown"].is_null() && b["quickInput"].is_null(), "a menu was opened: {} {}", b["dropdown"], b["quickInput"]);
    assert_eq!(chats(&b)[0]["error"], sentence.as_str(), "{}", chats(&b)[0]);
    assert_eq!(chats(&b).len(), 1);
    nothing_started(&st);
}
