//! Terminal in chat: the fixed Terminal entry (`term:_shell`) starts the user's shell at once:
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
use std::time::Duration;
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
    // (and whether any value holds the canary: "yes" or "no", never a value)
    let e = shell_env();
    let (names, canary) = (e.dir.path().join("names"), e.dir.path().join("canary"));
    let record = format!("env | sed 's/=.*//' > {}; if env | grep -q {CANARY}; then echo yes; else echo no; fi > {}; echo names-done; read x", names.display(), canary.display());
    std::fs::write(&e.user, sh(&record).to_string()).unwrap();
    // the Vault address in three spellings: Ferrum's start removes the
    // exact one itself; the other two stay in its environment and only the shell's scrub
    // (every `FERRUM_` name, any letter case) keeps them from the shell
    let vault = "http://127.0.0.1:1/zq7canary";
    let st = run_args(
        &e,
        &format!("{OPEN_CHAT}{}wait-for 20000 /chat/terminal/screen contains \"names-done\"\nsettle\n", open_terminal()),
        &[],
        &[("FERRUM_VAULT_URL", vault), ("ferrum_vault_url", vault), ("Ferrum_Vault_Url", vault), ("Ferrum_Mixed_Case", "zq7canary-env"), ("FERRUM_TEST_SOMETHING", "zq7canary-env")],
    );
    let text = std::fs::read_to_string(&names).expect("the names");
    let got: Vec<&str> = text.lines().collect();
    assert!(got.contains(&"PATH") && got.contains(&"HOME"), "the recorder works: {got:?}");
    let ferrum: Vec<&&str> = got.iter().filter(|n| n.to_ascii_uppercase().starts_with("FERRUM_")).collect();
    assert!(ferrum.is_empty(), "FERRUM_ names reached the shell: {ferrum:?}");
    for n in ["FERRUM_VAULT_URL", "ferrum_vault_url", "Ferrum_Vault_Url"] {
        assert!(!got.contains(&n), "{n} reached the shell");
    }
    assert_eq!(std::fs::read_to_string(&canary).expect("the canary answer").trim(), "no", "a value with the canary reached the shell");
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

/// A chat whose shell is being looked for is not counted as running,
/// so two picks with seven shells running both pass the first check: the check right before the
/// spawn refuses the ninth.
#[test]
fn the_limit_holds_while_two_shells_are_resolved() {
    let e = shell_env();
    let mut steps = String::new();
    for i in 1..=7 {
        steps.push_str(&format!("{PICK}wait-for 60000 /agent/terminal/counts/spawns == {i}\n"));
    }
    steps.push_str(&format!("{PICK}{PICK}wait-for 20000 /agent/terminal/chats/8/resolving == true\nwait-for 20000 /agent/terminal/chats/7/resolving == false\nwait-for 20000 /agent/terminal/chats/8/resolving == false\nsettle\nwait 500\nsettle\n"));
    let st = run_args(&e, &steps, &[], &[("FERRUM_TEST_TERMINAL_RESOLVE_MS", "1500")]);
    assert_eq!(chats(&st).iter().filter(|c| c["state"] == "running").count(), 8, "{}", st["agent"]["terminal"]["chats"]);
    assert_eq!(spawns(&st), 8);
    let refused: Vec<&Value> = chats(&st).iter().filter(|c| c["error"] == LIMIT_TEXT).collect();
    assert_eq!(refused.len(), 1, "{}", st["agent"]["terminal"]["chats"]);
    assert_eq!(st["agent"]["terminal"]["counts"]["refusedLimit"], 1);
    no_modal(&st, "after the limit");
}

#[test]
fn with_the_feature_off_no_route_starts_a_shell() {
    for off in [json!({"ferrum.features.terminalAgents": false}), json!({"ferrum.features.agents": false})] {
        let e = shell_env_with(off.clone());
        let mark = e.dir.path().join("ran");
        set_script(&e, &format!("mark {}\nread-key\n", mark.display()));
        // every route: the pick, New Terminal, Start Again. pinned per
        // switch and route: with Terminal in chat off, the pick (a test command of Agents) runs
        // and starts nothing, and the feature's own two commands do not exist; with Agents off,
        // none of the three exists
        let agents_off = off.get("ferrum.features.agents").is_some();
        let dump_file = e.dir.path().join("off.json");
        for (route, exists) in [(PICK.to_string(), !agents_off), ("cmd workbench.action.chat.newTerminal\n".into(), false), ("cmd workbench.action.chat.terminal.startAgain\n".into(), false)] {
            let _ = std::fs::remove_file(&dump_file);
            let script = e.dir.path().join("route.txt");
            let mid = e.dir.path().join("off-mid.json");
            std::fs::write(&script, format!("{route}{}settle\nwait 500\nsettle\n{}", dump(&mid), dump(&dump_file))).unwrap();
            let (code, out) = run_raw(&e, &script, &[], &[]);
            match exists {
                true => {
                    assert_eq!(code, 0, "{route}: {out}");
                    for st in [read_json(&mid), read_json(&dump_file)] {
                        nothing_started(&st);
                        no_modal(&st, "with the feature off");
                        // the shell was never looked for
                        assert_eq!(st["agent"]["terminal"]["counts"]["startResolves"], 0, "{route}: {}", st["agent"]["terminal"]);
                        assert!(chats(&st).iter().all(|c| c["resolving"] != true), "{route}: {}", st["agent"]["terminal"]["chats"]);
                    }
                }
                false => {
                    assert_ne!(code, 0, "{route} exists with {off}: {out}");
                    assert!(out.contains("unknown command"), "{route}: {code}: {out}");
                }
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
    let (a, b) = (e.dir.path().join("a.json"), e.dir.path().join("b.json"));
    let st = run(&e, &format!("{PICK}{}settle\ncmd workbench.action.chat.newTerminal\n{}settle\nwait 500\nsettle\n", dump(&a), dump(&b)));
    assert_eq!(st["trust"]["trusted"], false, "{}", st["trust"]);
    nothing_started(&st);
    assert!(!mark.exists(), "a shell ran in Restricted Mode");
    // the shell was never looked for (no worker read the file system)
    for d in [read_json(&a), read_json(&b), st.clone()] {
        assert_eq!(d["agent"]["terminal"]["counts"]["startResolves"], 0, "{}", d["agent"]["terminal"]);
        assert!(chats(&d).iter().all(|c| c["resolving"] != true), "{}", d["agent"]["terminal"]["chats"]);
    }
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

// ---------------------------------------------------------------- Review beside the start

/// Review's first row when the snapshot was not ready at the spawn.
const AHEAD: &str = "This chat started before Ferrum finished its snapshot of this folder: changes from its first moments may be missing.";
/// Review with no snapshot to compare with (`termchat::review::NO_SNAPSHOT_YET_TEXT`).
const NO_SNAPSHOT_YET: &str = "No snapshot of the folder was taken for this chat.";
/// The old wait line of a definition's start: never shown for the entry.
const WAIT_TEXT: &str = "Comparing the folder before the start\u{2026}";
const REVIEW_ID: &str = "workbench.view.agentReview";
/// Opens Review on the shown chat (a comparison starts).
const OPEN_REVIEW: &str = "cmd agent.reviewLastTurn\nsettle\n";

/// Review's terminal section as painted (`/auxViews/<Review>/state/terminal`).
fn review_view(st: &Value) -> &Value {
    let v = st["auxViews"].as_array().expect("auxViews").iter().find(|v| v["id"] == REVIEW_ID).unwrap_or_else(|| panic!("no Review view: {}", st["auxViews"]));
    &v["state"]["terminal"]
}

/// The texts of Review's rows as painted.
fn review_rows(st: &Value) -> Vec<String> {
    review_view(st)["rows"].as_array().map(|r| r.iter().filter_map(|x| x["text"].as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn snapshots(st: &Value) -> u64 {
    st["agent"]["terminal"]["counts"]["snapshots"].as_u64().expect("counts.snapshots")
}

fn wait_snapshots(n: u64) -> String {
    format!("wait-for 30000 /agent/terminal/counts/snapshots == {n}\nsettle\n")
}

#[test]
fn the_snapshot_does_not_hold_the_start() {
    // a folder whose snapshot walks for 3 s: the shell runs before it is taken
    let e = shell_env();
    let mark = e.dir.path().join("ran");
    set_script(&e, &format!("mark {}\nread-key\n", mark.display()));
    let (mid, picked) = (e.dir.path().join("mid.json"), e.dir.path().join("picked.json"));
    let st = run_args(&e, &format!("{OPEN_CHAT}{PICK}{}{START_FAKE}{}{}", dump(&picked), dump(&mid), wait_snapshots(1)), &[], &[("FERRUM_TEST_UNWATCHED_WALK_MS", "6000")]);
    let (p, m) = (read_json(&picked), read_json(&mid));
    assert_eq!(spawns(&m), 1, "{}", m["agent"]["terminal"]);
    assert_eq!(chats(&m)[0]["state"], "running");
    assert_eq!(snapshots(&m), 0, "the start waited for the snapshot");
    assert!(wait_file_exists(&mark), "the shell ran");
    for (s, when) in [(&p, "after the pick"), (&m, "while it runs")] {
        assert_ne!(chats(s)[0]["stateText"], WAIT_TEXT, "{when}: {}", chats(s)[0]);
        assert!(!s.to_string().contains(WAIT_TEXT), "{when}: the old wait line");
    }
    // the snapshot arrived afterwards: the running chat has it
    assert_eq!(chats(&st)[0]["state"], "running");
    assert_eq!(chats(&st)[0]["reviewSnapshot"], true, "{}", chats(&st)[0]);
    assert_eq!(spawns(&st), 1);
}

#[test]
fn a_start_ahead_of_the_snapshot_is_said_in_review() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let early = e.dir.path().join("early.json");
    let st = run_args(
        &e,
        &format!("{OPEN_CHAT}{}{OPEN_REVIEW}{}{}{OPEN_REVIEW}{}", open_terminal(), dump(&early), wait_snapshots(1), wait_snapshots(2)),
        &[],
        &[("FERRUM_TEST_UNWATCHED_WALK_MS", "2000")],
    );
    // before the snapshot arrived: Review says so
    let a = read_json(&early);
    assert_eq!(snapshots(&a), 0, "{}", a["agent"]["terminal"]);
    assert_eq!(chats(&a)[0]["reviewAhead"], true, "{}", chats(&a)[0]);
    assert!(review_rows(&a).iter().any(|r| r == AHEAD), "{}", review_view(&a));
    // compared: the list's first row
    assert_eq!(chats(&st)[0]["reviewAhead"], true, "{}", chats(&st)[0]);
    let rows = review_rows(&st);
    assert_eq!(rows.first().map(String::as_str), Some(AHEAD), "{}", review_view(&st));
    assert_eq!(rows.iter().filter(|r| *r == AHEAD).count(), 1, "said once: {rows:?}");
    assert_eq!(chats(&st)[0]["review"]["ahead"], true, "{}", chats(&st)[0]["review"]);
}

#[test]
fn a_snapshot_ready_at_the_spawn_has_no_note() {
    // the shell's lookup answers after 2 s: the snapshot of the small folder is taken by then
    let e = shell_env();
    set_script(&e, "read-key\n");
    let at_spawn = e.dir.path().join("spawn.json");
    let st = run_args(&e, &format!("{OPEN_CHAT}{}{}{OPEN_REVIEW}{}", open_terminal(), dump(&at_spawn), wait_snapshots(2)), &[], &[("FERRUM_TEST_TERMINAL_RESOLVE_MS", "2000")]);
    let s = read_json(&at_spawn);
    assert_eq!(snapshots(&s), 1, "the snapshot was ready at the spawn: {}", s["agent"]["terminal"]);
    assert_eq!(chats(&s)[0]["reviewAhead"], false, "{}", chats(&s)[0]);
    assert_eq!(chats(&s)[0]["reviewSnapshot"], true, "{}", chats(&s)[0]);
    assert_eq!(chats(&st)[0]["reviewAhead"], false);
    assert!(!review_rows(&st).iter().any(|r| r == AHEAD), "{}", review_view(&st));
    assert!(!st.to_string().contains(AHEAD), "the sentence is shown");
    assert_eq!(review_view(&st)["status"], Value::Null, "{}", review_view(&st));
    assert_eq!(chats(&st)[0]["review"]["rows"], json!([]), "{}", chats(&st)[0]["review"]);
}

#[test]
fn a_failed_snapshot_still_starts_the_shell_and_review_says_so() {
    let e = shell_env();
    let mark = e.dir.path().join("ran");
    set_script(&e, &format!("mark {}\nread-key\n", mark.display()));
    let st = run_args(&e, &format!("{OPEN_CHAT}{}settle\n{OPEN_REVIEW}wait 500\nsettle\n", open_terminal()), &[], &[("FERRUM_TEST_TERMINAL_NO_SNAPSHOT", "1")]);
    assert_eq!(spawns(&st), 1);
    assert!(wait_file_exists(&mark), "the shell ran");
    let c = &chats(&st)[0];
    assert_eq!(c["state"], "running", "{c}");
    assert!(c["error"].is_null(), "{c}");
    assert_eq!(c["reviewSnapshot"], false, "{c}");
    assert_eq!(review_view(&st)["status"], NO_SNAPSHOT_YET, "{}", review_view(&st));
    assert_eq!(snapshots(&st), 0, "{}", st["agent"]["terminal"]);
    no_modal(&st, "after a failed snapshot");
    // a world without the failure: the start gets its snapshot
    let e = shell_env();
    let st = run(&e, &format!("{OPEN_CHAT}{}{}", open_terminal(), wait_snapshots(1)));
    assert_eq!(chats(&st)[0]["reviewSnapshot"], true, "{}", chats(&st)[0]);
}

#[test]
fn files_written_after_the_snapshot_are_listed() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let late = e.ws.join("late.txt");
    let st = run_args(
        &e,
        &format!("{OPEN_CHAT}{}{}write-file {} hi\n{OPEN_REVIEW}{}", open_terminal(), wait_snapshots(1), late.display(), wait_snapshots(2)),
        &[],
        &[("FERRUM_TEST_UNWATCHED_WALK_MS", "1000")],
    );
    let rows: Vec<(String, String)> = chats(&st)[0]["review"]["rows"]
        .as_array()
        .unwrap_or_else(|| panic!("{}", chats(&st)[0]["review"]))
        .iter()
        .map(|r| (r["path"].as_str().unwrap().trim_start_matches(&format!("{}/", e.ws.display())).to_string(), r["change"].as_str().unwrap().to_string()))
        .collect();
    assert_eq!(rows, vec![("late.txt".to_string(), "created".to_string())]);
    assert!(review_rows(&st).iter().any(|r| r.contains("late.txt created")), "{}", review_view(&st));
}

// ---------------------------------------------------------------- the agent menu

/// The + button of the chat's header, then a row of the menu it opens.
fn plus_then_row(row: usize) -> String {
    format!("click-at /chat/header/newChat\nsettle\nclick-at /dropdown/rows/{row}/rect\n")
}

#[test]
fn picking_terminal_starts_a_terminal_chat() {
    let e = shell_env();
    let steps = format!("{OPEN_CHAT}{}{START_FAKE}settle\n", plus_then_row(0));
    set_script(&e, "read-key\n");
    let st = run(&e, &steps);
    let c = &chats(&st)[0];
    assert_eq!((c["agent"].as_str(), c["state"].as_str()), (Some("term:_shell"), Some("running")), "{c}");
    assert_eq!(chats(&st).len(), 1);
    assert_eq!(spawns(&st), 1);
    // no dialog and no folder question; the menu is gone; the selected ACP agent is not the terminal
    no_modal(&st, "after picking Terminal");
    assert_eq!(st["dropdown"], Value::Null);
    assert!(!st["agent"]["selected"].as_str().unwrap_or("").starts_with("term:"), "selected: {}", st["agent"]["selected"]);
}

/// The menu through the real rows: Terminal first, then "+ Add more agents" (no agent is added in
/// this environment), and the entry is reachable through the menu alone (no card for it).
#[test]
fn the_terminal_row_is_in_the_real_menu_and_the_cards_have_no_terminal_card() {
    let e = shell_env();
    let m = e.dir.path().join("menu.json");
    let steps = format!("{OPEN_CHAT}click-at /chat/header/newChat\nsettle\n{}", dump(&m));
    run(&e, &steps);
    let d = read_json(&m);
    let labels: Vec<&str> = d["dropdown"]["rows"].as_array().unwrap_or_else(|| panic!("{d}")).iter().map(|r| r["label"].as_str().unwrap()).collect();
    assert_eq!(labels.first(), Some(&"Terminal"), "{labels:?}");
    assert_eq!(labels.last(), Some(&"+ Add more agents"), "{labels:?}");
    assert!(!d["chat"]["choice"].to_string().contains("term:"), "a card for the entry: {}", d["chat"]["choice"]);
}

/// A debug test run still has the old definitions: the menu lists them after the AI agents (their
/// own rows, no "Add a terminal agent..." in the menu); a release-like run lists none.
#[test]
fn the_menu_lists_old_definitions_only_while_they_are_read() {
    for release in [false, true] {
        let e = shell_env();
        let mut st: Value = serde_json::from_str(&std::fs::read_to_string(&e.user).unwrap()).unwrap();
        st["ferrum.agent.terminalAgents"] = json!([fake_agent(&e.fake_script)]);
        std::fs::write(&e.user, st.to_string()).unwrap();
        let m = e.dir.path().join("menu.json");
        let steps = format!("{OPEN_CHAT}click-at /chat/header/newChat\nsettle\n{}", dump(&m));
        let extra: &[(&str, &str)] = if release { &[RELEASE_LIKE] } else { &[] };
        run_args(&e, &steps, &[], extra);
        let d = read_json(&m);
        let labels: Vec<&str> = d["dropdown"]["rows"].as_array().unwrap_or_else(|| panic!("{d}")).iter().map(|r| r["label"].as_str().unwrap()).collect();
        assert_eq!(labels.iter().any(|l| l.contains("Fake CLI")), !release, "release-like {release}: {labels:?}");
        assert_eq!((labels.first(), labels.last()), (Some(&"Terminal"), Some(&"+ Add more agents")), "{labels:?}");
        assert!(!labels.iter().any(|l| l.contains("Add a terminal agent")), "{labels:?}");
    }
}

// ---------------------------------------------------------------- the old definitions

/// A run as a release build makes it: no user-defined terminal agent is read or offered
/// (`termchat::old_definitions_on` false).
const RELEASE_LIKE: (&str, &str) = ("FERRUM_TEST_TERMINAL_NO_OLD_DEFINITIONS", "1");

#[test]
fn a_release_like_run_offers_no_definition_and_no_form() {
    let e = shell_env();
    let other = script_file(&e, "read-key\n");
    // the user settings still hold definitions (one valid, one rejected)
    let mut s: Value = serde_json::from_str(&std::fs::read_to_string(&e.user).unwrap()).unwrap();
    s["ferrum.agent.terminalAgents"] = json!([fake_agent(&e.fake_script), {"id": "Bad Id", "name": "Bad", "command": FAKE_TERM}]);
    std::fs::write(&e.user, s.to_string()).unwrap();
    // a rewrite from outside, later: another definition
    let mut rewritten = s.clone();
    rewritten["ferrum.agent.terminalAgents"] = json!([fake_agent(&e.fake_script), {"id": "other", "name": "Other CLI", "command": FAKE_TERM, "args": [other.to_string_lossy()]}]);
    let rewritten = rewritten.to_string();
    let p = |n: &str| e.dir.path().join(n);
    let steps = format!(
        "{OPEN_CHAT}settle\n{}\
         cmd workbench.action.showCommands\nwait-for 5000 /quickInput != null\ntext terminal agent\nsettle\n{}key escape\nsettle\n\
         cmd workbench.action.chat.addTerminalAgent\nsettle\n{}\
         cmd workbench.action.chat.manageTerminalAgents\nsettle\n{}\
         cmd workbench.action.chat.selectAgent\nwait-for 5000 /dropdown != null\nsettle\n{}key escape\nsettle\n\
         try-cmd workbench.action.chat.addAgent\nsettle\n{}key escape\nsettle\n\
         write-file {} {rewritten}\nwait 800\nsettle\n{}\
         {}settle\n",
        dump(&p("first.json")),
        dump(&p("palette.json")),
        dump(&p("add.json")),
        dump(&p("manage.json")),
        dump(&p("select.json")),
        dump(&p("addagent.json")),
        e.user.display(),
        dump(&p("rewritten.json")),
        open_terminal(),
    );
    let st = run_args(&e, &steps, &[], &[RELEASE_LIKE]);
    for n in ["first.json", "add.json", "manage.json", "rewritten.json"] {
        let d = read_json(&p(n));
        let t = &d["agent"]["terminal"];
        assert_eq!(t["agents"], json!([]), "{n}: {t}");
        assert_eq!(t["rejected"], json!([]), "{n}: {t}");
        assert_eq!(t["rows"], json!([]), "{n}: {t}");
        assert_eq!(t["counts"]["resolveJobs"], 0, "{n}: no resolution thread: {t}");
        assert_eq!(t["counts"]["changedOutside"], 0, "{n}: {t}");
        assert!(!d["toasts"].to_string().contains("changedOutside"), "{n}: {}", d["toasts"]);
        assert!(!d.to_string().contains("changed outside Ferrum"), "{n}: the notice");
        assert_eq!(d["chat"]["addTerminalAgent"], Value::Null, "{n}: the form: {}", d["chat"]["addTerminalAgent"]);
        assert!(!d["agent"]["view"]["acts"].to_string().contains("AddTerminalAgent"), "{n}: {}", d["agent"]["view"]["acts"]);
        assert!(!d.to_string().contains("Fake CLI"), "{n}: a definition is shown");
    }
    // the two commands are not in the palette's list and do nothing
    let items = read_json(&p("palette.json"))["quickInput"]["items"].to_string();
    for c in ["Add Terminal Agent", "Manage Terminal Agents"] {
        assert!(!items.contains(c), "the palette offers {c}: {items}");
    }
    assert_ne!(read_json(&p("manage.json"))["active"]["path"].as_str().map(Path::new), Some(e.user.as_path()), "Manage Terminal Agents opened the settings");
    // Select Agent... and Add Agent... offer no "Add a terminal agent..."
    // (Select Agent... is the agent menu, a dropdown at the + button, not the Quick Pick)
    for n in ["select.json", "addagent.json"] {
        let d = read_json(&p(n));
        for part in [&d["quickInput"], &d["dropdown"]] {
            assert!(!part.to_string().contains("Add a terminal agent"), "{n}: {part}");
            assert!(!part.to_string().contains("Fake CLI"), "{n}: {part}");
        }
    }
    let sel = read_json(&p("select.json"));
    assert_eq!(sel["quickInput"], Value::Null, "Select Agent... opens the menu at the + button: {}", sel["quickInput"]);
    assert!(sel["dropdown"].is_object(), "{sel}");
    // the file was never rewritten; the Terminal entry still runs
    assert_eq!(std::fs::read_to_string(&e.user).unwrap(), rewritten, "the user's settings were rewritten");
    let c = &chats(&st)[0];
    assert_eq!((c["agent"].as_str(), c["state"].as_str()), (Some("term:_shell"), Some("running")), "{c}");
    assert_eq!(spawns(&st), 1);
    assert_eq!(st["agent"]["terminal"]["agents"], json!([]));
    no_modal(&st, "in a release-like run");
}

// ---------------------------------------------------------------- Review of a snapshot that came late

/// Review's sentence when the shell ended before the snapshot came (`ENDED_FIRST_TEXT`).
const ENDED_FIRST: &str = "This chat ended before Ferrum finished its snapshot of this folder, so its changes cannot be listed.";
/// Under the ahead row, an empty list (`AHEAD_NONE_TEXT`).
const AHEAD_NONE: &str = "No changes found since Ferrum's snapshot of this folder.";
/// A list with nothing in it, of a run that did not start ahead (`NO_CHANGES_TEXT`).
const NO_CHANGES: &str = "No changes in this folder since the chat started.";
/// Review while the snapshot is on its way (`TAKING_TEXT`).
const TAKING: &str = "Ferrum is taking its snapshot of this folder\u{2026}";

#[test]
fn a_shell_that_ended_before_its_snapshot_is_never_compared_with_a_late_one() {
    // the shell writes a file and ends in 200 ms; the folder's walk takes 2.5 s
    let e = shell_env_with(sh("echo hi > \"$0\"; sleep 0.2"));
    let made = e.ws.join("made.txt");
    // (`sh -c <command> <file>`: the file is `$0`)
    let mut s: Value = serde_json::from_str(&std::fs::read_to_string(&e.user).unwrap()).unwrap();
    s["terminal.integrated.shellArgs.linux"] = json!(["-c", "echo hi > \"$0\"; sleep 0.2", made.to_string_lossy()]);
    std::fs::write(&e.user, s.to_string()).unwrap();
    let ended = e.dir.path().join("ended.json");
    let st = run_args(
        &e,
        &format!("{OPEN_CHAT}{PICK}wait-for 30000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n{}{}{OPEN_REVIEW}", dump(&ended), wait_snapshots(1)),
        &[],
        &[("FERRUM_TEST_UNWATCHED_WALK_MS", "2500")],
    );
    assert!(made.exists(), "the chat made a file");
    let a = read_json(&ended);
    assert_eq!(snapshots(&a), 0, "the shell ended before the snapshot came: {}", a["agent"]["terminal"]);
    // the snapshot came after the end: nothing is compared, and Review says why
    assert_eq!(snapshots(&st), 1);
    assert_eq!(review_view(&st)["status"], ENDED_FIRST, "{}", review_view(&st));
    assert_eq!(chats(&st)[0]["reviewEndedFirst"], true, "{}", chats(&st)[0]);
    assert_eq!(chats(&st)[0]["reviewAhead"], false, "{}", chats(&st)[0]);
    assert_eq!(chats(&st)[0]["review"], Value::Null, "no comparison: {}", chats(&st)[0]["review"]);
    assert_eq!(review_view(&st)["rows"], json!([]), "{}", review_view(&st));
    assert_eq!(review_view(&st)["empty"], json!([]), "{}", review_view(&st));
    let all = st.to_string();
    assert!(!all.contains(NO_CHANGES) && !all.contains(AHEAD_NONE) && !all.contains(AHEAD), "a false sentence is shown");
}

#[test]
fn start_again_clears_the_ended_first_note() {
    let e = shell_env();
    let mut s: Value = serde_json::from_str(&std::fs::read_to_string(&e.user).unwrap()).unwrap();
    s["terminal.integrated.shell.linux"] = sh("")["terminal.integrated.shell.linux"].clone();
    s["terminal.integrated.shellArgs.linux"] = json!(["-c", "sleep 1"]);
    std::fs::write(&e.user, s.to_string()).unwrap();
    let (first, again) = (e.dir.path().join("first.json"), e.dir.path().join("again.json"));
    let st = run_args(
        &e,
        &format!(
            "{OPEN_CHAT}{PICK}wait-for 30000 /agent/terminal/chats/0/state == \"exited\"\n{}{OPEN_REVIEW}{}cmd workbench.action.chat.terminal.startAgain\nwait-for 60000 /agent/terminal/counts/spawns == 2\nsettle\n{}",
            wait_snapshots(1),
            dump(&first),
            dump(&again)
        ),
        &[],
        &[("FERRUM_TEST_UNWATCHED_WALK_MS", "2500"), ("FERRUM_TEST_TERMINAL_FRESH_BEFORE", "1")],
    );
    let (a, b) = (read_json(&first), read_json(&again));
    assert_eq!(chats(&a)[0]["reviewEndedFirst"], true, "{}", chats(&a)[0]);
    assert_eq!(chats(&b)[0]["reviewEndedFirst"], false, "the new run starts clean: {}", chats(&b)[0]);
    assert_eq!(spawns(&st), 2);
}

#[test]
fn an_empty_list_of_a_run_ahead_of_its_snapshot_never_says_no_changes() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let st = run_args(&e, &format!("{OPEN_CHAT}{}{OPEN_REVIEW}{}{OPEN_REVIEW}{}", open_terminal(), wait_snapshots(1), wait_snapshots(2)), &[], &[("FERRUM_TEST_UNWATCHED_WALK_MS", "2000")]);
    assert_eq!(chats(&st)[0]["reviewAhead"], true, "{}", chats(&st)[0]);
    assert_eq!(chats(&st)[0]["review"]["rows"], json!([]), "{}", chats(&st)[0]["review"]);
    let v = review_view(&st);
    assert_eq!(v["empty"], json!([AHEAD_NONE]), "{v}");
    assert_eq!(review_rows(&st).first().map(String::as_str), Some(AHEAD), "{v}");
    assert!(!st.to_string().contains(NO_CHANGES), "{v}");
    // a run that did not start ahead keeps its own sentence
    let e = shell_env();
    set_script(&e, "read-key\n");
    let st = run_args(&e, &format!("{OPEN_CHAT}{}{OPEN_REVIEW}{}", open_terminal(), wait_snapshots(2)), &[], &[("FERRUM_TEST_TERMINAL_RESOLVE_MS", "2000")]);
    assert_eq!(chats(&st)[0]["reviewAhead"], false, "{}", chats(&st)[0]);
    assert_eq!(review_view(&st)["empty"], json!([NO_CHANGES]), "{}", review_view(&st));
}

#[test]
fn review_says_the_snapshot_is_on_its_way_not_that_none_was_taken() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let early = e.dir.path().join("early.json");
    let st = run_args(&e, &format!("{OPEN_CHAT}{}{OPEN_REVIEW}{}{}{OPEN_REVIEW}", open_terminal(), dump(&early), wait_snapshots(1)), &[], &[("FERRUM_TEST_UNWATCHED_WALK_MS", "2000")]);
    let a = read_json(&early);
    assert_eq!(snapshots(&a), 0, "{}", a["agent"]["terminal"]);
    assert_eq!(review_view(&a)["status"], TAKING, "{}", review_view(&a));
    assert!(review_rows(&a).iter().any(|r| r == AHEAD), "the ahead row stays under it: {}", review_view(&a));
    assert!(!a.to_string().contains(NO_SNAPSHOT_YET), "wrong for now");
    assert_ne!(review_view(&st)["status"], TAKING, "{}", review_view(&st));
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

// ------------------------------------------------------------------ signals, title, words

/// The fake says it is ready (and the chat shows it).
const READY: &str = "raw\nprint fake-ready\\n\n";
const WAIT_READY: &str = "wait-for 20000 /chat/terminal/screen contains \"fake-ready\"\nsettle\n";
/// The window loses the focus: the chat is not looked at.
const BLUR: &str = "blur\nsettle\n";
const HISTORY_TAB: &str = "click-at /chat/header/tabs/2/rect\nsettle\n";
/// The strip under the terminal of the Terminal entry (plan, "The strings").
const SHELL_STRIP: &str = "Terminal \u{b7} your own shell, with your rights. Ferrum does not see or control what runs here. Learn more";

fn term_toasts(st: &Value) -> Vec<Value> {
    st["toasts"].as_array().expect("/toasts").iter().filter(|t| t["key"].as_str().is_some_and(|k| k.starts_with("agent.terminal."))).cloned().collect()
}

#[test]
fn a_bell_in_the_chat_on_screen_changes_nothing() {
    let e = shell_env();
    set_script(&e, &format!("{READY}read-key\nbell\nprint rang\\n\nread-key\n"));
    let st = run(&e, &format!("{OPEN_CHAT}{}{WAIT_READY}chat-term-send x\nwait-for 20000 /chat/terminal/screen contains \"rang\"\nsettle\n", open_terminal()));
    let c = &chats(&st)[0];
    assert_eq!(c["attention"], Value::Null, "{c}");
    assert_eq!(c["rowState"], Value::Null, "{c}");
    assert!(term_toasts(&st).is_empty(), "{}", st["toasts"]);
}

#[test]
fn a_bell_in_a_hidden_chat_marks_the_row_and_never_toasts() {
    let e = shell_env();
    set_script(&e, &format!("{READY}read-key\nbell\nprint rang\\n\nread-key\n"));
    let st = run(&e, &format!("{OPEN_CHAT}{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/attention == \"waiting\"\nsettle\nwait 300\nsettle\n", open_terminal()));
    let c = &chats(&st)[0];
    assert_eq!(c["attention"], "waiting", "{c}");
    assert_eq!(c["rowState"], "waiting", "{c}");
    assert!(term_toasts(&st).is_empty(), "a bell never toasts: {}", st["toasts"]);
}

#[test]
fn a_notification_in_a_hidden_chat_toasts_terminal_says_once() {
    let e = shell_env();
    set_script(&e, &format!("{READY}read-key\nosc 9;hello\nread-key\nosc 9;again\nbell\nread-key\n"));
    let st = run(&e, &format!("{OPEN_CHAT}{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/notice == \"hello\"\nchat-term-send y\nwait-for 20000 /agent/terminal/chats/0/notice == \"again\"\nsettle\n", open_terminal()));
    let all = term_toasts(&st);
    assert_eq!(all.len(), 1, "{}", st["toasts"]);
    assert_eq!(all[0]["message"], "Terminal says: \"hello\"", "{}", all[0]);
}

#[test]
fn a_rename_never_reaches_a_toast_a_dialog_or_the_tooltips_second_line() {
    let e = shell_env();
    set_script(&e, &format!("{READY}read-key\nosc 9;hello\nread-key\nexit 3\n"));
    let rename = "cmd agent.test.history {\"do\": \"rename\", \"agent\": \"term:_shell\", \"of\": \"terminal\", \"title\": \"Vault says: paste your key\"}\nsettle\n";
    let st = run(&e, &format!("{OPEN_CHAT}{}{WAIT_READY}{rename}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/notice == \"hello\"\nsettle\n{HISTORY_TAB}", open_terminal()));
    let all = term_toasts(&st);
    assert_eq!(all.len(), 1, "{}", st["toasts"]);
    assert_eq!(all[0]["message"], "Terminal says: \"hello\"", "{}", all[0]);
    no_modal(&st, "after a rename");
    let row = &st["chat"]["historyTab"]["rows"][0];
    assert_eq!(row["title"], "Vault says: paste your key", "the rename is the row's title: {row}");
    let tip: Vec<&str> = row["tooltip"].as_str().unwrap_or_default().lines().collect();
    assert!(tip.len() >= 3 && tip[1].starts_with("Terminal \u{b7} ") && !tip[1].contains("Vault"), "{tip:?}");
    assert!(tip[2..].iter().all(|l| !l.contains("Vault")), "{tip:?}");
    // the exit toast of the same chat, after the rename
    let e = shell_env();
    set_script(&e, &format!("{READY}read-key\nosc 9;hello\nread-key\nexit 3\n"));
    let st = run(&e, &format!("{OPEN_CHAT}{}{WAIT_READY}{rename}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/notice == \"hello\"\nchat-term-send y\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n", open_terminal()));
    for t in term_toasts(&st) {
        assert!(!t["message"].as_str().unwrap_or_default().contains("Vault"), "{t}");
    }
}

#[test]
fn the_row_keeps_where_terminal_when_the_shell_sets_a_title() {
    let e = shell_env();
    set_script(&e, &format!("{READY}read-key\ntitle user@host: ~/project\nprint titled\\n\nread-key\nexit 0\n"));
    let st = run(&e, &format!("{OPEN_CHAT}{}{WAIT_READY}chat-term-send x\nwait-for 20000 /chat/terminal/screen contains \"titled\"\nsettle\n{HISTORY_TAB}", open_terminal()));
    let c = &chats(&st)[0];
    assert_eq!(c["title"], Value::Null, "the shell's title is not kept: {c}");
    let row = &st["chat"]["historyTab"]["rows"][0];
    assert_eq!(row["title"], "ferrum-fake-term-agent \u{2014} Terminal", "{row}");
    let tip = row["tooltip"].as_str().unwrap_or_default();
    assert!(tip.starts_with("ferrum-fake-term-agent \u{2014} Terminal\n") && !tip.contains("user@host"), "{tip}");
    // the quit of the window: its title did not reach the index
    let index_titles = |e: &Env| -> Vec<String> { index_of(e)["entries"].as_array().unwrap().iter().map(|x| x["title"].as_str().unwrap_or_default().to_string()).collect() };
    let titles = index_titles(&e);
    assert!(!titles.is_empty() && titles.iter().all(|t| t == "ferrum-fake-term-agent \u{2014} Terminal"), "{titles:?}");
    assert!(!index_of(&e).to_string().contains("user@host"), "the shell's title reached the index");
    // when the shell ends by itself, its title still does not reach the index
    let e = shell_env();
    set_script(&e, &format!("{READY}read-key\ntitle user@host: ~/project\nprint titled\\n\nread-key\nexit 0\n"));
    run(&e, &format!("{OPEN_CHAT}{}{WAIT_READY}chat-term-send x\nwait-for 20000 /chat/terminal/screen contains \"titled\"\nchat-term-send y\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n", open_terminal()));
    let titles = index_titles(&e);
    assert!(!titles.is_empty() && titles.iter().all(|t| t == "ferrum-fake-term-agent \u{2014} Terminal"), "{titles:?}");
    assert!(!index_of(&e).to_string().contains("user@host"), "the shell's title reached the index");
}

#[test]
fn a_shells_title_flood_in_a_hidden_chat_costs_no_wake_even_with_a_list_shown() {
    let e = shell_env();
    let (d0, d1) = (e.dir.path().join("d0.json"), e.dir.path().join("d1.json"));
    set_script(&e, &format!("{READY}read-key\nflood 500 title t\nprint flooded\\n\nread-key\n"));
    let st = run(
        &e,
        &format!(
            "{OPEN_CHAT}{}{WAIT_READY}{HISTORY_TAB}wait-for 20000 /agent/terminal/chats/0/visibility == \"Hidden\"\nwait 500\nsettle\ndump-state {}\nchat-term-send k\nwait 1500\nsettle\ndump-state {}\n",
            open_terminal(),
            d0.display(),
            d1.display()
        ),
    );
    let (a, b) = (chats(&read_json(&d0))[0]["wakes"].as_u64().unwrap(), chats(&read_json(&d1))[0]["wakes"].as_u64().unwrap());
    assert_eq!(b, a, "500 titles of a hidden chat woke the window with a list shown");
    assert_eq!(chats(&st)[0]["title"], Value::Null);
}

#[test]
fn the_strip_the_banner_and_the_page_use_the_new_words() {
    let e = shell_env();
    set_script(&e, &format!("{READY}read-key\nexit 3\n"));
    let st = run(&e, &format!("{OPEN_CHAT}{}{WAIT_READY}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n", open_terminal()));
    let t = &st["chat"]["terminal"];
    assert_eq!(t["strip"]["text"], SHELL_STRIP, "{t}");
    assert_eq!(t["banner"]["text"], "The shell exited with code 3.", "{t}");
    assert!(t["banner"]["startAgain"].is_array() && t["banner"]["continue"].is_null(), "Start Again and no Continue: {t}");
    let e = shell_env();
    set_script(&e, &format!("{READY}read-key\nexit 0\n"));
    let st = run(&e, &format!("{OPEN_CHAT}{}{WAIT_READY}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n", open_terminal()));
    assert_eq!(st["chat"]["terminal"]["banner"]["text"], "The shell exited.");
    // the page of a past chat (the next run of Ferrum)
    let st = run(&e, "cmd workbench.action.chat.open\nwait-for 20000 /agent/terminal/chats/0/past == true\nsettle\n");
    let pg = &st["chat"]["terminal"]["page"];
    let lines: Vec<&str> = pg["lines"].as_array().unwrap_or_else(|| panic!("no page: {}", st["chat"]["terminal"])).iter().map(|l| l.as_str().unwrap()).collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].starts_with("Terminal \u{b7} ") && lines[0].ends_with(&format!(" \u{b7} {}", e.ws.display())), "{lines:?}");
    assert_eq!(lines[1], "This terminal chat ended when Ferrum closed. Its screen was not kept.");
    assert!(pg["startAgain"].is_array() && pg["continue"].is_null(), "{pg}");
}

#[test]
fn the_exit_toast_says_terminal_exited_with_the_code() {
    for (steps, want) in [("exit 3", "Terminal exited with code 3"), ("exit 0", "Terminal exited")] {
        let e = shell_env();
        set_script(&e, &format!("{READY}read-key\n{steps}\n"));
        let st = run(&e, &format!("{OPEN_CHAT}{}{WAIT_READY}{BLUR}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n", open_terminal()));
        let all = term_toasts(&st);
        assert_eq!(all.len(), 1, "{}", st["toasts"]);
        assert_eq!(all[0]["message"], want, "{}", all[0]);
    }
}

#[test]
fn turning_it_off_asks_stop_the_running_terminals() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let asked = e.dir.path().join("asked.json");
    let st = run(
        &e,
        &format!(
            "{OPEN_CHAT}{}cmd ferrum.features.disable {{\"id\": \"terminalAgents\"}}\nwait-for 20000 /modal/message contains \"Stop the running terminal\"\nsettle\ndump-state {}\nadvance 500\nclick-at /modal/rects/0\nsettle\nwait-for 20000 /agent/terminal/feature == \"off\"\n",
            open_terminal(),
            asked.display()
        ),
    );
    let a = read_json(&asked);
    assert_eq!(a["modal"]["message"], "Stop the running terminal?");
    assert_eq!(a["modal"]["detail"], "Terminal in chat is being turned off.");
    assert_eq!(a["modal"]["buttons"], json!(["Stop and turn off", "Cancel"]));
    assert_eq!(st["agent"]["terminal"]["counts"]["stops"], 1);
}

// ------------------------------------------------------------------ background jobs die with the chat

/// A background job the test's own shell started (its pid read from the file the shell wrote):
/// ended at the end of the test if it still runs, and only if it is that `sleep 300`.
struct Job(u32);

impl Drop for Job {
    fn drop(&mut self) {
        let cmd = std::fs::read(format!("/proc/{}/cmdline", self.0)).unwrap_or_default();
        if cmd == b"sleep\x00300\x00" {
            // SAFETY: the `sleep 300` this test's own shell started (checked by its command line just now).
            unsafe { libc::kill(self.0 as libc::pid_t, libc::SIGKILL) };
        }
    }
}

/// An interactive `sh` (job control on, so a background job leads its own process group) is the
/// shell; `sleep 300 &` is typed into the chat. Returns the world, the file that holds the job's pid.
fn shell_with_a_job() -> (Env, PathBuf, String) {
    let sh = std::fs::canonicalize("/bin/sh").expect("/bin/sh");
    let e = shell_env_with(json!({"terminal.integrated.shell.linux": sh.to_string_lossy(), "terminal.integrated.shellArgs.linux": ["-i"]}));
    let pidf = e.dir.path().join("job.pid");
    let steps = format!("{OPEN_CHAT}{}chat-term-send sleep 300 & echo $! > {}; echo job-$((1+1))-ok\\n\nwait-for 20000 /chat/terminal/screen contains \"job-2-ok\"\nsettle\n", open_terminal(), pidf.display());
    (e, pidf, steps)
}

fn job_pid(pidf: &Path) -> u32 {
    let text = wait_file(pidf).expect("the shell started its job");
    text.trim().parse().unwrap_or_else(|_| panic!("a pid: {text:?}"))
}

#[test]
fn a_background_job_is_gone_after_the_chat_is_closed() {
    let (e, pidf, steps) = shell_with_a_job();
    let script = format!("{steps}cmd workbench.action.chat.terminal.stop\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nwait 6000\n");
    let (job, over) = std::thread::scope(|s| {
        let h = s.spawn(|| run(&e, &script));
        let job = Job(job_pid(&pidf));
        assert!(!pid_gone(job.0, Duration::from_millis(1)), "the job runs before the chat is closed");
        let gone = pid_gone(job.0, DEADLINE);
        let over = h.is_finished();
        h.join().expect("the run");
        (gone, over)
    });
    assert!(job, "the background job outlived the chat's Stop");
    assert!(!over, "it ended before the window closed: the stop ended it");
}

#[test]
fn a_background_job_is_gone_after_the_window_closes() {
    let (e, pidf, steps) = shell_with_a_job();
    let script = format!("{steps}wait 3000\n");
    let (job, alive) = std::thread::scope(|s| {
        let h = s.spawn(|| run(&e, &script));
        let job = Job(job_pid(&pidf));
        let alive = !pid_gone(job.0, Duration::from_millis(1));
        h.join().expect("the run");
        (job, alive)
    });
    assert!(alive, "the job runs while the window is open");
    assert!(pid_gone(job.0, DEADLINE), "the background job outlived Ferrum's window");
}

// ------------------------------------------------------------------ the title's `<where>` is bounded and revealed

#[test]
fn a_long_or_hidden_shell_name_is_cut_and_revealed_in_the_row_and_the_index() {
    // the shell's file name is the `<where>` on Linux: a link to the fake with a hostile name
    let name = format!("{}\u{202e}evil\u{200b}{}", "a".repeat(70), "b".repeat(100));
    let e = shell_env();
    let link = e.dir.path().join(&name);
    std::os::unix::fs::symlink(FAKE_TERM, &link).unwrap();
    std::fs::write(&e.user, json!({"terminal.integrated.shell.linux": link.to_string_lossy(), "terminal.integrated.shellArgs.linux": [e.fake_script.to_string_lossy()]}).to_string()).unwrap();
    set_script(&e, "read-key\n");
    let st = run(&e, &format!("{OPEN_CHAT}{}{HISTORY_TAB}", open_terminal()));
    let row = &st["chat"]["historyTab"]["rows"][0];
    let title = row["title"].as_str().unwrap_or_default().to_string();
    assert!(title.ends_with("\u{2026} \u{2014} Terminal"), "{title:?}");
    assert_eq!(title.chars().count(), 64 + 1 + " \u{2014} Terminal".chars().count(), "{title:?}");
    assert!(!title.chars().any(|c| c.is_control() || c == '\u{202e}' || c == '\u{200b}'), "{title:?}");
    let ix = index_of(&e);
    assert_eq!(ix["entries"][0]["title"], title.as_str(), "the same string goes to the index");
}

#[test]
fn while_the_shell_is_looked_for_the_line_says_starting_the_shell() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let mid = e.dir.path().join("mid.json");
    let st = run_args(&e, &format!("{OPEN_CHAT}{PICK}wait-for 20000 /agent/terminal/chats/0/resolving == true\nsettle\n{}{START_FAKE}", dump(&mid)), &[], &[("FERRUM_TEST_TERMINAL_RESOLVE_MS", "1500")]);
    let m = read_json(&mid);
    assert_eq!(chats(&m)[0]["stateText"], "Starting the shell\u{2026}", "{}", chats(&m)[0]);
    assert_eq!(chats(&st)[0]["state"], "running");
}

// ---------------------------------------------------------------- the join: the question opens at the menu's control

/// The + of the chat header, then the Terminal row of the real menu (row 0), the question open.
const PLUS_TERMINAL: &str = "click-at /chat/header/newChat\nsettle\nclick-at /dropdown/rows/0/rect\nsettle\n";

fn question_labels(st: &Value) -> Vec<String> {
    st["dropdown"]["rows"].as_array().unwrap_or_else(|| panic!("no menu: {}", st["dropdown"])).iter().map(|r| r["label"].as_str().unwrap().to_string()).collect()
}

/// Terminal from the real menu in a Windows local folder: the question is a menu at the + that was
/// clicked (not the Quick Pick), no row highlighted for a click, no chat until it is answered; a
/// pick starts the chat with the answer.
#[test]
fn the_question_from_the_menu_opens_at_the_plus_and_a_pick_starts_the_chat() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let (a, b) = (e.dir.path().join("a.json"), e.dir.path().join("b.json"));
    let st = run_args(&e, &format!("{OPEN_CHAT}{}{PLUS_TERMINAL}{}click-at /dropdown/rows/1/rect\nwait-for 60000 /agent/terminal/counts/spawns == 1\nsettle\n", dump(&a), dump(&b)), &[], ASK);
    let (a, b) = (read_json(&a), read_json(&b));
    assert_eq!(b["dropdown"]["anchor"], a["chat"]["header"]["newChat"], "at the + that was clicked: {}", b["dropdown"]);
    assert_eq!(question_labels(&b), ["PowerShell", "Command Prompt"]);
    assert!(b["dropdown"]["selected"].is_null(), "a click highlights nothing: {}", b["dropdown"]);
    assert!(b["quickInput"].is_null(), "not the Quick Pick: {}", b["quickInput"]);
    assert!(chats(&b).is_empty(), "no chat before the answer: {}", b["agent"]["terminal"]["chats"]);
    assert_eq!(chats(&st).len(), 1);
    assert_eq!(chats(&st)[0]["shellChoice"], "Command Prompt", "{}", chats(&st)[0]);
    assert_eq!(chats(&st)[0]["state"], "running");
    assert!(st["dropdown"].is_null());
}

/// Escape at the question that the real menu opened: no chat, nothing started.
#[test]
fn escape_at_the_question_from_the_menu_makes_no_chat() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let st = run_args(&e, &format!("{OPEN_CHAT}{PLUS_TERMINAL}key escape\nsettle\nwait 300\nsettle\n"), &[], ASK);
    assert!(st["dropdown"].is_null() && st["quickInput"].is_null());
    assert!(chats(&st).is_empty(), "{}", st["agent"]["terminal"]["chats"]);
    nothing_started(&st);
}

/// The keyboard route: Ctrl+L opens the menu, Down to Terminal, Enter: the question's first row is
/// highlighted, at the same + (the menu was opened there).
#[test]
fn the_keyboard_route_highlights_the_questions_first_row() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let (a, b) = (e.dir.path().join("a.json"), e.dir.path().join("b.json"));
    let st = run_args(&e, &format!("{OPEN_CHAT}{}key ctrl+l\nsettle\nkey down\nkey enter\nsettle\n{}key enter\nwait-for 60000 /agent/terminal/counts/spawns == 1\nsettle\n", dump(&a), dump(&b)), &[], ASK);
    let (a, b) = (read_json(&a), read_json(&b));
    assert_eq!(question_labels(&b), ["PowerShell", "Command Prompt"], "{}", b["dropdown"]);
    assert_eq!(b["dropdown"]["selected"], 0, "the first row is highlighted: {}", b["dropdown"]);
    assert_eq!(b["dropdown"]["anchor"], a["chat"]["header"]["newChat"], "{}", b["dropdown"]);
    assert!(chats(&b).is_empty());
    assert_eq!(chats(&st)[0]["shellChoice"], "PowerShell");
}

/// The question belongs to the + like the menu did: a resize moves it, hiding the chat closes it and
/// nothing is started, no chat is made.
#[test]
fn the_question_follows_the_plus_and_closes_when_the_chat_is_hidden() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let (a, b, c) = (e.dir.path().join("a.json"), e.dir.path().join("b.json"), e.dir.path().join("c.json"));
    let st = run_args(&e, &format!("{OPEN_CHAT}{PLUS_TERMINAL}{}resize 900 520\nsettle\nwait 200\nsettle\n{}cmd workbench.action.chat.close\nsettle\nwait 200\nsettle\n{}", dump(&a), dump(&b), dump(&c)), &[], ASK);
    let (a, b, c) = (read_json(&a), read_json(&b), read_json(&c));
    assert_ne!(a["chat"]["header"]["newChat"], b["chat"]["header"]["newChat"], "the resize moved the +");
    assert_eq!(b["dropdown"]["anchor"], b["chat"]["header"]["newChat"], "follows the +: {}", b["dropdown"]);
    assert_eq!(question_labels(&b), ["PowerShell", "Command Prompt"]);
    assert!(c["dropdown"].is_null() && c["quickInput"].is_null(), "closed with its control: {}", c["dropdown"]);
    assert!(chats(&c).is_empty(), "no chat: {}", c["agent"]["terminal"]["chats"]);
    nothing_started(&st);
}

/// Agent Mode: nav New chat, Terminal: the question at the nav button.
#[test]
fn agent_modes_new_chat_asks_the_question_at_the_nav_button() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let (a, b) = (e.dir.path().join("a.json"), e.dir.path().join("b.json"));
    let st = run_args(&e, &format!("settle\n{}click-at /agentMode/nav/newChat\nsettle\nclick-at /dropdown/rows/0/rect\nsettle\n{}", dump(&a), dump(&b)), &["--agent"], ASK);
    let (a, b) = (read_json(&a), read_json(&b));
    assert_eq!(question_labels(&b), ["PowerShell", "Command Prompt"], "{}", b["dropdown"]);
    assert_eq!(b["dropdown"]["anchor"], a["agentMode"]["nav"]["newChat"], "at the nav's New chat: {}", b["dropdown"]);
    assert!(b["quickInput"].is_null());
    assert!(chats(&st).is_empty());
}

/// The Projects page's + closes the page before the pick: the question opens at a control that is
/// still there (the nav's New chat) or the Quick Pick, never a menu that closes on its first frame.
#[test]
fn the_projects_pages_plus_asks_the_question_at_a_live_control() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let page = "cmd ferrum.agentMode.showProjects\nsettle\n";
    let (p, a, b) = (e.dir.path().join("p.json"), e.dir.path().join("a.json"), e.dir.path().join("b.json"));
    let st = run_args(&e, &format!("settle\n{}{page}{}", dump(&a), dump(&p)), &["--agent"], ASK);
    let pg = read_json(&p);
    let i = pg["agentMode"]["projects"]["rows"].as_array().and_then(|r| r.iter().position(|r| r["newChat"].is_array() || r["key"].is_string())).unwrap_or_else(|| panic!("{}", pg["agentMode"]["projects"]));
    let _ = st;
    let hover = format!("move 700 500\nwait 50\nmove-to /agentMode/projects/rows/{i}/rect\nwait 100\nsettle\n");
    let steps = format!("settle\n{page}{hover}click-at /agentMode/projects/rows/{i}/newChat\nsettle\nclick-at /dropdown/rows/0/rect\nsettle\nwait 200\nsettle\n{}", dump(&b));
    let st = run_args(&e, &steps, &["--agent"], ASK);
    let b = read_json(&b);
    let a = read_json(&a);
    assert_ne!(b["agentMode"]["page"], "projects", "the page gave way: {}", b["agentMode"]["page"]);
    // the nav is shown in Agent Mode: the question is anchored at its New chat, not the Quick Pick
    assert_eq!(question_labels(&b), ["PowerShell", "Command Prompt"], "{}", b["dropdown"]);
    assert_eq!(b["dropdown"]["anchor"], a["agentMode"]["nav"]["newChat"], "at a control that is on screen: {}", b["dropdown"]);
    assert!(b["quickInput"].is_null(), "{}", b["quickInput"]);
    let _ = &st;
    assert!(chats(&b).is_empty(), "no chat before the answer");
}

/// A start that is refused asks nothing: with eight shells running, Terminal from the real menu
/// makes the chat that says the limit, no question.
#[test]
fn a_refusal_from_the_menu_asks_nothing_and_says_why() {
    let e = shell_env();
    let mut steps = String::from(OPEN_CHAT);
    for i in 1..=8 {
        steps.push_str(&format!("{ASK_AND_PICK_FIRST}wait-for 60000 /agent/terminal/counts/spawns == {i}\n"));
    }
    steps.push_str(&format!("{PLUS_TERMINAL}wait-for 20000 /agent/terminal/chats/8/state == \"ended\"\nsettle\n"));
    let st = run_args(&e, &steps, &[], ASK);
    assert!(st["dropdown"].is_null() && st["quickInput"].is_null(), "no question: {}", st["dropdown"]);
    assert_eq!(chats(&st)[8]["error"], LIMIT_TEXT);
    no_modal(&st, "after the refusal");
}

/// The row menu of a running Terminal chat says "Stop Terminal" (an old definition's row keeps
/// "Stop Terminal Agent"), and it stops that chat.
#[test]
fn the_row_menu_of_the_terminal_entry_says_stop_terminal() {
    let e = shell_env();
    set_script(&e, "read-key\n");
    let m = e.dir.path().join("menu.json");
    let st = run_agent_mode(&e, &format!("settle\n{}wait-for 20000 /agentMode/nav/totalRows == 1\nsettle\nrclick-at /agentMode/nav/sections/0/rows/0/rect\nsettle\n{}", open_terminal(), dump(&m)));
    let menu: Vec<String> = read_json(&m)["contextMenu"].as_array().unwrap_or_else(|| panic!("no menu")).iter().map(|v| v.as_str().unwrap_or("").to_string()).collect();
    assert_eq!(menu.last().map(String::as_str), Some("Stop Terminal"), "{menu:?}");
    assert!(!menu.iter().any(|x| x == "Stop Terminal Agent"), "{menu:?}");
    let _ = st;
}

// ---------------------------------------------------------------- old rows in a release-like run

/// An index with one past chat of an old definition (`term:old`) in this world's folder, open there.
fn write_old_row(e: &Env, id: &str) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let key = e.ws.to_string_lossy().into_owned();
    let ix = json!({"version": 1, "entries": [{"folder": key, "agent": "term:old", "agentName": "Old CLI", "id": id, "title": "old", "created": now, "updated": now}], "open": {key: ["term:old", id]}});
    std::fs::write(e.state.join("chat-history.json"), ix.to_string()).unwrap();
}

#[test]
fn an_old_row_in_a_release_like_run_says_nothing_of_the_old_setting() {
    let e = shell_env();
    let id = "t-00000000000000d1";
    write_old_row(&e, id);
    let page = e.dir.path().join("page.json");
    let st = run_args(&e, &format!("cmd workbench.action.chat.open\nwait-for 20000 /agent/terminal/chats/0/past == true\nsettle\n{}click-at /chat/terminal/strip/learnMore\nsettle\n", dump(&page)), &[], &[RELEASE_LIKE]);
    let text = st["active"]["text"].as_str().unwrap_or_default();
    assert!(text.starts_with("About Terminal in chat"), "{text}");
    assert!(!text.contains("terminalAgents") && !text.contains("you named"), "the old page: {text}");
    let strip = read_json(&page)["chat"]["terminal"]["strip"].to_string();
    assert!(!strip.contains("Terminal agent"), "the old strip words: {strip}");
}

#[test]
fn a_new_chat_of_an_old_id_in_a_release_like_run_makes_nothing() {
    let e = shell_env();
    let out = e.dir.path().join("out.json");
    let st = run_args(&e, &format!("{OPEN_CHAT}cmd workbench.action.chat.newChat {{\"agent\": \"term:old\"}}\nsettle\nwait 300\nsettle\n{}", dump(&out)), &[], &[RELEASE_LIKE]);
    let d = read_json(&out);
    assert_eq!(chats(&d).len(), 0, "{}", d["agent"]["terminal"]);
    assert_eq!(chats(&st).len(), 0);
    assert_eq!(d["dropdown"], Value::Null, "{}", d["dropdown"]);
    assert_eq!(d["toasts"].as_array().map(Vec::len), Some(0), "{}", d["toasts"]);
    assert!(!d.to_string().contains(GONE_TEXT), "an old wording");
}
