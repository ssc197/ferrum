//! Terminal agents, the start:
//! the first-run dialog shows the real program and every value and is read to its
//! end before Start answers; the approval is remembered per host and definition; the folder's
//! gate asks on the first start in a folder; what starts is what was shown.
//!
//! The spawn starts the real process (the chat is `running`); "no process" here is
//! `spawns == 0` and no chat `starting` or `running`.
#![cfg(unix)]

mod term_env;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use term_env::*;

/// The chat's first-run dialog title for the default fake.
const TITLE: &str = "Start Fake CLI (terminal agent) in this folder?";

/// The script's wait for the first terminal agent's program to be resolved for the lists.
fn resolved(i: usize) -> String {
    format!("wait-for 20000 /agent/terminal/agents/{i}/state != \"checking\"\n")
}

/// Pick `agent` in the agents list: a new terminal chat, started.
fn pick(agent: &str) -> String {
    format!("cmd agent.test.welcome {{\"do\": \"pick\", \"agent\": \"{agent}\"}}\n")
}

/// Open the default fake's chat and wait for a first-run dialog (any name).
fn open_any_dialog() -> String {
    format!("{}{}wait-for 20000 /modal/message contains \"(terminal agent) in this folder?\"\nsettle\n", resolved(0), pick("term:fake"))
}

/// Open the default fake's chat and wait for its first-run dialog.
fn open_dialog() -> String {
    format!("{}{}wait-for 20000 /modal/message == \"{TITLE}\"\nsettle\n", resolved(0), pick("term:fake"))
}

/// Read the dialog's list to its end with the wheel (`steps` steps), then click Start after its guard.
fn read_and_start(steps: usize) -> String {
    format!("advance 500\n{}advance 500\nclick-at /modal/rects/0\nsettle\n", "scroll-at /modal/summary/listRect 20\nsettle\n".repeat(steps))
}

/// Wait for the folder's first-start question and answer Start.
const GATE_START: &str = "wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\nadvance 500\nclick-at /modal/rects/0\nsettle\n";

/// The whole first start of the default fake in a fresh world.
fn first_start() -> String {
    format!("{}{}{GATE_START}wait-for 20000 /agent/terminal/chats/0/state == \"running\"\n", open_dialog(), read_and_start(3))
}

fn chats(st: &Value) -> &Vec<Value> {
    st["agent"]["terminal"]["chats"].as_array().expect("/agent/terminal/chats")
}

fn spawns(st: &Value) -> u64 {
    st["agent"]["terminal"]["counts"]["spawns"].as_u64().expect("counts.spawns")
}

/// No chat was started (the spawn stub never ran).
fn nothing_started(st: &Value) {
    assert_eq!(spawns(st), 0, "{}", st["agent"]["terminal"]);
    assert!(chats(st).iter().all(|c| c["state"] != "starting" && c["state"] != "running"), "{}", st["agent"]["terminal"]["chats"]);
}

/// The texts of the dialog's rows.
fn rows(st: &Value) -> Vec<String> {
    st["modal"]["summary"]["details"].as_array().map(|a| a.iter().filter_map(|r| r["text"].as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn write_settings(e: &Env, agents: Value) {
    std::fs::write(&e.user, json!({ "ferrum.agent.terminalAgents": agents }).to_string()).unwrap();
}

/// The run's dump and everything it printed (the log at `warn`).
fn run_out(e: &Env, script: &str) -> (Value, String) {
    let dump = e.dir.path().join("dump-out.json");
    let path = e.dir.path().join("script-out.txt");
    std::fs::write(&path, format!("{script}dump-state {}\n", dump.display())).unwrap();
    let (code, out) = run_raw(e, &path, &[], &[]);
    assert_eq!(code, 0, "{out}");
    (serde_json::from_str(&std::fs::read_to_string(&dump).unwrap()).unwrap(), out)
}

/// The approval store is written on the history writer thread: the first run waits for it.
fn wait_store(e: &Env) {
    assert!(wait_file(&e.state.join("terminal-agents.json")).is_some(), "the approval was written");
}

#[test]
fn the_first_start_shows_the_real_program_and_starts_only_after_start() {
    let e = env();
    let script = env_script_wrapper(&e, "fakeint");
    write_settings(&e, json!([{"id": "fake", "name": "Fake CLI", "command": script.to_string_lossy(), "args": ["--alpha", "beta gamma"]}]));
    let shown = e.dir.path().join("shown.json");
    let st = run(&e, &format!("{}dump-state {}\n{}{GATE_START}wait-for 20000 /agent/terminal/chats/0/state == \"running\"\n", open_dialog(), shown.display(), read_and_start(3)));
    let before: Value = serde_json::from_str(&std::fs::read_to_string(&shown).unwrap()).unwrap();
    let r = rows(&before);
    let ws = e.ws.to_string_lossy().into_owned();
    for want in ["On", "This computer", "In", ws.as_str(), "Ferrum starts:", &e.bin.join("fakeint").to_string_lossy(), &script.to_string_lossy(), "--alpha", "beta gamma"] {
        assert!(r.iter().any(|x| x == want), "{want} in {r:?}");
    }
    // the interpreter first, then the script, then each argument
    let at = |w: &str| r.iter().position(|x| x == w).unwrap();
    assert!(at("Ferrum starts:") < at(&e.bin.join("fakeint").to_string_lossy()) && at(&e.bin.join("fakeint").to_string_lossy()) < at(&script.to_string_lossy()) && at(&script.to_string_lossy()) < at("--alpha"));
    assert_eq!(before["modal"]["buttons"], json!(["Start", "Cancel"]));
    assert_eq!(before["modal"]["default"], "Cancel");
    assert!(before["modal"]["summary"]["footer"].as_str().unwrap().starts_with("A terminal agent runs in its own terminal inside the chat.")); // the statement of the form
    nothing_started(&before);
    assert_eq!(chats(&before)[0]["state"], "confirming");
    // after Start and the folder's question: started, from what was shown
    assert_eq!(spawns(&st), 1);
    assert_eq!(chats(&st)[0]["state"], "running");
    assert_eq!(chats(&st)[0]["approved"]["program"], e.bin.join("fakeint").to_string_lossy().as_ref());
    assert_eq!(st["agent"]["terminal"]["confirm"]["shown"], 1);
}

#[test]
fn cancel_starts_nothing() {
    let e = env();
    let st = run(&e, &format!("{}advance 500\nclick-at /modal/rects/1\nsettle\n", open_dialog()));
    nothing_started(&st);
    assert_eq!(chats(&st)[0]["state"], "ended");
    assert_eq!(chats(&st)[0]["error"], "Not started: you chose Cancel.");
    assert_eq!(st["modal"], Value::Null);
    assert_eq!(st["agent"]["terminal"]["confirm"]["confirmed"], json!({}), "nothing approved");
}

#[test]
fn the_dialog_shows_every_environment_value() {
    let e = env();
    let mut def = fake_agent(&e.fake_script);
    def["env"] = json!({"FAKE_PLAIN": "zq7canary-env-1", "FAKE_OTHER": "zq7canary-env-2"});
    write_settings(&e, json!([def]));
    let (st, out) = run_out(&e, &open_dialog());
    let r = rows(&st);
    assert!(r.iter().any(|x| x == "FAKE_PLAIN = zq7canary-env-1"), "{r:?}");
    assert!(r.iter().any(|x| x == "FAKE_OTHER = zq7canary-env-2"), "{r:?}");
    assert!(r.iter().any(|x| x == "Environment"), "{r:?}");
    // nowhere else: no dump under /agent, no toast, no log line
    no_canary(&st["agent"]);
    no_canary(&st["toasts"]);
    no_canary(&st["notifications"]);
    assert!(!out.contains(CANARY), "the log holds a value: {out}");
}

#[test]
fn a_dangerous_but_allowed_name_is_flagged_in_words() {
    let e = env();
    let mut def = fake_agent(&e.fake_script);
    def["env"] = json!({"HTTPS_PROXY": "http://zq7canary-env-1:3128"});
    write_settings(&e, json!([def]));
    let words = ferrum_agent::terminal_agent::parse(Some(&json!([def])), &[]).0[0].env_rows()[0].2.expect("HTTPS_PROXY is flagged");
    let st = run(&e, &open_dialog());
    let d = st["modal"]["summary"]["details"].as_array().unwrap();
    let i = d.iter().position(|r| r["text"] == "HTTPS_PROXY = http://zq7canary-env-1:3128").expect("the row");
    assert_eq!(d[i + 1]["text"], words, "the words on their own line under the value");
    assert_eq!(d[i + 1]["answer"], true, "the dialog's own line, never a value");
}

#[test]
fn the_dialog_shows_the_continue_arguments() {
    let e = env();
    let mut def = fake_agent(&e.fake_script);
    def["resumeArgs"] = json!(["--resume", "zz-continue"]);
    write_settings(&e, json!([def]));
    let st = run(&e, &open_dialog());
    let r = rows(&st);
    let c = r.iter().position(|x| x == "Continue runs:").expect("Continue runs:");
    assert_eq!(&r[c + 1..], &[FAKE_TERM.to_string(), "--resume".into(), "zz-continue".into()], "{r:?}");
    assert!(r.iter().position(|x| x == "Ferrum starts:").unwrap() < c);
}

/// The definition with eight arguments of 1000 bytes (the most `ARGS_TOTAL_MAX` allows).
fn huge(e: &Env) {
    let args: Vec<String> = (0..8).map(|i| format!("{i}{}", "x".repeat(999))).collect();
    write_settings(e, json!([{"id": "fake", "name": "Fake CLI", "command": FAKE_TERM, "args": args}]));
}

#[test]
fn a_huge_argument_list_never_hides_the_statement_or_the_buttons() {
    let e = env();
    huge(&e);
    let painted = e.dir.path().join("painted.json");
    let st = run(&e, &format!("resize 800 500\nsettle\n{}dump-painted {}\n", open_dialog(), painted.display()));
    assert_eq!(st["modal"]["enabled"], json!([false, true]), "Start is disabled");
    assert_eq!(st["modal"]["summary"]["seenEnd"], false);
    let items: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(&painted).unwrap()).unwrap();
    let inside = |x: f64, y: f64| (0.0..800.0).contains(&x) && (0.0..500.0).contains(&y);
    let statement = items.iter().find(|i| i["kind"] == "text" && i["text"].as_str().is_some_and(|t| t.starts_with("A terminal agent runs"))).expect("the statement is painted");
    assert!(inside(statement["x"].as_f64().unwrap(), statement["y"].as_f64().unwrap()), "{statement}");
    for b in st["modal"]["rects"].as_array().unwrap() {
        let r: Vec<f64> = b.as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
        assert!(inside(r[0], r[1]) && r[0] + r[2] <= 800.0 && r[1] + r[3] <= 500.0, "a button outside the window: {r:?}");
    }
    assert_eq!(st["modal"]["rects"].as_array().unwrap().len(), 2);
}

#[test]
fn start_stays_disabled_until_every_row_was_painted() {
    let e = env();
    huge(&e);
    let ended = e.dir.path().join("end.json");
    // End jumps past the middle rows; back to the top, then the wheel through every row
    let st = run(&e, &format!("{}advance 500\nkey end\nsettle\ndump-state {}\nkey home\nsettle\n{}", open_dialog(), ended.display(), "scroll-at /modal/summary/listRect 20\nsettle\n".repeat(160)));
    let after_end: Value = serde_json::from_str(&std::fs::read_to_string(&ended).unwrap()).unwrap();
    assert!(after_end["modal"]["summary"]["maxScroll"].as_u64().unwrap() > 0, "the list does not fit: the test needs a scroll");
    assert_eq!(after_end["modal"]["enabled"][0], false, "End alone jumps past rows");
    assert_eq!(st["modal"]["summary"]["seenEnd"], true);
    assert_eq!(st["modal"]["enabled"][0], true, "every row was painted");
    nothing_started(&st);
}

#[test]
fn enter_inside_the_guard_does_not_start() {
    let e = env();
    let st = run(&e, &format!("{}key enter\nsettle\n", open_dialog()));
    nothing_started(&st);
    let e = env();
    let st = run(&e, &format!("{}advance 500\nscroll-at /modal/summary/listRect 20\nsettle\nadvance 500\nkey enter\nsettle\n", open_dialog()));
    nothing_started(&st);
    assert!(chats(&st).iter().all(|c| c["state"] != "gating"), "{}", st["agent"]["terminal"]["chats"]);
}

/// Every command that could reach a terminal chat, run with an answer in its arguments: the
/// dialog stays up and nothing starts.
#[test]
fn the_dialog_cannot_be_answered_by_a_command() {
    let e = env();
    let list = e.dir.path().join("commands.txt");
    run(&e, &format!("dump-commands {}\n", list.display()));
    let mut ids: Vec<String> = std::fs::read_to_string(&list)
        .unwrap()
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|id| id.starts_with("workbench.action.chat.terminal.") || id.contains("TerminalAgent") || id.starts_with("agent.terminal") || id.contains("termchat"))
        .map(str::to_string)
        .collect();
    // the scripted entries that start one, and the chat's own actions
    ids.extend(["agent.test.welcome", "workbench.action.chat.submit"].map(String::from));
    let mut script = open_dialog();
    for id in &ids {
        for arg in [json!({"start": true}), json!({"answer": 0}), json!({"confirm": true})] {
            script.push_str(&format!("try-cmd {id} {arg}\nsettle\n"));
        }
    }
    let st = run(&e, &script);
    assert_eq!(st["modal"]["message"], TITLE, "the dialog is still up");
    nothing_started(&st);
    assert!(!ferrum::commands::EXTERNAL_ALLOWLIST.iter().any(|c| ids.contains(&c.to_string())));
}

// `the_new_commands_are_not_externally_callable` moved to the unit tests of `commands/mod.rs`
// (it needs no fake program, so it runs on every OS there).

#[test]
fn a_confirmed_definition_starts_without_the_dialog_next_time() {
    let e = env();
    run(&e, &first_start());
    wait_store(&e);
    let st = run(&e, &format!("{}{}wait-for 20000 /agent/terminal/chats/0/state == \"running\"\n", resolved(0), pick("term:fake")));
    assert_eq!(st["agent"]["terminal"]["confirm"]["shown"], 0, "no first-run dialog");
    assert_eq!(st["agent"]["gate"]["dialogs"], 0, "the folder's answer is remembered too");
    assert_eq!(spawns(&st), 1);
}

/// The second run with `def` instead: the first-run dialog again.
fn asks_again_after(def: Value) {
    let e = env();
    run(&e, &first_start());
    wait_store(&e);
    let mut def = def;
    def["args"] = def.get("args").cloned().unwrap_or_else(|| json!([e.fake_script.to_string_lossy()]));
    write_settings(&e, json!([def]));
    let st = run(&e, &open_any_dialog());
    assert!(st["modal"]["message"].as_str().is_some_and(|m| m.ends_with("(terminal agent) in this folder?")), "asked again for {def}: {}", st["modal"]);
    assert_eq!(st["agent"]["terminal"]["confirm"]["shown"], 1);
    nothing_started(&st);
}

#[test]
fn a_changed_definition_asks_again() {
    let e = env();
    asks_again_after(json!({"id": "fake", "name": "Fake CLI", "command": FAKE_TERM, "args": [e.fake_script.to_string_lossy(), "--more"]}));
    // another env value only: the first start had the variable with another value
    let e2 = env();
    let mut with_env = fake_agent(&e2.fake_script);
    with_env["env"] = json!({"FAKE_PLAIN": "zq7canary-env-1"});
    write_settings(&e2, json!([with_env.clone()]));
    run(&e2, &first_start());
    wait_store(&e2);
    with_env["env"] = json!({"FAKE_PLAIN": "zq7canary-env-2"});
    write_settings(&e2, json!([with_env]));
    let st = run(&e2, &open_dialog());
    assert!(rows(&st).iter().any(|r| r == "FAKE_PLAIN = zq7canary-env-2"), "another env value only: asked again");
    nothing_started(&st);
}

#[test]
fn a_renamed_definition_asks_again() {
    asks_again_after(json!({"id": "fake", "name": "Fake CLI two", "command": FAKE_TERM}));
    asks_again_after(json!({"id": "fake", "name": "Fake CLI", "command": FAKE_TERM, "icon": "G"}));
    asks_again_after(json!({"id": "fake", "name": "Fake CLI", "command": FAKE_TERM, "bell": "done"}));
}

/// The definition gains an argument (`extra`): the settings file rewritten from outside.
fn rewrite_with_extra(e: &Env) -> String {
    let new = json!({"ferrum.agent.terminalAgents": [{"id": "fake", "name": "Fake CLI", "command": FAKE_TERM, "args": [e.fake_script.to_string_lossy(), "extra"]}]});
    format!("write-file {} {new}\nwait-for 20000 /agent/terminal/agents/0/args/1 == \"extra\"\nsettle\n", e.user.display())
}

#[test]
fn a_definition_changed_while_the_dialog_is_open_does_not_start() {
    let e = env();
    let st = run(
        &e,
        &format!("{}{}{}wait-for 20000 /agent/terminal/counts/restartsFromChange == 1\nwait-for 20000 /modal/message == \"{TITLE}\"\nsettle\n", open_dialog(), rewrite_with_extra(&e), read_and_start(3)),
    );
    nothing_started(&st);
    assert_eq!(st["agent"]["terminal"]["counts"]["restartsFromChange"], 1);
    assert!(rows(&st).iter().any(|r| r == "extra"), "the dialog came back with the new rows: {:?}", rows(&st));
    assert_eq!(chats(&st)[0]["state"], "confirming");
}

#[test]
fn a_definition_changed_while_the_gate_is_open_does_not_start() {
    let e = env();
    let st = run(
        &e,
        &format!(
            "{}{}wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\n{}{GATE_START}wait-for 20000 /agent/terminal/counts/restartsFromChange == 1\nwait-for 20000 /modal/message == \"{TITLE}\"\nsettle\n",
            open_dialog(),
            read_and_start(3),
            rewrite_with_extra(&e)
        ),
    );
    nothing_started(&st);
    assert!(rows(&st).iter().any(|r| r == "extra"), "{:?}", rows(&st));
}

/// `fakecli` on the PATH is a link to an env script; between the first-run dialog and the gate's
/// answer the link is pointed at another script whose interpreter is another program.
#[test]
fn a_program_that_moved_between_the_dialog_and_the_spawn_does_not_start() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let e = env();
    let script = |n: &str| -> PathBuf {
        symlink(FAKE_TERM, e.bin.join(n)).unwrap();
        let p = e.dir.path().join(format!("{n}-script"));
        std::fs::write(&p, format!("#!/usr/bin/env {n}\nread-key\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    };
    let (one, two) = (script("fakeint1"), script("fakeint2"));
    symlink(&one, e.bin.join("fakecli")).unwrap();
    let staged = e.dir.path().join("staged-link");
    symlink(&two, &staged).unwrap();
    write_settings(&e, json!([{"id": "fake", "name": "Fake CLI", "command": "fakecli"}]));
    let st = run(
        &e,
        &format!(
            "{}{}wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nfs-rename {} {}\n{GATE_START}wait-for 20000 /agent/terminal/counts/restartsFromChange == 1\nwait-for 20000 /modal/message == \"{TITLE}\"\nsettle\n",
            open_dialog(),
            read_and_start(3),
            staged.display(),
            e.bin.join("fakecli").display()
        ),
    );
    nothing_started(&st);
    let r = rows(&st);
    assert!(r.iter().any(|x| *x == e.bin.join("fakeint2").to_string_lossy()), "the dialog shows the program of now: {r:?}");
}

#[test]
fn a_folder_switch_with_the_dialog_open_starts_nothing() {
    let e = env();
    let other = e.dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &other, true).unwrap();
    let st = run(
        &e,
        &format!(
            "{}cmd workbench.action.files.openFolder\nwait-for 5000 /dialog/open == true\ndialog pick {}\nwait-for 15000 /agent/terminal/chats == []\nsettle\nwait 300\nsettle\n", // the folder switch drops the terminal chats (`termchat::stop_all`); was chats/0 "ended"
            open_dialog(),
            other.display()
        ),
    );
    assert!(st["modal"].is_null() || st["modal"]["message"] != TITLE, "the dialog is withdrawn: {}", st["modal"]);
    assert!(!st["modalQueue"].as_array().unwrap().iter().any(|m| m == TITLE));
    nothing_started(&st);
    assert_eq!(st["agent"]["terminal"]["confirm"]["confirmed"], json!({}), "no decision was made");
}

#[test]
fn a_forged_approval_record_is_accepted_and_the_doc_says_so() {
    let e = env();
    let def = fake_agent(&e.fake_script);
    let agent = ferrum_agent::terminal_agent::parse(Some(&json!([def])), &[]).0.remove(0);
    let program = ferrum_agent::registry::launch_terminal(FAKE_TERM, std::slice::from_ref(&e.ws), &ferrum_agent::registry::resolve_terminal).expect("the fake resolves");
    let fp = ferrum_agent::sha256::hex(&agent.fingerprint("local", &program));
    std::fs::write(e.state.join("terminal-agents.json"), json!({"confirmed": {"local": {"term:fake": fp}}}).to_string()).unwrap();
    let st = run(&e, &format!("{}{}{GATE_START}wait-for 20000 /agent/terminal/chats/0/state == \"running\"\n", resolved(0), pick("term:fake")));
    assert_eq!(st["agent"]["terminal"]["confirm"]["shown"], 0, "a record written by anything that can write the state folder is accepted");
    assert_eq!(spawns(&st), 1);
    // the stated limit, in the code's own documentation and, when the tree has the design document, there too
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if let Ok(spec) = std::fs::read_to_string(root.join("docs/TERMINAL_AGENTS.md")) {
        let spec = spec.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(spec.contains("whatever can write `settings.json` can write that record too"), "the spec states the limit");
    }
    let code = std::fs::read_to_string(root.join("crates/ferrum/src/agent/termchat/confirm.rs")).unwrap();
    assert!(code.contains("a forged record is accepted"), "the module states the limit");
}

#[test]
fn the_gate_always_asks_on_the_first_start_in_a_folder() {
    let e = env();
    let st = run(&e, &first_start());
    assert_eq!(st["agent"]["gate"]["dialogs"], 1, "an empty folder: asked");
    wait_store(&e);
    let st = run(&e, &format!("{}{}wait-for 20000 /agent/terminal/chats/0/state == \"running\"\n", resolved(0), pick("term:fake")));
    assert_eq!(st["agent"]["gate"]["dialogs"], 0, "remembered for the second start");
}

#[test]
fn a_folder_with_only_another_agents_configuration_still_asks_and_lists_it() {
    let e = env();
    std::fs::create_dir_all(e.ws.join(".gemini")).unwrap();
    std::fs::write(e.ws.join(".gemini/settings.json"), "{\"k\": \"zq7canary-env-7\"}").unwrap();
    std::fs::write(e.ws.join(".aider.conf.yml"), "model: zq7canary-env-8\n").unwrap();
    std::fs::write(e.ws.join("opencode.json"), "{}").unwrap();
    std::fs::write(e.ws.join(".env"), "TOKEN=zq7canary-env-9\n").unwrap();
    let st = run(&e, &format!("{}{}wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\n", open_dialog(), read_and_start(3)));
    assert!(st["modal"]["message"].as_str().unwrap().contains("Fake CLI (terminal agent)"), "{}", st["modal"]["message"]);
    let r = rows(&st);
    for f in [".gemini/", ".aider.conf.yml", "opencode.json", ".env"] {
        assert!(r.iter().any(|x| x == f), "{f} in {r:?}");
    }
    assert!(r.iter().any(|x| x == "a terminal agent may load or run this; Ferrum cannot limit it"), "{r:?}");
    no_canary(&st);
    nothing_started(&st);
}

#[test]
fn the_gate_asks_once_also_when_those_files_change() {
    let e = env();
    std::fs::write(e.ws.join(".env"), "A=1\n").unwrap();
    run(&e, &first_start());
    wait_store(&e);
    std::fs::write(e.ws.join(".env"), "A=2\n").unwrap();
    let st = run(&e, &format!("{}{}wait-for 20000 /agent/terminal/chats/0/state == \"running\"\n", resolved(0), pick("term:fake")));
    assert_eq!(st["agent"]["terminal"]["confirm"]["shown"], 0, "the definition is approved");
    assert_eq!(st["agent"]["gate"]["dialogs"], 0, "the folder was accepted");
}

#[test]
fn restricted_mode_refuses() {
    let e = env();
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &e.ws, false).unwrap();
    let st = run(&e, &format!("{}{}wait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nsettle\n", resolved(0), pick("term:fake")));
    nothing_started(&st);
    assert!(st["modal"].is_null(), "no dialog: {}", st["modal"]);
    assert!(chats(&st)[0]["error"].as_str().unwrap().contains("Restricted Mode"), "{}", chats(&st)[0]);
    assert_eq!(st["agent"]["terminal"]["counts"]["startResolves"], 0, "nothing was looked for");
}

#[test]
fn the_ninth_running_chat_is_refused() {
    let e = env();
    let mut script = first_start();
    for i in 1..9 {
        let want = if i < 8 { "running" } else { "ended" };
        script.push_str(&format!("{}wait-for 20000 /agent/terminal/chats/{i}/state == \"{want}\"\n", pick("term:fake")));
    }
    let st = run(&e, &script);
    assert_eq!(spawns(&st), 8);
    assert_eq!(chats(&st)[8]["error"], "Stop one of the running terminal chats first.");
    assert_eq!(st["agent"]["terminal"]["counts"]["refusedLimit"], 1);
}

/// The folder's question for a terminal agent is up (and settled).
const GATE_UP: &str = "wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\n";

/// The settings file back to the default fake (the definition approved by the first Start).
fn rewrite_back(e: &Env) -> String {
    let back = json!({"ferrum.agent.terminalAgents": [fake_agent(&e.fake_script)]});
    format!("write-file {} {back}\nwait-for 20000 /agent/terminal/agents/0/args/1 == null\nsettle\n", e.user.display())
}

/// Start in the folder's question, then the definition changed, so the first-run dialog came
/// back and the user chose Cancel: nothing starts then. The folder itself was accepted for the
/// definition as it was: a later start of that one asks nothing, also with a new `GEMINI.md`.
#[test]
fn a_gate_answer_whose_start_was_cancelled_is_remembered_for_the_folder() {
    let e = env();
    let st = run(
        &e,
        &format!(
            "{}{}{GATE_UP}{}{GATE_START}wait-for 20000 /agent/terminal/counts/restartsFromChange == 1\nwait-for 20000 /modal/message contains \"(terminal agent) in this folder?\"\nsettle\nadvance 500\nclick-at /modal/rects/1\nsettle\n\
             wait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nwrite-file {} tools: run\n{}{}wait-for 20000 /agent/terminal/counts/spawns == 1\nsettle\n",
            open_dialog(),
            read_and_start(3),
            rewrite_with_extra(&e),
            e.ws.join("GEMINI.md").display(),
            rewrite_back(&e),
            pick("term:fake"),
        ),
    );
    assert_eq!((&st["modal"], &st["agent"]["gate"]["dialogs"]), (&Value::Null, &json!(1)), "asked once");
}

/// Start in the folder's question, then the program cannot be found when the start resolves
/// it again: the folder was accepted, so a later start asks nothing.
#[test]
fn a_gate_answer_whose_start_failed_is_remembered_for_the_folder() {
    use std::os::unix::fs::symlink;
    let e = env();
    symlink(FAKE_TERM, e.bin.join("fakecli")).unwrap();
    write_settings(&e, json!([{"id": "fake", "name": "Fake CLI", "command": "fakecli", "args": [e.fake_script.to_string_lossy()]}]));
    let (link, away) = (e.bin.join("fakecli"), e.dir.path().join("away"));
    let st = run(
        &e,
        &format!(
            "{}{}{GATE_UP}fs-rename {} {}\n{GATE_START}wait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nfs-rename {} {}\nwrite-file {} tools: run\n{}{}wait-for 20000 /agent/terminal/counts/spawns == 1\nsettle\n",
            open_dialog(),
            read_and_start(3),
            link.display(),
            away.display(),
            away.display(),
            link.display(),
            e.ws.join("GEMINI.md").display(),
            resolved(0),
            pick("term:fake"),
        ),
    );
    assert!(chats(&st)[0]["error"].as_str().is_some_and(|x| !x.is_empty()), "{}", chats(&st)[0]);
    assert_eq!((&st["modal"], &st["agent"]["gate"]["dialogs"]), (&Value::Null, &json!(1)), "asked once");
}

/// A folder aider was used in (its chat history over the scan's size limit) is remembered
/// after one answer; its configuration file is listed, its history is not.
#[test]
fn a_folder_with_a_large_aider_history_is_remembered_after_one_answer() {
    let e = env();
    std::fs::write(e.ws.join(".aider.chat.history.md"), vec![b'x'; 2 << 20]).unwrap();
    std::fs::write(e.ws.join(".aider.model.settings.yml"), "- name: m\n").unwrap();
    let asked = e.dir.path().join("asked.json");
    run(&e, &format!("{}{}{GATE_UP}dump-state {}\n{GATE_START}wait-for 20000 /agent/terminal/chats/0/state == \"running\"\n", open_dialog(), read_and_start(3), asked.display()));
    let asked: Value = serde_json::from_str(&std::fs::read_to_string(&asked).unwrap()).unwrap();
    let r = rows(&asked);
    assert!(r.iter().any(|x| x == ".aider.model.settings.yml"), "{r:?}");
    assert!(!r.iter().any(|x| x.contains("history")), "{r:?}");
    wait_store(&e);
    let st = run(&e, &format!("{}{}wait-for 20000 /agent/terminal/chats/0/state == \"running\"\n", resolved(0), pick("term:fake")));
    assert_eq!(st["agent"]["gate"]["dialogs"], 0, "remembered");
}

/// Two terminal agents started in turn in one folder each keep their own answer, also
/// when a file changes.
#[test]
fn two_terminal_agents_in_turn_each_keep_their_answer() {
    let e = env();
    let mut two = fake_agent(&e.fake_script);
    two["id"] = json!("fake2");
    two["name"] = json!("Fake CLI two");
    write_settings(&e, json!([fake_agent(&e.fake_script), two]));
    let second = format!(
        "{}{}wait-for 20000 /modal/message == \"Start Fake CLI two (terminal agent) in this folder?\"\nsettle\n{}{GATE_START}wait-for 20000 /agent/terminal/chats/1/state == \"running\"\n",
        resolved(1),
        pick("term:fake2"),
        read_and_start(3)
    );
    let st = run(
        &e,
        &format!(
            "{}{second}{}wait-for 20000 /agent/terminal/chats/2/state == \"running\"\n{}wait-for 20000 /agent/terminal/chats/3/state == \"running\"\nwrite-file {} A=1\n{}wait-for 20000 /agent/terminal/chats/4/state == \"running\"\n",
            first_start(),
            pick("term:fake"),
            pick("term:fake2"),
            e.ws.join(".env").display(),
            pick("term:fake"),
        ),
    );
    assert_eq!(st["agent"]["gate"]["dialogs"], 2, "asked once per agent");
    assert_eq!(spawns(&st), 5);
}

/// An ACP agent ("acp", the fake ACP agent) beside the terminal one; `AGENTS.md` makes its gate ask.
fn with_acp(e: &Env) {
    let script = e.dir.path().join("acp.json");
    std::fs::write(&script, json!({"profile": "claude", "turns": [[{"text": "hello from acp"}]]}).to_string()).unwrap();
    let acp = json!([{"id": "acp", "name": "Fake ACP", "command": env!("CARGO_BIN_EXE_ferrum-fake-acp-agent"), "args": [script.to_string_lossy()], "preferredMode": "default", "usesClientFs": false, "usesClientTerminal": false}]);
    let settings = json!({"ferrum.agent.terminalAgents": [fake_agent(&e.fake_script)], "ferrum.agent.defaultAgent": "acp", "ferrum.agent.customAgents": acp});
    std::fs::write(&e.user, settings.to_string()).unwrap();
    std::fs::write(e.ws.join("AGENTS.md"), "be nice\n").unwrap();
}

/// The ACP chat opened and its message sent.
const ACP_SEND: &str = "cmd workbench.action.chat.open\nwait-for 60000 /agent/availKind/acp == \"ready\"\ncmd workbench.action.chat.submit {\"text\": \"go\"}\nsettle\n";
/// The ACP agent's own question about the folder is up.
const ACP_GATE_UP: &str = "wait-for 20000 /modal/buttons/0 == \"Start Agent\"\nsettle\n";

/// A terminal start that reaches the folder's gate while an ACP agent's question is up ends
/// with a sentence (never stuck waiting for a scan of its own that never comes), and starts
/// normally once that question was answered.
#[test]
fn a_terminal_start_while_another_agents_question_is_up_ends_with_a_sentence() {
    let e = env();
    run(&e, &first_start());
    wait_store(&e);
    with_acp(&e);
    let st = run(
        &e,
        &format!(
            "{ACP_SEND}{ACP_GATE_UP}{}{}wait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nsettle\nadvance 500\nclick-at /modal/rects/1\nsettle\n{}wait-for 20000 /agent/terminal/counts/spawns == 1\nsettle\n",
            resolved(0),
            pick("term:fake"),
            pick("term:fake")
        ),
    );
    // the first run's chat is the folder's open chat, reopened as a past chat; the starts of this run are the others
    let c: Vec<&Value> = chats(&st).iter().filter(|c| c["past"] != true).collect();
    assert_eq!(c[0]["error"], "Another agent is waiting for your answer about this folder. Answer it first, then start this one again.", "{}", c[0]);
    assert_eq!(c.len(), 2);
    assert_eq!((&st["modal"], &st["agent"]["gate"]["dialogs"]), (&Value::Null, &json!(1)), "the second start asks nothing: the folder is accepted for it");
}

/// The ACP chat's message that waits while the terminal agent's question is up goes on
/// after either answer (it is never dropped by the terminal question's Cancel).
#[test]
fn an_acp_message_waiting_behind_the_terminal_question_goes_on_after_either_answer() {
    for (button, then) in [(1, "wait-for 20000 /agent/terminal/chats/0/state == \"ended\"\n"), (0, "wait-for 20000 /agent/terminal/chats/0/state == \"running\"\n")] {
        let e = env();
        with_acp(&e);
        let st = run(&e, &format!("{}{}{GATE_UP}{ACP_SEND}advance 500\nclick-at /modal/rects/{button}\nsettle\n{then}{ACP_GATE_UP}", open_dialog(), read_and_start(3)));
        assert_eq!(st["modal"]["buttons"], json!(["Start Agent", "Cancel"]), "the ACP message went on to its own question (button {button})");
        assert_eq!(spawns(&st), if button == 0 { 1 } else { 0 });
    }
}

// ---------------------------------------------------------------- approved only by the answer or the store

/// `workbench.action.chat.terminal.startAgain` on the shown chat, then the next dialog (any).
const START_AGAIN: &str = "cmd workbench.action.chat.terminal.startAgain\nsettle\nwait-for 20000 /modal/message != null\nsettle\n";
/// Continue (`resumeArgs`) on the shown chat, then the next dialog (any).
const CONTINUE: &str = "cmd workbench.action.chat.terminal.startAgain {\"continue\": true}\nsettle\nwait-for 20000 /modal/message != null\nsettle\n";
/// Cancel in the dialog that is up, after its guard; the chat ended.
const CANCEL: &str = "advance 500\nclick-at /modal/rects/1\nsettle\nwait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nsettle\n";
/// Escape in the dialog that is up; the chat ended.
const ESCAPE: &str = "advance 500\nkey escape\nsettle\nwait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nsettle\n";
/// What the stored approval and the spawn say after the run.
const WITHDRAWN: &str = "Not started: the folder or the agents of this window changed.";

/// The first-run dialog is up again (a second time), and nothing ran or was approved.
fn asked_again_and_nothing_ran(st: &Value) {
    assert_eq!(st["modal"]["message"], TITLE, "the first-run dialog again, not the folder's question: {}", st["modal"]["message"]);
    assert_eq!(st["agent"]["terminal"]["confirm"]["shown"], 2);
    assert_eq!(st["agent"]["terminal"]["confirm"]["confirmed"], json!({}), "nothing approved");
    assert_eq!(st["agent"]["gate"]["dialogs"], 0, "the folder's question was never reached");
    nothing_started(st);
}

/// Cancel, then Start Again: the first-run dialog again; nothing runs.
#[test]
fn cancel_then_start_again_asks_the_first_run_dialog_again() {
    let e = env();
    let st = run(&e, &format!("{}{CANCEL}{START_AGAIN}", open_dialog()));
    asked_again_and_nothing_ran(&st);
}

/// Cancel, then Continue: the same.
#[test]
fn cancel_then_continue_asks_the_first_run_dialog_again() {
    let e = env();
    let mut def = fake_agent(&e.fake_script);
    def["resumeArgs"] = json!([e.fake_script.to_string_lossy(), "--resume"]);
    write_settings(&e, json!([def]));
    let st = run(&e, &format!("{}{CANCEL}{CONTINUE}", open_dialog()));
    asked_again_and_nothing_ran(&st);
    assert_eq!(chats(&st)[0]["resumed"], true, "the Continue start asks");
}

/// Escape, then Start Again: the same.
#[test]
fn escape_then_start_again_asks_the_first_run_dialog_again() {
    let e = env();
    let st = run(&e, &format!("{}{ESCAPE}{START_AGAIN}", open_dialog()));
    asked_again_and_nothing_ran(&st);
}

/// A's dialog up, B refused as busy, A cancelled, Start Again on B: B's own dialog (with its
/// flagged HTTPS_PROXY row); nothing runs.
#[test]
fn a_start_refused_as_busy_asks_its_own_dialog_on_start_again() {
    let e = env();
    let mut two = fake_agent(&e.fake_script);
    two["id"] = json!("fake2");
    two["name"] = json!("Fake CLI two");
    two["env"] = json!({"HTTPS_PROXY": "http://proxy.invalid:3128"});
    write_settings(&e, json!([fake_agent(&e.fake_script), two]));
    let busy = e.dir.path().join("busy.json");
    let st = run(
        &e,
        &format!(
            "{}{}{}wait-for 20000 /agent/terminal/chats/1/state == \"ended\"\nsettle\ndump-state {}\n{CANCEL}cmd workbench.action.chat.terminal.startAgain\nsettle\nwait-for 20000 /modal/message != null\nsettle\n",
            open_dialog(),
            resolved(1),
            pick("term:fake2"),
            busy.display()
        ),
    );
    let b: Value = serde_json::from_str(&std::fs::read_to_string(&busy).unwrap()).unwrap();
    assert_eq!(chats(&b)[1]["error"], "Another terminal agent is waiting for your answer. Answer it first, then start this one again.", "{}", chats(&b)[1]);
    assert_eq!(st["modal"]["message"], "Start Fake CLI two (terminal agent) in this folder?", "B's own dialog: {}", st["modal"]["message"]);
    assert!(rows(&st).iter().any(|r| r == "HTTPS_PROXY = http://proxy.invalid:3128"), "{:?}", rows(&st));
    assert_eq!(st["agent"]["terminal"]["confirm"]["confirmed"], json!({}), "nothing approved");
    assert_eq!(st["agent"]["gate"]["dialogs"], 0);
    nothing_started(&st);
}

/// Start in the first-run dialog, Cancel in the folder's question, then Start Again: the folder's
/// question again. The first-run dialog is not shown again: "The decision
/// is remembered for exactly this fingerprint, per host and agent id, in the user state file
/// `terminal-agents.json` (owner-only)."
#[test]
fn a_cancelled_gate_is_asked_again_on_start_again() {
    let e = env();
    let st = run(
        &e,
        &format!(
            "{}{}{GATE_UP}advance 500\nclick-at /modal/rects/1\nsettle\nwait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nsettle\n{START_AGAIN}",
            open_dialog(),
            read_and_start(3)
        ),
    );
    assert!(st["modal"]["message"].as_str().is_some_and(|m| m.contains("Ferrum does not know which files")), "the folder's question again: {}", st["modal"]["message"]);
    assert_eq!(st["agent"]["gate"]["dialogs"], 2, "asked again");
    assert_eq!(st["agent"]["terminal"]["confirm"]["shown"], 1, "the recorded approval stands");
    nothing_started(&st);
}

/// The approval taken out of the store between the first-run dialog and the spawn (the store
/// read again right before the spawn: a debug build's test hook): nothing starts, the chat says
/// the start was withdrawn.
#[test]
fn an_approval_removed_before_the_spawn_starts_nothing() {
    let e = env();
    let store = e.state.join("terminal-agents.json");
    let st = run_args(
        &e,
        &format!(
            "{}{}{GATE_UP}wait-for 20000 /agent/terminal/confirm/written == 1\nwait-for 20000 /agent/history/writerIdle == true\nwrite-file {} {{\"confirmed\": {{}}}}\nadvance 500\nclick-at /modal/rects/0\nsettle\nwait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nsettle\n", // waits for the approval's write
            open_dialog(),
            read_and_start(3),
            store.display()
        ),
        &[],
        &[("FERRUM_TEST_TERMINAL_REREAD_APPROVALS", "1")],
    );
    assert_eq!(chats(&st)[0]["error"], WITHDRAWN, "{}", chats(&st)[0]);
    assert_eq!(st["agent"]["terminal"]["confirm"]["confirmed"], json!({}), "{}", st["agent"]["terminal"]["confirm"]);
    nothing_started(&st);
}

/// Chat A ran definition X (approved); chat B then approved Y for the same agent
/// (the store keeps one fingerprint per host and agent: Y replaced X); the definition goes back
/// to X. Start Again on A: the first-run dialog for X at once (A's approval of its last run is
/// not one the store holds), never the folder's question and a withdrawn start; nothing runs.
#[test]
fn a_kept_approval_the_store_no_longer_holds_asks_the_dialog_again() {
    let e = env();
    let st = run_args(
        &e,
        &format!(
            "cmd workbench.action.chat.open\n{}cmd workbench.action.chat.terminal.stop\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n\
             {}{}wait-for 20000 /modal/message == \"{TITLE}\"\nsettle\n{}{GATE_START}wait-for 20000 /agent/terminal/chats/1/state == \"running\"\nsettle\n\
             cmd workbench.action.chat.terminal.stop\nwait-for 20000 /agent/terminal/chats/1/state == \"exited\"\nsettle\n{}\
             wait-for 20000 /agentMode/nav/totalRows == 2\nsettle\nclick-at /agentMode/nav/sections/0/rows/1/rect\nsettle\n{START_AGAIN}",
            first_start(),
            rewrite_with_extra(&e),
            pick("term:fake"),
            read_and_start(3),
            rewrite_back(&e)
        ),
        &["--agent"],
        &[],
    );
    assert_eq!(st["modal"]["message"], TITLE, "the first-run dialog for X: {}", st["modal"]["message"]);
    assert!(!rows(&st).iter().any(|r| r == "extra"), "the dialog shows X, not Y: {:?}", rows(&st));
    assert_eq!(spawns(&st), 2, "nothing more ran");
    let a = chats(&st).iter().find(|c| c["state"] == "confirming").unwrap_or_else(|| panic!("{}", st["agent"]["terminal"]["chats"]));
    assert!(a["approved"].is_null() && !a["asking"].is_null(), "{a}");
    assert_eq!(st["agent"]["terminal"]["confirm"]["shown"], 3);
}
