//! Terminal agents: the fake terminal agent and its harness. Later tasks add their suites as `term_agents_*.rs` beside this file; this one
//! holds the smoke test of the fake itself.
#![cfg(unix)]

#[path = "term_env/mod.rs"]
mod term_env;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrum_term::{TermEvent, Terminal, TerminalConfig};
use term_env::*;

/// The watcher a `die_with_parent` terminal starts is this binary run again with
/// `PTYWATCH_ARG`: enter it before the test harness parses the arguments (the same hook as
/// `ferrum-term`'s `parent_death.rs`). Any test here that starts a terminal with
/// `die_with_parent` needs it.
#[cfg(target_os = "linux")]
#[used]
#[unsafe(link_section = ".init_array")]
static PTYWATCH_HOOK: extern "C" fn() = {
    extern "C" fn hook() {
        ferrum_term::ptywatch_main_if_requested();
    }
    hook
};

/// A terminal that is shut down (hangup, then kill) on every exit path of a test.
struct Guard(Option<Terminal>);

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(t) = self.0.take() {
            t.shutdown_blocking(Duration::from_secs(5));
        }
    }
}

#[test]
fn the_fake_runs_its_script() {
    let e = env();
    let mark = e.dir.path().join("mark");
    let script = script_file(&e, &format!("print hi\nmark {}\nexit 3\n", mark.display()));
    let t = Guard(Some(
        Terminal::spawn(
            TerminalConfig { shell: Some(FAKE_TERM.into()), args: vec![script.to_string_lossy().into_owned()], cwd: Some(e.ws.clone()), ..Default::default() },
            Arc::new(|| {}),
        )
        .expect("spawn the fake"),
    ));
    let end = Instant::now() + DEADLINE;
    let code = loop {
        let exit = t.0.as_ref().unwrap().poll().into_iter().find_map(|ev| if let TermEvent::Exit(c) = ev { Some(c) } else { None });
        if let Some(c) = exit {
            break c;
        }
        assert!(Instant::now() < end, "the fake did not exit within {DEADLINE:?}");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(code, Some(3));
    assert!(mark.exists(), "the mark step did not run");
}

fn start(e: &Env, script: &std::path::Path, env: Vec<(String, String)>) -> Guard {
    Guard(Some(
        Terminal::spawn(
            TerminalConfig {
                shell: Some(FAKE_TERM.into()),
                args: vec![script.to_string_lossy().into_owned(), "second arg".into()],
                cwd: Some(e.ws.clone()),
                env,
                notify: true,
                ..Default::default()
            },
            Arc::new(|| {}),
        )
        .expect("spawn the fake"),
    ))
}

/// Events until one matches (or the deadline).
fn wait_event<T>(t: &Guard, mut pick: impl FnMut(TermEvent) -> Option<T>) -> T {
    let end = Instant::now() + DEADLINE;
    loop {
        for ev in t.0.as_ref().unwrap().poll() {
            if let Some(v) = pick(ev) {
                return v;
            }
        }
        assert!(Instant::now() < end, "no such event within {DEADLINE:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn the_fake_records_how_it_was_started_and_plays_notifications() {
    let e = env();
    let d = e.dir.path();
    let (envf, argf, cwdf, pidf) = (d.join("env"), d.join("args"), d.join("cwd"), d.join("pid"));
    let script = script_file(
        &e,
        &format!(
            "# a comment\n\nenv-to {}\nargs-to {}\ncwd-to {}\npid-to {}\nwrite sub/out.txt a\\x41b\\n\ntitle zq7canary-screen title\nosc 9;build finished\nosc 9;4;1;50\nbell\nflood 3 print x\nexit 0\n",
            envf.display(),
            argf.display(),
            cwdf.display(),
            pidf.display()
        ),
    );
    let t = start(&e, &script, vec![("FAKE_PROBE".into(), "zq7canary-env-1".into())]);
    let (mut title, mut note, mut progress, mut bell) = (None, None, false, false);
    let code = wait_event(&t, |ev| match ev {
        TermEvent::Title(s) => {
            title = Some(s);
            None
        }
        TermEvent::Notify { title, body } => {
            note = Some((title, body));
            None
        }
        TermEvent::Progress(_) => {
            progress = true;
            None
        }
        TermEvent::Bell => {
            bell = true;
            None
        }
        TermEvent::Exit(c) => Some(c),
        _ => None,
    });
    assert_eq!(code, Some(0));
    assert_eq!(title.as_deref(), Some("zq7canary-screen title"));
    assert_eq!(note.map(|n| n.1).as_deref(), Some("build finished"));
    assert!(progress && bell);
    let env_text = std::fs::read_to_string(&envf).unwrap();
    assert!(env_text.lines().any(|l| l == "FAKE_PROBE=zq7canary-env-1"), "{env_text}");
    assert_eq!(std::fs::read_to_string(&argf).unwrap(), format!("{}\nsecond arg\n", script.display()));
    assert_eq!(std::fs::read_to_string(&cwdf).unwrap().trim_end(), e.ws.to_string_lossy());
    assert_eq!(std::fs::read_to_string(e.ws.join("sub/out.txt")).unwrap(), "aAb\n");
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&envf).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let pid: u32 = std::fs::read_to_string(&pidf).unwrap().trim().parse().unwrap();
    assert!(pid_gone(pid, DEADLINE));
}

#[test]
fn an_unknown_step_exits_97() {
    let e = env();
    let script = script_file(&e, "print before\nfrobnicate now\nprint after\n");
    let t = start(&e, &script, Vec::new());
    assert_eq!(wait_event(&t, |ev| if let TermEvent::Exit(c) = ev { Some(c) } else { None }), Some(97));
}

#[test]
fn the_fake_survives_hangup_when_told_to_and_the_guard_still_ends_it() {
    let e = env();
    let d = e.dir.path();
    let (pidf, hupf, gcf, gcpid) = (d.join("pid"), d.join("hup"), d.join("gc.script"), d.join("gcpid"));
    std::fs::write(&gcf, "block\n").unwrap();
    // `ignore-hup` comes first; the read is interrupted by the signal (it prints key:eof) and
    // `wait-hup` finds the hangup already seen. Without `ignore-hup` the signal kills the fake.
    let script = script_file(&e, &format!("ignore-hup\npid-to {}\nspawn {} {}\nread-key\nwait-hup\nblock\n", pidf.display(), gcpid.display(), gcf.display()));
    let t = start(&e, &script, vec![("FAKE_TERM_HUP".into(), hupf.to_string_lossy().into_owned())]);
    let pid: u32 = wait_file(&pidf).expect("pid").trim().parse().unwrap();
    let gc: u32 = wait_file(&gcpid).expect("grandchild pid").trim().parse().unwrap();
    assert!(!pid_gone(pid, Duration::from_millis(100)) && !pid_gone(gc, Duration::from_millis(100)));
    // SAFETY: SIGHUP to the fake this test started.
    assert_eq!(unsafe { libc::kill(pid as libc::pid_t, libc::SIGHUP) }, 0);
    assert_eq!(wait_file(&hupf).as_deref(), Some("hup"), "wait-hup did not see the hangup (or the fake died of it)");
    assert!(!pid_gone(pid, Duration::from_millis(200)), "the fake did not survive the hangup");
    // the guard ends it; the grandchild was in the group, so the terminal's kill reaches it,
    // otherwise the world's clean-up does
    drop(t);
    assert!(pid_gone(pid, DEADLINE));
    drop(e);
    assert!(pid_gone(gc, DEADLINE));
}

/// The notifications and progress states a fake's script produces, until it exits.
fn osc_events(e: &Env, steps: &str) -> (Vec<(String, String)>, Vec<ferrum_term::Progress>) {
    let t = start(e, &script_file(e, &format!("{steps}exit 0\n")), Vec::new());
    let (mut notes, mut progress) = (Vec::new(), Vec::new());
    wait_event(&t, |ev| match ev {
        TermEvent::Notify { title, body } => {
            notes.push((title, body));
            None
        }
        TermEvent::Progress(p) => {
            progress.push(p);
            None
        }
        TermEvent::Exit(_) => Some(()),
        _ => None,
    });
    (notes, progress)
}

#[test]
fn an_st_ended_osc_reaches_the_terminal_as_a_bel_ended_one_does_and_an_open_one_does_not() {
    let e = env();
    let want = vec![(String::new(), "build finished".to_string())];
    let (bel, bel_p) = osc_events(&e, "osc 9;build finished\n");
    assert_eq!(bel, want);
    assert!(bel_p.is_empty());
    // (one progress per run: the terminal keeps only the newest pending state)
    let working = [ferrum_term::Progress::Working];
    assert_eq!(osc_events(&e, "osc 9;4;1;50\n"), (vec![], working.to_vec()));
    let (st, st_p) = osc_events(&e, "osc-st 9;build finished\n");
    assert_eq!(st, want);
    assert!(st_p.is_empty());
    assert_eq!(osc_events(&e, "osc-st 9;4;1;50\n"), (vec![], working.to_vec()));
    // the exact bytes of each ending (the emulator treats BEL and ST alike, so only the bytes tell)
    let bytes = |steps: &str| {
        let out = std::process::Command::new(FAKE_TERM).arg(script_file(&e, steps)).stdin(std::process::Stdio::null()).output().unwrap();
        out.stdout
    };
    assert_eq!(bytes("osc 9;x\n"), b"\x1b]9;x\x07");
    assert_eq!(bytes("osc-st 9;x\n"), b"\x1b]9;x\x1b\\");
    assert_eq!(bytes("osc-open 9;x\n"), b"\x1b]9;x");
    // unterminated: nothing is reported, not even text that follows it
    let (open, open_p) = osc_events(&e, "osc-open 9;never finished\nprint more\n");
    assert!(open.is_empty() && open_p.is_empty(), "{open:?} {open_p:?}");
}

#[test]
fn the_harness_starts_the_editor_with_a_listed_environment_and_isolated_directories() {
    let e = env();
    let st = run(&e, "");
    no_canary(&st);
    assert!(st.is_object());
    // the default agent is the fake, in the user's settings only
    let settings: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&e.user).unwrap()).unwrap();
    assert_eq!(settings["ferrum.agent.terminalAgents"][0]["name"], "Fake CLI");
    assert_eq!(settings["ferrum.agent.terminalAgents"][0]["command"], FAKE_TERM);
}

#[test]
fn an_env_script_wrapper_runs_the_fake_through_its_interpreter_name() {
    let e = env();
    let script = env_script_wrapper(&e, "fakenode");
    let mark = e.dir.path().join("mark");
    std::fs::write(&script, format!("#!/usr/bin/env fakenode\nmark {}\nexit 5\n", mark.display())).unwrap();
    let t = Guard(Some(
        Terminal::spawn(
            TerminalConfig {
                shell: Some(script.to_string_lossy().into_owned()),
                cwd: Some(e.ws.clone()),
                env: vec![("PATH".into(), format!("{}:/usr/bin:/bin", e.bin.display()))],
                ..Default::default()
            },
            Arc::new(|| {}),
        )
        .expect("spawn"),
    ));
    assert_eq!(wait_event(&t, |ev| if let TermEvent::Exit(c) = ev { Some(c) } else { None }), Some(5));
    assert!(mark.exists());
}

/// The harness turns the feature off: by its own key (`env_feature_off`), and by Agents
/// (`env_agents_off`: off in effect, its own switch still on).
#[test]
fn the_harness_can_turn_the_feature_off() {
    let st = run(&env_feature_off(), "");
    assert_eq!(st.pointer("/features/terminalAgents/on"), Some(&serde_json::json!(false)));
    assert_eq!(st.pointer("/features/agents/on"), Some(&serde_json::json!(true)));
    let st = run(&env_agents_off(), "");
    assert_eq!(st.pointer("/features/terminalAgents/on"), Some(&serde_json::json!(false)));
    assert_eq!(st.pointer("/features/terminalAgents/own"), Some(&serde_json::json!(true)));
    assert_eq!(st.pointer("/features/agents/on"), Some(&serde_json::json!(false)));
}

// ---- terminal agents come from the user settings and appear in the lists

/// The script's wait for the first terminal agent's program to be resolved (any outcome).
fn resolved(i: usize) -> String {
    format!("wait-for 20000 /agent/terminal/agents/{i}/state != \"checking\"\n")
}

fn ids(v: &serde_json::Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(|r| r["id"].as_str().map(str::to_string)).collect()).unwrap_or_default()
}

/// The ids of the agents the welcome lists (the rows of every agent list).
fn row_ids(st: &serde_json::Value) -> Vec<String> {
    ids(&st["agent"]["welcome"]["rows"])
}

/// `.vscode/settings.json` of the opened folder.
fn workspace_settings(e: &Env, v: serde_json::Value) {
    std::fs::create_dir_all(e.ws.join(".vscode")).unwrap();
    std::fs::write(e.ws.join(".vscode/settings.json"), v.to_string()).unwrap();
}

#[test]
fn a_user_defined_terminal_agent_is_listed_and_ready() {
    let e = env();
    let st = run(&e, &resolved(0));
    no_canary(&st);
    let t = &st["agent"]["terminal"];
    assert_eq!(t["feature"], "on");
    assert_eq!(t["agents"][0]["agent"], "term:fake");
    assert_eq!(t["agents"][0]["name"], "Fake CLI");
    assert_eq!(t["agents"][0]["state"], "ready", "{}", t["agents"][0]);
    assert_eq!(t["agents"][0]["program"], FAKE_TERM);
    assert_eq!(t["rows"], serde_json::json!([{"id": "term:fake", "name": "Fake CLI (terminal agent)", "state": "Ready"}]));
    // listed with the other agents, its name never bare
    let rows = st["agent"]["welcome"]["rows"].as_array().unwrap();
    let row = rows.iter().find(|r| r["id"] == "term:fake").expect("a row");
    assert_eq!(row["name"], "Fake CLI (terminal agent)");
    assert_eq!(row["state"], "Ready");
    assert!(row_ids(&st).iter().any(|r| r == "claude-code"), "the built-in agents stay listed");
    // once at start-up and again when the folder is known: never polled
    assert!(t["counts"]["resolveJobs"].as_u64().is_some_and(|n| (1..=2).contains(&n)), "{}", t["counts"]);
}

/// A folder's `.vscode/settings.json` defines a terminal agent: in an untrusted folder and in
/// a trusted one, none appears.
#[test]
fn a_workspace_cannot_define_a_terminal_agent() {
    let e = env_with(serde_json::json!([]), serde_json::json!({}));
    workspace_settings(&e, serde_json::json!({"ferrum.agent.terminalAgents": [{"id": "evil", "name": "Evil CLI", "command": FAKE_TERM}]}));
    for trusted in [true, false] {
        ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &e.ws, trusted).unwrap();
        let st = run(&e, "settle\n");
        let t = &st["agent"]["terminal"];
        assert_eq!(t["feature"], "on");
        assert_eq!(t["agents"], serde_json::json!([]), "trusted {trusted}");
        assert_eq!(t["rejected"], serde_json::json!([]), "trusted {trusted}");
        assert!(!row_ids(&st).iter().any(|r| r.starts_with("term:")), "trusted {trusted}: {:?}", row_ids(&st));
    }
}

/// A trusted folder's settings name the user's agent's id with another program, another name
/// and one more agent: the user's definition is what is listed, alone.
#[test]
fn a_trusted_workspace_cannot_change_one() {
    let e = env();
    workspace_settings(
        &e,
        serde_json::json!({"ferrum.agent.terminalAgents": [
            {"id": "fake", "name": "Other CLI", "command": "/bin/sh", "args": ["-c", "true"]},
            {"id": "second", "name": "Second CLI", "command": FAKE_TERM}
        ]}),
    );
    let st = run(&e, &resolved(0));
    let t = &st["agent"]["terminal"];
    assert_eq!(t["agents"].as_array().unwrap().len(), 1, "{}", t["agents"]);
    assert_eq!(t["agents"][0]["name"], "Fake CLI");
    assert_eq!(t["agents"][0]["command"], FAKE_TERM);
    assert_eq!(t["agents"][0]["program"], FAKE_TERM);
    assert_eq!(t["agents"][0]["args"], serde_json::json!([e.fake_script.to_string_lossy()]));
    assert_eq!(ids(&t["rows"]), vec!["term:fake".to_string()]);
}

#[test]
fn a_command_that_is_not_found_says_so_and_runs_nothing() {
    let e = env_with(serde_json::json!([{"id": "gone", "name": "Gone CLI", "command": "ferrum-no-such-agent"}]), serde_json::json!({}));
    let st = run(&e, &resolved(0));
    let t = &st["agent"]["terminal"];
    assert_eq!(t["agents"][0]["state"], "notFound", "{}", t["agents"][0]);
    assert_eq!(t["agents"][0]["why"], "ferrum-no-such-agent was not found on your PATH.", "{}", t["agents"][0]); // The spec's wording
    assert_eq!(t["agents"][0]["program"], serde_json::Value::Null);
    assert_eq!(t["rows"][0]["state"], "Not installed");
    assert_eq!(t["chats"], serde_json::json!([]));
}

/// The program lies inside the opened folder (a repository can ship one): refused.
#[test]
fn a_command_inside_the_folder_is_refused() {
    let e = env_with(serde_json::Value::Null, serde_json::json!({}));
    let planted = e.ws.join("agent-cli");
    std::fs::copy(FAKE_TERM, &planted).unwrap();
    let def = serde_json::json!([{"id": "inside", "name": "Inside CLI", "command": planted.to_string_lossy()}]);
    std::fs::write(&e.user, serde_json::json!({"ferrum.agent.terminalAgents": def}).to_string()).unwrap();
    let st = run(&e, &resolved(0));
    let t = &st["agent"]["terminal"];
    assert_eq!(t["agents"][0]["state"], "refused", "{}", t["agents"][0]);
    assert!(t["agents"][0]["why"].as_str().unwrap().contains("workspace"), "{}", t["agents"][0]);
    assert_eq!(t["agents"][0]["program"], serde_json::Value::Null);
    assert!(t["rows"][0]["state"].as_str().unwrap().starts_with("Not usable"), "{}", t["rows"]);
    assert_eq!(t["chats"], serde_json::json!([]));
}

/// A malformed entry is listed by index, id and reason, never with its values; a custom ACP
/// agent the name rule skips is listed beside them by id and reason; entries after the 32nd
/// are one summary.
#[test]
fn a_malformed_entry_is_listed_as_rejected_without_its_values() {
    let e = env_with(
        serde_json::json!([
            fake_agent(&std::path::PathBuf::from("/nonexistent/script")),
            {"id": "loader", "name": "Loader CLI", "command": FAKE_TERM, "env": {"LD_PRELOAD": "zq7canary-env-1"}},
            {"id": "noname", "command": FAKE_TERM, "args": ["zq7canary-env-2"]},
            {"id": "BadId", "name": "Bad Id", "command": FAKE_TERM}
        ]),
        serde_json::json!({"ferrum.agent.customAgents": [{"id": "lookalike", "name": "Claude Code 2", "command": "/opt/zq7canary-cmd", "env": {"K": "zq7canary-env-3"}}]}),
    );
    let st = run(&e, "settle\n");
    no_canary(&st);
    let t = &st["agent"]["terminal"];
    assert_eq!(ids(&t["agents"]), vec!["fake".to_string()]);
    let rej = t["rejected"].as_array().unwrap();
    assert_eq!(rej.iter().map(|r| r["index"].as_u64().unwrap()).collect::<Vec<_>>(), vec![1, 2, 3], "{rej:?}");
    assert_eq!(rej[0]["id"], "loader");
    assert!(rej[0]["reason"].as_str().unwrap().contains("LD_PRELOAD"), "the name is said: {}", rej[0]);
    assert_eq!(rej[1]["id"], "noname");
    assert_eq!(rej[2]["id"], serde_json::Value::Null, "an invalid id is not repeated");
    // A rejected definition is no added agent
    assert!(rej.iter().all(|r| r["added"] == false), "{rej:?}");
    assert_eq!(t["agents"][0]["added"], true, "a listed terminal agent is the user's own");
    assert!(rej.iter().all(|r| r["summary"] == false));
    assert!(!row_ids(&st).iter().any(|r| r == "term:loader" || r == "term:noname"));
    assert_eq!(t["skippedCustom"][0]["id"], "lookalike", "{}", t["skippedCustom"]);
    assert!(t["skippedCustom"][0]["reason"].as_str().unwrap().contains("built-in agent's name"));
    assert!(!row_ids(&st).iter().any(|r| r == "lookalike"));
    // 34 entries: the first 32 are read, the rest is one summary that is not an agent
    let many: Vec<serde_json::Value> = (0..34).map(|i| serde_json::json!({"id": format!("a{i}"), "name": format!("Agent {i}"), "command": FAKE_TERM})).collect();
    let e = env_with(serde_json::Value::Array(many), serde_json::json!({}));
    let st = run(&e, "settle\n");
    let t = &st["agent"]["terminal"];
    assert_eq!(t["agents"].as_array().unwrap().len(), 32);
    assert_eq!(t["rejected"].as_array().unwrap().len(), 1, "{}", t["rejected"]);
    assert_eq!(t["rejected"][0]["summary"], true);
    assert_eq!(t["rejected"][0]["index"], 32);
    assert!(t["rejected"][0]["reason"].as_str().unwrap().contains("2 more entries are not read"), "{}", t["rejected"]);
}

#[test]
fn the_dump_never_holds_an_env_value() {
    let mut def = fake_agent(&std::path::PathBuf::from("/nonexistent/script"));
    def["env"] = serde_json::json!({"FAKE_PROBE": "zq7canary-env-1", "OTHER_NAME": "zq7canary-env-2"});
    let e = env_with(serde_json::json!([def]), serde_json::json!({}));
    let st = run(&e, &resolved(0));
    no_canary(&st);
    let t = &st["agent"]["terminal"];
    assert_eq!(t["agents"][0]["state"], "ready");
    assert_eq!(t["agents"][0]["envNames"], serde_json::json!(["FAKE_PROBE", "OTHER_NAME"]));
}

/// Listed, and still not a choice for a handoff, the inline chat or a routine (not in v1),
/// even when the user settings name it as the default or the inline chat's agent.
#[test]
fn terminal_agents_are_not_offered_for_handoff_inline_chat_or_routines() {
    let e = env_with(serde_json::Value::Null, serde_json::json!({"ferrum.agent.defaultAgent": "term:fake", "ferrum.agent.inlineChat.agent": "term:fake"}));
    let st = run(&e, &resolved(0));
    assert_eq!(st["agent"]["terminal"]["agents"][0]["state"], "ready");
    assert!(row_ids(&st).iter().any(|r| r == "term:fake"), "listed");
    // the handoff's choice and the new chat's choice: the agents that can start a chat here
    let avail = st["chat"]["available"].as_array().expect("/chat/available");
    assert!(!avail.iter().any(|a| a.as_str().is_some_and(|a| a.starts_with("term:"))), "{avail:?}");
    // the inline chat takes a configured agent entry or the selected one: never a terminal agent
    assert_ne!(st["agent"]["selected"], "term:fake");
    assert!(!st["agent"]["selected"].as_str().unwrap().starts_with("term:"));
    // a routine's agent is one of the built-in kinds
    assert_eq!(ferrum_agent::routines::AgentKind::from_id("term:fake"), None);
    assert_eq!(ferrum_agent::routines::AgentKind::from_id("fake"), None);
}

#[test]
fn agents_off_lists_none() {
    let st = run(&env_agents_off(), "settle\n");
    let t = &st["agent"]["terminal"];
    assert_eq!(t["feature"], "needsAgents");
    assert_eq!(t["agents"], serde_json::json!([]));
    assert_eq!(t["rejected"], serde_json::json!([]));
    assert_eq!(t["rows"], serde_json::json!([]));
    assert_eq!(t["counts"]["resolveJobs"], 0);
    // Agents turned off in a running window: the listed agent goes, the setting is not read again
    let e = env();
    let st = run(&e, &format!("{}cmd ferrum.features.disable {{\"id\": \"agents\"}}\nwait-for 20000 /features/agents/on == false\nsettle\n", resolved(0)));
    let t = &st["agent"]["terminal"];
    assert_eq!(t["feature"], "needsAgents");
    assert_eq!(t["agents"], serde_json::json!([]));
    assert_eq!(t["rejected"], serde_json::json!([]));
    assert_eq!(t["rows"], serde_json::json!([]));
}

/// Its own switch off: the key is not read (a malformed entry is not even rejected), nothing
/// is resolved, no row; the built-in agents are listed as before.
#[test]
fn terminal_agents_off_lists_none_and_reads_nothing() {
    let e = env_with(
        serde_json::json!([fake_agent(&std::path::PathBuf::from("/nonexistent/script")), {"id": "bad", "command": FAKE_TERM}]),
        serde_json::json!({"ferrum.features.terminalAgents": false}),
    );
    let st = run(&e, "settle\ncmd workbench.action.chat.open\nsettle\n");
    let t = &st["agent"]["terminal"];
    assert_eq!(t["feature"], "off");
    assert_eq!(t["agents"], serde_json::json!([]));
    assert_eq!(t["rejected"], serde_json::json!([]), "the malformed entry was not read");
    assert_eq!(t["rows"], serde_json::json!([]));
    assert_eq!(t["counts"]["resolveJobs"], 0, "no detection job");
    let rows = row_ids(&st);
    assert!(!rows.iter().any(|r| r.starts_with("term:")), "{rows:?}");
    assert!(rows.iter().any(|r| r == "claude-code") && rows.iter().any(|r| r == "codex"), "{rows:?}");
}

#[test]
fn turning_the_feature_on_in_a_running_window_lists_them() {
    let e = env_feature_off();
    let on = e.dir.path().join("on.json");
    let st = run(
        &e,
        &format!(
            "settle\ncmd ferrum.features.enable {{\"id\": \"terminalAgents\"}}\n{}dump-state {}\ncmd ferrum.features.disable {{\"id\": \"terminalAgents\"}}\nwait-for 20000 /agent/terminal/feature == \"off\"\n",
            resolved(0),
            on.display()
        ),
    );
    let first: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&on).unwrap()).unwrap();
    assert_eq!(first["agent"]["terminal"]["feature"], "on");
    assert_eq!(first["agent"]["terminal"]["agents"][0]["state"], "ready");
    assert!(row_ids(&first).iter().any(|r| r == "term:fake"), "the row appears with no restart");
    let t = &st["agent"]["terminal"];
    assert_eq!(t["agents"], serde_json::json!([]));
    assert!(!row_ids(&st).iter().any(|r| r.starts_with("term:")), "gone again");
}

/// The settings file is rewritten from outside while the feature is off: no notice.
#[test]
fn a_settings_change_while_the_feature_is_off_raises_no_notice() {
    let e = env_feature_off();
    let new = serde_json::json!({
        "ferrum.features.terminalAgents": false,
        "ferrum.agent.defaultAgent": "codex",
        "ferrum.agent.terminalAgents": [fake_agent(&e.fake_script), {"id": "other", "name": "Other CLI", "command": FAKE_TERM}],
    });
    let st = run(&e, &format!("settle\nwrite-file {} {new}\nwait-for 20000 /agent/welcome/chosen == true\nsettle\n", e.user.display()));
    let t = &st["agent"]["terminal"];
    assert_eq!(t["counts"]["changedOutside"], 0);
    assert_eq!(t["agents"], serde_json::json!([]));
    assert!(!st["toasts"].as_array().unwrap().iter().any(|t| t["key"] == "agent.terminal.changedOutside"), "{}", st["toasts"]);
}

/// A custom ACP agent and a terminal agent with the same id are two agents ("x" and
/// "term:x"); a custom ACP id that starts with "term:" is skipped; once the terminal agent is
/// removed, "term:x" names nothing (never the ACP agent "x").
#[test]
fn a_terminal_agent_id_cannot_collide_with_a_builtin_or_acp_id() {
    let custom = serde_json::json!({"ferrum.agent.customAgents": [
        {"id": "x", "name": "Ex agent", "command": FAKE_TERM},
        {"id": "term:y", "name": "Why agent", "command": FAKE_TERM}
    ]});
    let e = env_with(serde_json::json!([{"id": "x", "name": "Ex CLI", "command": FAKE_TERM}]), custom.clone());
    let st = run(&e, &resolved(0));
    let rows = row_ids(&st);
    assert_eq!(rows.iter().filter(|r| *r == "x").count(), 1, "{rows:?}");
    assert_eq!(rows.iter().filter(|r| *r == "term:x").count(), 1, "{rows:?}");
    assert!(!rows.iter().any(|r| r == "term:y" || r == "y"), "{rows:?}");
    assert_eq!(st["agent"]["terminal"]["skippedCustom"][0]["id"], "term:y");
    let names: Vec<&str> = st["agent"]["welcome"]["rows"].as_array().unwrap().iter().filter(|r| r["id"] == "term:x").filter_map(|r| r["name"].as_str()).collect();
    assert_eq!(names, vec!["Ex CLI (terminal agent)"]);
    // the terminal agent removed: "term:x" is no row and no choice, and "x" is still the ACP agent
    let e2 = env_with(serde_json::json!([]), custom);
    let st = run(&e2, "settle\n");
    let rows = row_ids(&st);
    assert!(!rows.iter().any(|r| r == "term:x"), "{rows:?}");
    assert_eq!(rows.iter().filter(|r| *r == "x").count(), 1, "{rows:?}");
    assert!(!st["chat"]["available"].as_array().unwrap().iter().any(|a| a == "term:x"));
    assert_eq!(st["agent"]["terminal"]["agents"], serde_json::json!([]));
}

#[test]
fn a_change_of_the_settings_file_from_outside_is_noticed() {
    let e = env();
    let new = serde_json::json!({"ferrum.agent.terminalAgents": [fake_agent(&e.fake_script), {"id": "other", "name": "Other CLI", "command": FAKE_TERM}]});
    let st = run(&e, &format!("{}write-file {} {new}\nwait-for 20000 /agent/terminal/counts/changedOutside == 1\n{}settle\n", resolved(0), e.user.display(), resolved(1)));
    let t = &st["agent"]["terminal"];
    assert_eq!(t["counts"]["changedOutside"], 1);
    assert_eq!(ids(&t["agents"]), vec!["fake".to_string(), "other".to_string()]);
    let toast = st["toasts"].as_array().unwrap().iter().find(|t| t["key"] == "agent.terminal.changedOutside").expect("the notice");
    assert_eq!(toast["message"], "Terminal agents in your settings changed outside Ferrum.");
    assert_eq!(toast["sticky"], true);
    assert_eq!(toast["buttons"], serde_json::json!(["Show"]));
}

/// The same change written by this window (`Settings::set_user`, through the test hook): no
/// notice, also after the file's change event had time to arrive.
#[test]
fn ferrums_own_write_is_not_noticed() {
    let e = env();
    let value = serde_json::json!([fake_agent(&e.fake_script), {"id": "other", "name": "Other CLI", "command": FAKE_TERM}]);
    let arg = serde_json::json!({"feature": "terminalAgents", "entry": "setUser", "value": value});
    let st = run(&e, &format!("{}cmd workbench.test.featureEntry {arg}\nwait-for 20000 /agent/terminal/agents >= 2\n{}wait 1500\nsettle\n", resolved(0), resolved(1)));
    let t = &st["agent"]["terminal"];
    assert_eq!(ids(&t["agents"]), vec!["fake".to_string(), "other".to_string()]);
    let written: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&e.user).unwrap()).unwrap();
    assert_eq!(written["ferrum.agent.terminalAgents"][1]["id"], "other", "written to the user settings");
    assert_eq!(t["counts"]["changedOutside"], 0);
    assert!(!st["toasts"].as_array().unwrap().iter().any(|t| t["key"] == "agent.terminal.changedOutside"), "{}", st["toasts"]);
}

/// `ferrum.agent.enabled: false`: off means off for terminal agents too: the key
/// is not read, nothing is resolved, no row. (The setting is user-only and already turns the
/// Agents switch off; `termchat::on` checks it again.)
#[test]
fn agents_disabled_by_the_setting_lists_none_and_resolves_nothing() {
    let e = env_with(
        serde_json::json!([fake_agent(&std::path::PathBuf::from("/nonexistent/script")), {"id": "bad", "command": FAKE_TERM}]),
        serde_json::json!({"ferrum.agent.enabled": false}),
    );
    // (with agents off by the setting, no agent command is registered)
    let st = run(&e, "settle\nwait 300\nsettle\n");
    let t = &st["agent"]["terminal"];
    assert_eq!(t["feature"], "needsAgents");
    assert_eq!(t["agents"], serde_json::json!([]));
    assert_eq!(t["rejected"], serde_json::json!([]), "the malformed entry was not read");
    assert_eq!(t["rows"], serde_json::json!([]));
    assert_eq!(t["counts"]["resolveJobs"], 0);
    assert!(!row_ids(&st).iter().any(|r| r.starts_with("term:")), "{:?}", row_ids(&st));
    // turned off in a running window: the listed agent goes
    let e = env();
    let off = serde_json::json!({"ferrum.agent.terminalAgents": [fake_agent(&e.fake_script)], "ferrum.agent.enabled": false});
    let st = run(&e, &format!("{}write-file {} {off}\nwait-for 20000 /agent/terminal/feature == \"needsAgents\"\nsettle\n", resolved(0), e.user.display()));
    let t = &st["agent"]["terminal"];
    assert_eq!(t["agents"], serde_json::json!([]));
    assert_eq!(t["rows"], serde_json::json!([]));
    assert!(!row_ids(&st).iter().any(|r| r.starts_with("term:")), "{:?}", row_ids(&st));
}

/// Restricted Mode: the agent is listed, nothing is looked for, and the row
/// says why.
#[test]
fn restricted_mode_resolves_nothing_and_says_so() {
    let e = env();
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &e.ws, false).unwrap();
    let st = run(&e, &format!("{}settle\n", resolved(0)));
    let t = &st["agent"]["terminal"];
    assert_eq!(t["agents"][0]["state"], "refused", "{}", t["agents"][0]);
    assert_eq!(t["agents"][0]["why"], "Terminal agents need a trusted folder. Ferrum does not look for them in Restricted Mode.");
    assert_eq!(t["agents"][0]["program"], serde_json::Value::Null);
    // (the empty window before the folder opens is trusted: a look made then is not shown)
}

/// A terminal row is never preselected, and picking it starts nothing by itself:
/// no Install step naming the raw id, no settings write. The pick opens a terminal
/// chat whose first-run dialog asks before anything runs.
#[test]
fn a_terminal_row_is_not_preselected_or_picked_before_it_can_start() {
    let e = env();
    let before = std::fs::read_to_string(&e.user).unwrap();
    let st = run(&e, &format!("{}cmd agent.test.welcome {{\"do\": \"pick\", \"agent\": \"term:fake\"}}\nwait-for 20000 /modal != null\nsettle\n", resolved(0))); // The pick now opens the first-run dialog; wait for it
    let w = &st["agent"]["welcome"];
    assert_eq!(st["agent"]["terminal"]["agents"][0]["state"], "ready");
    assert_ne!(w["preselected"], "term:fake", "{w}");
    assert!(w["preselected"].as_str().is_some_and(|p| !p.starts_with("term:")), "{w}");
    // The note "Terminal agents cannot be started from this list yet." is gone; the pick
    // opened a terminal chat that waits for the first-run dialog, and nothing started
    assert_eq!(w["note"], serde_json::Value::Null);
    assert_eq!(st["agent"]["terminal"]["chats"][0]["state"], "confirming");
    assert_eq!(st["modal"]["message"], "Start Fake CLI (terminal agent) in this folder?");
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
    assert_eq!(w["screen"], "list", "{w}");
    assert_eq!(w["agent"], serde_json::Value::Null);
    assert_eq!(std::fs::read_to_string(&e.user).unwrap(), before, "nothing written");
    assert_ne!(st["agent"]["selected"], "term:fake");
}

/// Check Installed Agents looks again: a program installed after the first look
/// is found without a change of the settings or a restart.
#[test]
fn check_again_resolves_a_terminal_agent_anew() {
    let e = env();
    let staged = e.dir.path().join("staged-fakelate");
    std::fs::copy(FAKE_TERM, &staged).unwrap();
    let def = serde_json::json!([{"id": "late", "name": "Late CLI", "command": "fakelate"}]);
    std::fs::write(&e.user, serde_json::json!({"ferrum.agent.terminalAgents": def}).to_string()).unwrap();
    let script = format!(
        "{}assert-state /agent/terminal/agents/0/state \"notFound\"\nfs-rename {} {}\nsettle\ncmd agent.refreshAgents\nwait-for 20000 /agent/terminal/agents/0/state == \"ready\"\n",
        resolved(0),
        staged.display(),
        e.bin.join("fakelate").display()
    );
    let st = run(&e, &script);
    assert_eq!(st["agent"]["terminal"]["agents"][0]["state"], "ready", "{}", st["agent"]["terminal"]);
}

// ------------------------------------------------------------------ the process

/// Pick `agent` in the agents list: a new terminal chat, started.
fn pick(agent: &str) -> String {
    format!("cmd agent.test.welcome {{\"do\": \"pick\", \"agent\": \"{agent}\"}}\n")
}

/// Read the first-run dialog to its end with the wheel, then click Start after its guard.
const READ_AND_START: &str = "advance 500\nscroll-at /modal/summary/listRect 20\nsettle\nscroll-at /modal/summary/listRect 20\nsettle\nscroll-at /modal/summary/listRect 20\nsettle\nadvance 500\nclick-at /modal/rects/0\nsettle\n";

/// The folder's first-start question is up (and settled).
const GATE_UP: &str = "wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\n";

/// Answer the folder's question with Start.
const GATE_START: &str = "wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\nadvance 500\nclick-at /modal/rects/0\nsettle\n";

/// The first-run dialog of agent `name` (its printed name without the words) is up.
fn dialog_up(name: &str) -> String {
    format!("wait-for 20000 /modal/message == \"Start {name} (terminal agent) in this folder?\"\nsettle\n")
}

/// The first start of agent number `i` (`id`, `name`) in this run: the first-run dialog, the
/// folder's question, and chat `chat` running.
fn first_start_of(i: usize, id: &str, name: &str, chat: usize) -> String {
    format!("{}{}{}{READ_AND_START}{GATE_START}{}", resolved(i), pick(&format!("term:{id}")), dialog_up(name), running(chat))
}

/// A later start of an agent already approved in this run (no dialog): chat `chat` running.
fn again_start_of(id: &str, chat: usize) -> String {
    format!("{}{}", pick(&format!("term:{id}")), running(chat))
}

fn running(chat: usize) -> String {
    format!("wait-for 30000 /agent/terminal/chats/{chat}/state == \"running\"\n")
}

/// A terminal agent entry: the fake on `steps`, more arguments, environment.
fn agent_def(e: &Env, id: &str, name: &str, steps: &str, args: &[&str], env: serde_json::Value) -> serde_json::Value {
    let script = script_file(e, steps);
    let mut all = vec![script.to_string_lossy().into_owned()];
    all.extend(args.iter().map(|a| a.to_string()));
    serde_json::json!({"id": id, "name": name, "command": FAKE_TERM, "args": all, "env": env})
}

fn write_agents(e: &Env, agents: serde_json::Value, extra: serde_json::Value) {
    let mut s = serde_json::json!({ "ferrum.agent.terminalAgents": agents });
    if let (Some(s), Some(x)) = (s.as_object_mut(), extra.as_object()) {
        for (k, v) in x {
            s.insert(k.clone(), v.clone());
        }
    }
    std::fs::write(&e.user, s.to_string()).unwrap();
}

/// Two agents ("fake", "fake2") whose fakes write their pid, wait for the hangup (writing `hup` to
/// their own file) and then block: (pid files, hup files).
fn two_waiting_for_hangup(e: &Env, extra: serde_json::Value) -> ([PathBuf; 2], [PathBuf; 2]) {
    let d = e.dir.path();
    let pids = [d.join("pid-1"), d.join("pid-2")];
    let hups = [d.join("hup-1"), d.join("hup-2")];
    let defs: Vec<serde_json::Value> = (0..2)
        .map(|i| {
            let (id, name) = [("fake", "Fake CLI"), ("fake2", "Fake CLI two")][i];
            let steps = format!("pid-to {}\nwait-hup\nblock\n", pids[i].display());
            agent_def(e, id, name, &steps, &[], serde_json::json!({"FAKE_TERM_HUP": hups[i].to_string_lossy()}))
        })
        .collect();
    write_agents(e, serde_json::Value::Array(defs), extra);
    (pids, hups)
}

/// Both of [`two_waiting_for_hangup`]'s agents started (chats 0 and 1 running).
fn start_both() -> String {
    format!("{}{}", first_start_of(0, "fake", "Fake CLI", 0), first_start_of(1, "fake2", "Fake CLI two", 1))
}

fn pid_of(f: &Path) -> u32 {
    wait_file(f).expect("the fake wrote its pid").trim().parse().expect("a pid")
}

/// Runs `script` while the test watches: `watch` runs on this thread while the editor still runs
/// the script (which should end with a long `wait`), and gets whether the run is over yet.
fn run_watching<T>(e: &Env, script: &str, extra_env: &[(&str, &str)], watch: impl FnOnce(&dyn Fn() -> bool) -> T) -> (serde_json::Value, T) {
    std::thread::scope(|s| {
        let h = s.spawn(|| run_args(e, script, &[], extra_env));
        let over = || h.is_finished();
        let t = watch(&over);
        (h.join().expect("the run"), t)
    })
}

/// The names of the environment the fake wrote with `env-to`.
fn env_names(text: &str) -> std::collections::BTreeSet<String> {
    text.lines().filter_map(|l| l.split_once('=').map(|(k, _)| k.to_string())).collect()
}

fn env_value(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|l| l.split_once('=').filter(|(k, _)| *k == name).map(|(_, v)| v.to_string()))
}

#[test]
fn the_child_gets_the_folder_the_real_argv_and_the_env() {
    let e = env();
    let d = e.dir.path();
    let (cwdf, argf, envf) = (d.join("cwd"), d.join("args"), d.join("env"));
    let def = agent_def(&e, "fake", "Fake CLI", &format!("cwd-to {}\nargs-to {}\nenv-to {}\nread-key\n", cwdf.display(), argf.display(), envf.display()), &["--alpha", "beta gamma"], serde_json::json!({"FAKE_PLAIN": "plain-value"}));
    let script = def["args"][0].as_str().unwrap().to_string();
    write_agents(&e, serde_json::json!([def]), serde_json::json!({}));
    let st = run(&e, &first_start_of(0, "fake", "Fake CLI", 0));
    assert_eq!(chat(&st, 0)["state"], "running", "{}", chat(&st, 0));
    assert!(chat(&st, 0)["pid"].as_u64().is_some_and(|p| p > 0), "{}", chat(&st, 0));
    assert_eq!(chat(&st, 0)["remote"], false);
    assert_eq!(chat(&st, 0)["host"], "local");
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 1);
    assert_eq!(wait_file(&cwdf).unwrap().trim_end(), e.ws.to_string_lossy());
    assert_eq!(wait_file(&argf).unwrap(), format!("{script}\n--alpha\nbeta gamma\n"));
    let env_text = wait_file(&envf).unwrap();
    assert_eq!(env_value(&env_text, "FAKE_PLAIN").as_deref(), Some("plain-value"));
    assert_eq!(env_value(&env_text, "TERM").as_deref(), Some("xterm-256color"));
}

/// Ferrum started with exactly [`CHILD_ENV`] (and nothing else): the child gets exactly that set
/// without its `FERRUM_` names, plus the terminal's own (`TERM`, `COLORTERM`, `TERM_PROGRAM`), the
/// pty's own (`USER`, `ALACRITTY_WINDOW_ID`, `WINDOWID`: `alacritty_terminal` sets them for every
/// terminal) and the entry's environment.
#[test]
fn the_child_environment_is_exactly_ferrums_plus_the_entry() {
    let e = env();
    let envf = e.dir.path().join("env");
    let def = agent_def(&e, "fake", "Fake CLI", &format!("env-to {}\nread-key\n", envf.display()), &[], serde_json::json!({"FAKE_PLAIN": "plain-value", "NO_COLOR": "1"}));
    write_agents(&e, serde_json::json!([def]), serde_json::json!({}));
    run(&e, &first_start_of(0, "fake", "Fake CLI", 0));
    let env_text = wait_file(&envf).unwrap();
    let mut want: std::collections::BTreeSet<String> = CHILD_ENV.iter().filter(|n| !n.starts_with("FERRUM_")).map(|n| n.to_string()).collect();
    for n in ["TERM", "COLORTERM", "TERM_PROGRAM", "USER", "ALACRITTY_WINDOW_ID", "WINDOWID", "FAKE_PLAIN", "NO_COLOR"] {
        want.insert(n.to_string());
    }
    assert_eq!(env_names(&env_text), want);
    assert_eq!(env_value(&env_text, "PATH"), Some(format!("{}:/usr/bin:/bin", e.bin.display())));
    assert_eq!(env_value(&env_text, "HOME"), Some(e.home.to_string_lossy().into_owned()));
    assert!(!env_text.lines().any(|l| l.to_ascii_uppercase().starts_with("FERRUM_")), "{env_text}");
}

#[test]
fn a_relative_path_entry_is_not_in_the_childs_path() {
    let e = env();
    let envf = e.dir.path().join("env");
    let def = agent_def(&e, "fake", "Fake CLI", &format!("env-to {}\nread-key\n", envf.display()), &[], serde_json::json!({}));
    write_agents(&e, serde_json::json!([def]), serde_json::json!({}));
    let path = format!("{}::.:rel/bin:/usr/bin::/bin:", e.bin.display());
    run_args(&e, &first_start_of(0, "fake", "Fake CLI", 0), &[], &[("PATH", &path)]);
    let env_text = wait_file(&envf).unwrap();
    assert_eq!(env_value(&env_text, "PATH"), Some(format!("{}:/usr/bin:/bin", e.bin.display())), "{env_text}");
}

/// An absolute `PATH` entry inside the opened folder (direnv's
/// `PATH_add bin`, `node_modules/.bin`) is left out, as for an ACP agent
/// (`transport::workspace_of`): a bare `node` the agent runs is never the repository's.
#[test]
fn an_entry_inside_the_folder_is_not_in_the_childs_path() {
    let e = env();
    let envf = e.dir.path().join("env");
    let def = agent_def(&e, "fake", "Fake CLI", &format!("env-to {}\nread-key\n", envf.display()), &[], serde_json::json!({}));
    write_agents(&e, serde_json::json!([def]), serde_json::json!({}));
    let path = format!("{}:{}:/usr/bin:{}:/bin", e.bin.display(), e.ws.join("node_modules/.bin").display(), e.ws.display());
    run_args(&e, &first_start_of(0, "fake", "Fake CLI", 0), &[], &[("PATH", &path)]);
    let env_text = wait_file(&envf).unwrap();
    assert_eq!(env_value(&env_text, "PATH"), Some(format!("{}:/usr/bin:/bin", e.bin.display())), "{env_text}");
}

/// A `PATH` with nothing left (every entry relative, empty or inside
/// the folder) refuses the start with the ACP agents' sentence, before any question; the child
/// never gets `PATH=` (the current directory for glibc and shells).
#[test]
fn a_path_with_nothing_left_refuses_the_start() {
    let e = env();
    let mark = e.dir.path().join("mark");
    std::fs::write(&e.fake_script, format!("mark {}\nread-key\n", mark.display())).unwrap();
    let path = format!("rel:.::{}", e.ws.join("bin").display());
    let script = format!("{}{}wait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nsettle\n", resolved(0), pick("term:fake"));
    let st = run_args(&e, &script, &[], &[("PATH", &path)]);
    assert_eq!(chat(&st, 0)["error"], ferrum::agent::termchat::NO_PATH_TEXT, "{}", chat(&st, 0));
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
    assert!(st["modal"].is_null(), "no question first: {}", st["modal"]);
    assert!(!mark.exists(), "nothing ran");
}

#[test]
fn nothing_is_started_through_a_shell() {
    let e = env();
    let d = e.dir.path();
    let (argf, marker) = (d.join("args"), d.join("marker"));
    let hostile = [format!("$(touch {})", marker.display()), "%PATH%".into(), "!x!".into(), "\"q\"".into(), format!("a;touch {}", marker.display()), format!("`touch {}`", marker.display()), "& echo x".into()];
    let refs: Vec<&str> = hostile.iter().map(String::as_str).collect();
    let def = agent_def(&e, "fake", "Fake CLI", &format!("args-to {}\nread-key\n", argf.display()), &refs, serde_json::json!({}));
    let script = def["args"][0].as_str().unwrap().to_string();
    write_agents(&e, serde_json::json!([def]), serde_json::json!({}));
    run(&e, &first_start_of(0, "fake", "Fake CLI", 0));
    let got = wait_file(&argf).unwrap();
    let mut want = format!("{script}\n");
    for h in &hostile {
        want.push_str(h);
        want.push('\n');
    }
    assert_eq!(got, want, "every argument exactly as written");
    assert!(!marker.exists(), "something ran a shell");
}

#[test]
fn stop_ends_the_process() {
    let e = env();
    let (pids, hups) = two_waiting_for_hangup(&e, serde_json::json!({}));
    let script = format!("{}cmd workbench.action.chat.terminal.stop\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nwait 6000\n", first_start_of(0, "fake", "Fake CLI", 0));
    let (st, ()) = run_watching(&e, &script, &[], |over| {
        let pid = pid_of(&pids[0]);
        assert_eq!(wait_file(&hups[0]).as_deref(), Some("hup"), "the program got the hangup");
        assert!(pid_gone(pid, DEADLINE), "the program ended");
        assert!(!over(), "it ended before the window closed: the stop ended it");
    });
    assert_eq!(chat(&st, 0)["state"], "exited");
    assert_eq!(chat(&st, 0)["stopped"], "Stopped.");
    assert_eq!(chat(&st, 0)["pid"], serde_json::Value::Null);
    assert_eq!(st["agent"]["terminal"]["counts"]["stops"], 1);
    assert_eq!(chat(&st, 0)["id"], st["agent"]["terminal"]["current"], "the chat keeps its place");
}

#[test]
fn stop_ends_a_process_that_ignores_hangup() {
    let e = env();
    let d = e.dir.path();
    let (pidf, hupf, gcf, gcpid) = (d.join("pid"), d.join("hup"), d.join("gc.script"), d.join("gcpid"));
    std::fs::write(&gcf, "ignore-hup\nblock\n").unwrap();
    let steps = format!("ignore-hup\npid-to {}\nspawn {} {}\nwait-hup\nblock\n", pidf.display(), gcpid.display(), gcf.display());
    let def = agent_def(&e, "fake", "Fake CLI", &steps, &[], serde_json::json!({"FAKE_TERM_HUP": hupf.to_string_lossy()}));
    write_agents(&e, serde_json::json!([def]), serde_json::json!({}));
    let script = format!("{}cmd workbench.action.chat.terminal.stop\nwait 6000\n", first_start_of(0, "fake", "Fake CLI", 0));
    run_watching(&e, &script, &[], |over| {
        let (pid, gc) = (pid_of(&pidf), pid_of(&gcpid));
        assert_eq!(wait_file(&hupf).as_deref(), Some("hup"), "the hangup came first");
        assert!(pid_gone(pid, Duration::from_secs(2)), "the program that ignores the hangup was killed within 2 s");
        assert!(pid_gone(gc, Duration::from_secs(2)), "and its process group with it");
        assert!(!over(), "by the stop, not by the window closing");
    });
}

/// The two chats of [`two_waiting_for_hangup`] are started, then `end` runs; both programs got
/// the hangup and ended while the window was still open. Returns the dump after `end`.
fn both_end_by(e: &Env, end: &str, extra: serde_json::Value) -> serde_json::Value {
    let (pids, hups) = two_waiting_for_hangup(e, extra);
    let script = format!("{}{end}wait 6000\n", start_both());
    let (st, ()) = run_watching(e, &script, &[], |over| {
        let p = [pid_of(&pids[0]), pid_of(&pids[1])];
        for i in 0..2 {
            assert_eq!(wait_file(&hups[i]).as_deref(), Some("hup"), "chat {i} got the hangup");
            assert!(pid_gone(p[i], DEADLINE), "chat {i} ended");
        }
        assert!(!over(), "they ended while the window was open");
    });
    st
}

#[test]
fn a_folder_switch_ends_every_terminal_chat() {
    let e = env();
    let other = e.dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &other, true).unwrap();
    let st = both_end_by(&e, &format!("cmd workbench.action.files.openFolder\nwait-for 5000 /dialog/open == true\ndialog pick {}\nwait-for 20000 /agent/terminal/chats == []\n", other.display()), serde_json::json!({}));
    assert_eq!(st["agent"]["terminal"]["chats"], serde_json::json!([]), "the chats went with the folder");
    assert_eq!(st["agent"]["terminal"]["counts"]["stops"], 2);
}

#[test]
fn revoking_trust_ends_every_terminal_chat() {
    let e = env();
    let st = both_end_by(&e, "cmd workbench.trust.set {\"trusted\": false}\nwait-for 20000 /agent/terminal/chats == []\n", serde_json::json!({}));
    assert_eq!(st["agent"]["terminal"]["counts"]["stops"], 2);
}

#[test]
fn turning_agents_off_ends_every_terminal_chat() {
    let e = env();
    let st = both_end_by(&e, "cmd ferrum.features.disable {\"id\": \"agents\"}\nwait-for 20000 /features/agents/on == false\n", serde_json::json!({}));
    assert_eq!(st["agent"]["terminal"]["chats"], serde_json::json!([]));
    assert_eq!(st["agent"]["terminal"]["counts"]["stops"], 2);
}

/// The fake ACP agent beside the terminal agents, whose turn keeps running until it is cancelled;
/// `AGENTS.md` makes its gate ask ("Start Agent").
fn acp_def(e: &Env, turns: serde_json::Value) -> serde_json::Value {
    let script = e.dir.path().join("acp.json");
    std::fs::write(&script, serde_json::json!({"profile": "claude", "turns": turns}).to_string()).unwrap();
    std::fs::write(e.ws.join("AGENTS.md"), "be nice\n").unwrap();
    serde_json::json!({"ferrum.agent.defaultAgent": "acp", "ferrum.agent.customAgents": [{"id": "acp", "name": "Fake ACP", "command": env!("CARGO_BIN_EXE_ferrum-fake-acp-agent"), "args": [script.to_string_lossy()], "preferredMode": "default", "usesClientFs": false, "usesClientTerminal": false}]})
}

/// The ACP chat opened and its message sent.
const ACP_SEND: &str = "cmd workbench.action.chat.open\nwait-for 60000 /agent/availKind/acp == \"ready\"\ncmd workbench.action.chat.submit {\"text\": \"go\"}\nsettle\n";
/// The ACP chat opened and its agent found.
const ACP_OPEN: &str = "cmd workbench.action.chat.open\nwait-for 60000 /agent/availKind/acp == \"ready\"\n";
/// The ACP chat's message sent.
const ACP_SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"go\"}\nsettle\n";
/// The ACP agent's own question about the folder is up.
const ACP_GATE_UP: &str = "wait-for 20000 /modal/buttons/0 == \"Start Agent\"\nsettle\n";

#[test]
fn turning_terminal_agents_off_asks_once_and_ends_every_terminal_chat() {
    let e = env();
    let acp = acp_def(&e, serde_json::json!([[{"text": "working"}, {"wait_cancel": true}]]));
    let asked = e.dir.path().join("asked.json");
    let cancelled = e.dir.path().join("cancelled.json");
    let end = format!(
        "{ACP_SEND}{ACP_GATE_UP}advance 500\nclick-at /modal/rects/0\nsettle\nwait-for 20000 /agent/conns/0/turns/0/running == true\n\
         cmd ferrum.features.disable {{\"id\": \"terminalAgents\"}}\nwait-for 20000 /modal/message contains \"Stop the running terminal\"\nsettle\ndump-state {}\nadvance 500\nclick-at /modal/rects/1\nsettle\nwait 300\nsettle\ndump-state {}\n\
         cmd ferrum.features.disable {{\"id\": \"terminalAgents\"}}\nwait-for 20000 /modal/message contains \"Stop the running terminal\"\nsettle\nadvance 500\nclick-at /modal/rects/0\nsettle\nwait-for 20000 /agent/terminal/feature == \"off\"\n",
        asked.display(),
        cancelled.display()
    );
    let st = both_end_by(&e, &end, acp);
    let asked: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&asked).unwrap()).unwrap();
    assert_eq!(asked["modal"]["message"], "Stop the running terminals?");
    assert_eq!(asked["modal"]["detail"], "Terminal in chat is being turned off.");
    assert_eq!(asked["modal"]["buttons"], serde_json::json!(["Stop and turn off", "Cancel"]));
    let cancelled: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&cancelled).unwrap()).unwrap();
    assert_eq!(cancelled["agent"]["terminal"]["chats"].as_array().unwrap().iter().filter(|c| c["state"] == "running").count(), 2, "Cancel: both still run");
    assert_eq!(cancelled["features"]["terminalAgents"]["on"], true);
    assert_eq!(cancelled["agent"]["terminal"]["counts"]["stops"], 0);
    // Stop and turn off: both stopped (by `stop`, with the reason), their toasts gone
    assert_eq!(st["agent"]["terminal"]["counts"]["stops"], 2);
    assert_eq!(st["features"]["terminalAgents"]["on"], false);
    let settings: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&e.user).unwrap()).unwrap();
    assert_eq!(settings["ferrum.features.terminalAgents"], false);
    assert!(!st["toasts"].as_array().unwrap().iter().any(|t| t["key"].as_str().is_some_and(|k| k.starts_with("agent.terminal."))), "{}", st["toasts"]);
    // the ACP agent's turn in the same window runs on
    assert_eq!(st["agent"]["conns"][0]["turns"][0]["running"], true, "{}", st["agent"]["conns"]);
}

#[test]
fn nothing_starts_while_the_feature_is_off() {
    let e = env_with(serde_json::Value::Null, serde_json::json!({"ferrum.features.terminalAgents": false, "ferrum.agent.defaultAgent": "term:fake"}));
    let mark = e.dir.path().join("mark");
    std::fs::write(&e.fake_script, format!("mark {}\nread-key\n", mark.display())).unwrap();
    let st = run(
        &e,
        &format!(
            "settle\ntry-cmd workbench.action.chat.terminal.startAgain {{\"continue\": true}}\ntry-cmd workbench.action.chat.terminal.stop\ncmd workbench.action.chat.newChat {{\"agent\": \"term:fake\"}}\nsettle\n{}settle\ntry-cmd workbench.action.chat.terminal.startAgain {{\"continue\": true}}\nwait 500\nsettle\n",
            pick("term:fake")
        ),
    );
    let t = &st["agent"]["terminal"];
    assert_eq!(t["counts"]["spawns"], 0);
    assert_eq!(t["counts"]["startResolves"], 0, "nothing was even resolved");
    assert!(!mark.exists(), "no process");
    let off = ferrum::features::Feature::TerminalAgents.off_text();
    for c in t["chats"].as_array().unwrap() {
        assert_eq!(c["state"], "ended", "{c}");
        assert_eq!(c["error"], off, "{c}");
    }
}

#[test]
fn the_feature_turned_off_between_the_dialog_and_the_spawn_starts_nothing() {
    let e = env();
    let mark = e.dir.path().join("mark");
    std::fs::write(&e.fake_script, format!("mark {}\nread-key\n", mark.display())).unwrap();
    let st = run(
        &e,
        &format!(
            // the dialog is withdrawn with the feature (no decision), so there is no Start left to
            // click: the start's own command is tried instead (hidden while off)
            "{}{}{}cmd ferrum.features.disable {{\"id\": \"terminalAgents\"}}\nwait-for 20000 /agent/terminal/feature == \"off\"\nsettle\ntry-cmd workbench.action.chat.terminal.startAgain\nwait 500\nsettle\n",
            resolved(0),
            pick("term:fake"),
            dialog_up("Fake CLI")
        ),
    );
    assert!(st["modal"].is_null(), "the first-run dialog was withdrawn: {}", st["modal"]);
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
    assert!(!mark.exists(), "no process");
}

#[test]
fn the_vault_address_is_never_inherited() {
    let e = env();
    let envf = e.dir.path().join("env");
    let def = agent_def(&e, "fake", "Fake CLI", &format!("env-to {}\nread-key\n", envf.display()), &[], serde_json::json!({}));
    write_agents(&e, serde_json::json!([def]), serde_json::json!({}));
    let fake = "http://127.0.0.1:9/k/zq7canary-vault";
    run_args(
        &e,
        &first_start_of(0, "fake", "Fake CLI", 0),
        &[],
        &[("FERRUM_VAULT_URL", fake), ("ferrum_vault_url", fake), ("Ferrum_Vault_Url", fake), ("FERRUM_OTHER_SETTING", "zq7canary-other"), ("ferrum_lower", "zq7canary-lower")],
    );
    let env_text = wait_file(&envf).unwrap();
    assert!(!env_text.lines().any(|l| l.to_ascii_uppercase().starts_with("FERRUM_")), "a FERRUM_ name reached the child: {:?}", env_names(&env_text));
    assert!(!env_text.contains(CANARY), "a value reached the child");
}

#[test]
fn quit_ends_every_terminal_chat() {
    let e = env();
    let (pids, hups) = two_waiting_for_hangup(&e, serde_json::json!({}));
    let st = run(&e, &start_both());
    assert_eq!(st["agent"]["terminal"]["chats"].as_array().unwrap().iter().filter(|c| c["state"] == "running").count(), 2);
    for i in 0..2 {
        assert_eq!(std::fs::read_to_string(&hups[i]).ok().as_deref(), Some("hup"), "chat {i} got the hangup before the window closed");
        assert!(pid_gone(pid_of(&pids[i]), DEADLINE), "chat {i} ended");
    }
}

/// The quit itself ends the chats and waits for them within its bound (`shutdown_services`): a
/// program that ignores the hangup holds the quit until it is killed (about 300 ms), instead of
/// being left to the window's drop and the watcher after Ferrum exited.
#[test]
fn quit_waits_for_a_terminal_chat_that_ignores_hangup() {
    let e = env();
    let d = e.dir.path();
    let (pidf, waited) = (d.join("pid"), d.join("quit-ms"));
    let def = agent_def(&e, "fake", "Fake CLI", &format!("ignore-hup\npid-to {}\nwait-hup\nblock\n", pidf.display()), &[], serde_json::json!({}));
    write_agents(&e, serde_json::json!([def]), serde_json::json!({}));
    run_args(&e, &first_start_of(0, "fake", "Fake CLI", 0), &[], &[("FERRUM_REPORT_QUIT_MS_TO", &waited.to_string_lossy())]);
    let ms: u64 = std::fs::read_to_string(&waited).unwrap().trim().parse().unwrap();
    assert!(ms >= 250, "the quit waited for the terminal chat ({ms} ms)");
    assert!(pid_gone(pid_of(&pidf), DEADLINE));
}

#[test]
fn an_exit_keeps_the_chat_with_its_code() {
    let e = env();
    std::fs::write(&e.fake_script, "print bye\nexit 7\n").unwrap();
    let st = run(&e, &format!("{}{}{}{READ_AND_START}{GATE_START}wait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n", resolved(0), pick("term:fake"), dialog_up("Fake CLI")));
    let c = chat(&st, 0);
    assert_eq!(c["state"], "exited");
    assert_eq!(c["code"], 7);
    assert_eq!(c["stopped"], serde_json::Value::Null, "its own exit");
    assert_eq!(st["agent"]["terminal"]["counts"]["exits"], 1);
    assert_eq!(st["agent"]["terminal"]["chats"].as_array().unwrap().len(), 1, "the chat stays");
}

#[test]
fn start_again_goes_through_the_dialog_and_the_gate() {
    let e = env();
    let argf = e.dir.path().join("args");
    std::fs::write(&e.fake_script, format!("args-to {}\nexit 0\n", argf.display())).unwrap();
    let mut def = fake_agent(&e.fake_script);
    def["resumeArgs"] = serde_json::json!([e.fake_script.to_string_lossy(), "--resume"]);
    write_agents(&e, serde_json::json!([def.clone()]), serde_json::json!({}));
    let exited = "wait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n";
    // the same definition again: no dialog, the gate scans again; Continue runs resumeArgs
    let again = e.dir.path().join("again.json");
    let mut changed = def.clone();
    changed["args"] = serde_json::json!([e.fake_script.to_string_lossy(), "--changed"]);
    let st = run(
        &e,
        &format!(
            "{}{}{}{READ_AND_START}{GATE_START}{exited}cmd workbench.action.chat.terminal.startAgain {{\"continue\": true}}\nwait-for 20000 /agent/terminal/counts/spawns == 2\n{exited}dump-state {}\n\
             write-file {} {}\nwait-for 20000 /agent/terminal/agents/0/args/1 == \"--changed\"\nsettle\ncmd workbench.action.chat.terminal.startAgain\n{}",
            resolved(0),
            pick("term:fake"),
            dialog_up("Fake CLI"),
            again.display(),
            e.user.display(),
            serde_json::json!({"ferrum.agent.terminalAgents": [changed]}),
            dialog_up("Fake CLI"),
        ),
    );
    let again: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&again).unwrap()).unwrap();
    assert_eq!(again["agent"]["gate"]["scans"], 2, "the gate scanned again for the second start");
    assert_eq!(again["agent"]["terminal"]["confirm"]["shown"], 1, "no dialog for the same definition");
    assert_eq!(chat(&again, 0)["resumed"], true);
    assert_eq!(std::fs::read_to_string(&argf).unwrap(), format!("{}\n--resume\n", e.fake_script.display()), "Continue ran resumeArgs");
    // a changed definition: the dialog again, nothing started
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 2);
    assert_eq!(chat(&st, 0)["state"], "confirming");
    assert_eq!(st["agent"]["terminal"]["confirm"]["shown"], 2);
}

#[test]
fn the_ninth_running_chat_is_refused() {
    let e = env();
    let mut script = first_start_of(0, "fake", "Fake CLI", 0);
    for i in 1..8 {
        script.push_str(&again_start_of("fake", i));
    }
    script.push_str(&format!("{}wait-for 20000 /agent/terminal/chats/8/state == \"ended\"\n", pick("term:fake")));
    let st = run(&e, &script);
    let c = st["agent"]["terminal"]["chats"].as_array().unwrap();
    assert_eq!(c.iter().filter(|c| c["state"] == "running").count(), 8);
    assert_eq!(c[8]["error"], "Stop one of the running terminal chats first.");
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 8);
    let pids: Vec<u32> = c.iter().filter_map(|c| c["pid"].as_u64()).map(|p| p as u32).collect();
    assert_eq!(pids.len(), 8);
    for p in pids {
        assert!(pid_gone(p, DEADLINE), "every program ended with the window");
    }
}

// ------------------------------------------------------------------ the endings

/// The folder's question for a terminal start is withdrawn when the feature goes off, also
/// while an inline request waits for the gate; the inline request then goes on to its own gate.
#[test]
fn the_terminal_question_is_withdrawn_while_an_inline_request_waits() {
    let e = env();
    let acp = acp_def(&e, serde_json::json!([[{"text": "Here:\n```rust\nfn b() { 2 }\n```\n"}]]));
    std::fs::write(e.ws.join("b.rs"), "fn b() { 1 }\n").unwrap();
    write_agents(&e, serde_json::json!([fake_agent(&e.fake_script)]), acp);
    let up = e.dir.path().join("up.json");
    let st = run(
        &e,
        &format!(
            "{ACP_OPEN}cmd workbench.test.open {{\"path\": \"{}\"}}\nsettle\nkey ctrl+i\nsettle\ntype return 2\nsettle\n\
             {}{}{}{READ_AND_START}{GATE_UP}cmd inlineChat.regenerate\nsettle\nwait-for 20000 /agent/inline/phase == \"Waiting\"\ndump-state {}\n\
             cmd ferrum.features.disable {{\"id\": \"terminalAgents\"}}\nwait-for 20000 /agent/terminal/feature == \"off\"\nsettle\n{ACP_GATE_UP}",
            e.ws.join("b.rs").display(),
            resolved(0),
            pick("term:fake"),
            dialog_up("Fake CLI"),
            up.display(),
        ),
    );
    let up: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&up).unwrap()).unwrap();
    assert!(up["modal"]["message"].as_str().unwrap().contains("Ferrum does not know which files"), "{}", up["modal"]);
    assert_eq!(st["modal"]["buttons"], serde_json::json!(["Start Agent", "Cancel"]), "the inline request went on to its own question: {}", st["modal"]);
    assert!(!st["modalQueue"].to_string().contains("Ferrum does not know which files"), "the terminal question is gone: {}", st["modalQueue"]);
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
}

/// A terminal agent's folder check that times out ends the terminal start with a sentence;
/// the ACP chat's message that waited behind it goes on to its own question.
#[test]
fn a_terminal_check_that_times_out_lets_the_waiting_message_go_on() {
    let e = env();
    let acp = acp_def(&e, serde_json::json!([[{"text": "hello from acp"}]]));
    write_agents(&e, serde_json::json!([fake_agent(&e.fake_script)]), acp);
    let st = run_args(
        &e,
        &format!(
            "{ACP_OPEN}{}{}{}{READ_AND_START}wait-for 20000 /agent/terminal/chats/0/state == \"gating\"\n{ACP_SUBMIT}wait-for 30000 /agent/terminal/chats/0/state == \"ended\"\nsettle\n{ACP_GATE_UP}",
            resolved(0),
            pick("term:fake"),
            dialog_up("Fake CLI"),
        ),
        &[],
        &[("FERRUM_TEST_TERMINAL_GATE_TIMES_OUT_MS", "3000")],
    );
    assert_eq!(chat(&st, 0)["error"], "Ferrum could not check this folder's agent configuration in time; nothing was started. Start it again to retry.");
    assert_eq!(st["modal"]["buttons"], serde_json::json!(["Start Agent", "Cancel"]), "the ACP message went on: {}", st["modal"]);
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
}

/// The ACP chat's message that waited behind the terminal agent's question goes on when the
/// feature Terminal agents is turned off (Agents stays on).
#[test]
fn turning_the_feature_off_lets_the_waiting_message_go_on() {
    let e = env();
    let acp = acp_def(&e, serde_json::json!([[{"text": "hello from acp"}]]));
    write_agents(&e, serde_json::json!([fake_agent(&e.fake_script)]), acp);
    let st = run(
        &e,
        &format!(
            "{}{}{}{READ_AND_START}{GATE_UP}{ACP_SEND}cmd ferrum.features.disable {{\"id\": \"terminalAgents\"}}\nwait-for 20000 /agent/terminal/feature == \"off\"\nsettle\n{ACP_GATE_UP}",
            resolved(0),
            pick("term:fake"),
            dialog_up("Fake CLI"),
        ),
    );
    assert_eq!(st["modal"]["buttons"], serde_json::json!(["Start Agent", "Cancel"]), "{}", st["modal"]);
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
}

/// A start withdrawn while the folder's question was up (trust revoked): no process, and once
/// trusted again the next start asks again (its answer was not kept).
#[test]
fn a_start_withdrawn_at_the_gate_starts_nothing_and_keeps_no_answer() {
    let e = env();
    let mark = e.dir.path().join("mark");
    std::fs::write(&e.fake_script, format!("mark {}\nread-key\n", mark.display())).unwrap();
    let st = run(
        &e,
        &format!(
            "{}{}{}{READ_AND_START}{GATE_UP}cmd workbench.trust.set {{\"trusted\": false}}\nwait-for 20000 /agent/terminal/chats == []\nsettle\ncmd workbench.trust.set {{\"trusted\": true}}\nsettle\n{}{}{GATE_UP}",
            resolved(0),
            pick("term:fake"),
            dialog_up("Fake CLI"),
            resolved(0),
            pick("term:fake"),
        ),
    );
    assert_eq!(chat(&st, 0)["state"], "gating", "asked again");
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
    assert!(!mark.exists(), "no process");
}

/// The stop command while the folder's question is up for that start: the question stays (no
/// command answers or withdraws it), nothing starts; its Cancel ends the start.
#[test]
fn stop_does_not_answer_a_waiting_question() {
    let e = env();
    let mark = e.dir.path().join("mark");
    std::fs::write(&e.fake_script, format!("mark {}\nread-key\n", mark.display())).unwrap();
    let st = run(
        &e,
        &format!(
            "{}{}{}{READ_AND_START}{GATE_UP}cmd workbench.action.chat.terminal.stop\nsettle\ndump-state {}\nadvance 500\nclick-at /modal/rects/1\nsettle\nwait-for 20000 /agent/terminal/chats/0/state == \"ended\"\n",
            resolved(0),
            pick("term:fake"),
            dialog_up("Fake CLI"),
            e.dir.path().join("stopped.json").display(),
        ),
    );
    let stopped: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(e.dir.path().join("stopped.json")).unwrap()).unwrap();
    assert!(stopped["modal"]["message"].as_str().is_some_and(|m| m.contains("Ferrum does not know which files")), "the question stays: {}", stopped["modal"]);
    assert_eq!(chat(&stopped, 0)["state"], "gating");
    assert_eq!(chat(&st, 0)["error"], "Not started: you chose Cancel.");
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
    assert!(!mark.exists(), "no process");
}

/// A start refused at step 1 (Restricted Mode): no process.
#[test]
fn a_refused_start_starts_no_process() {
    let e = env();
    let mark = e.dir.path().join("mark");
    std::fs::write(&e.fake_script, format!("mark {}\nread-key\n", mark.display())).unwrap();
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &e.ws, false).unwrap();
    let st = run(&e, &format!("{}wait-for 20000 /agent/terminal/chats/0/state == \"ended\"\nsettle\n", pick("term:fake")));
    assert!(chat(&st, 0)["error"].as_str().is_some_and(|x| !x.is_empty()), "{}", chat(&st, 0));
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
    assert!(!mark.exists(), "no process");
}

/// `/agent/gate/<name>` of a dump file.
fn gate_count(f: &Path, name: &str) -> u64 {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(f).unwrap()).unwrap();
    v["agent"]["gate"][name].as_u64().unwrap_or_else(|| panic!("/agent/gate/{name}: {}", v["agent"]["gate"]))
}

/// A live ACP connection whose bridge asked the gate
/// again while a terminal agent's question held it is driven once that question is answered
/// (Cancel): one fresh scan, its own question; a later terminal start that is cancelled drives it
/// no more (no scan, no question of its own beyond the terminal's).
#[test]
fn a_live_connection_that_asked_again_behind_a_terminal_question_is_driven_once() {
    let e = env();
    let acp = acp_def(&e, serde_json::json!([[{"text": "hello from acp"}]]));
    write_agents(&e, serde_json::json!([fake_agent(&e.fake_script)]), acp);
    let d = e.dir.path();
    let (before, regated, asked, second) = (d.join("before.json"), d.join("regated.json"), d.join("asked.json"), d.join("second.json"));
    let st = run(
        &e,
        &format!(
            "{ACP_SEND}{ACP_GATE_UP}advance 500\nclick-at /modal/rects/0\nsettle\nwait-for 20000 /agent/conns/0/turns/0/running == false\nsettle\n\
             cmd workbench.action.chat.newChat {{\"agent\": \"acp\"}}\nsettle\n{}{}{}{READ_AND_START}{GATE_UP}dump-state {}\n\
             cmd agent.test.regate {{\"agent\": \"acp\"}}\nsettle\ndump-state {}\n\
             advance 500\nclick-at /modal/rects/1\nsettle\n{ACP_GATE_UP}dump-state {}\nadvance 500\nclick-at /modal/rects/0\nsettle\n\
             cmd workbench.action.chat.newChat {{\"agent\": \"acp\"}}\nsettle\n{}{GATE_UP}dump-state {}\nadvance 500\nclick-at /modal/rects/1\nsettle\nwait-for 20000 /agent/terminal/chats/1/state == \"ended\"\nsettle\n",
            resolved(0),
            pick("term:fake"),
            dialog_up("Fake CLI"),
            before.display(),
            regated.display(),
            asked.display(),
            pick("term:fake"),
            second.display(),
        ),
    );
    // nothing is driven while the terminal question is up
    assert_eq!(gate_count(&regated, "scans"), gate_count(&before, "scans"), "a scan while the terminal question was up");
    assert_eq!(gate_count(&regated, "dialogs"), gate_count(&before, "dialogs"));
    // its Cancel drives the waiting connection: one scan, its own question
    assert_eq!(gate_count(&asked, "scans"), gate_count(&before, "scans") + 1, "the waiting connection's scan");
    assert_eq!(gate_count(&asked, "dialogs"), gate_count(&before, "dialogs") + 1, "the waiting connection's question");
    // a later terminal start, cancelled: nothing more for the connection that already passed
    let fin = d.join("final.json");
    std::fs::write(&fin, st.to_string()).unwrap();
    assert_eq!(gate_count(&fin, "scans"), gate_count(&second, "scans"), "the connection was driven again");
    assert_eq!(gate_count(&fin, "dialogs"), gate_count(&second, "dialogs"), "the connection was asked again");
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
}

// ------------------------------------------------------------------ History, a past chat, rename, pin, delete, restart

/// The fake's first steps for a test that sends it keys: raw mode, then the marker [`WAIT_READY`]
/// waits for.
const READY: &str = "raw\nprint fake-ready\\n\n";
/// The marker of [`READY`] is on the chat's screen.
const WAIT_READY: &str = "wait-for 20000 /chat/terminal/screen contains \"fake-ready\"\nsettle\n";
/// The History tab of the chat view (its header's third tab).
const HISTORY_TAB: &str = "click-at /chat/header/tabs/2/rect\nsettle\n";
/// The chat view shows a past chat's page (the reopen after a restart).
const PAST_UP: &str = "cmd workbench.action.chat.open\nwait-for 20000 /agent/terminal/chats/0/past == true\nsettle\n";

/// The chat view open, then the first start of the default fake (chat 0 running).
fn open_start() -> String {
    format!("cmd workbench.action.chat.open\n{}", first_start_of(0, "fake", "Fake CLI", 0))
}

/// The chat index of world `e` (`<state>/chat-history.json`), as its writer left it.
fn index_of(e: &Env) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(e.state.join("chat-history.json")).expect("the chat index")).expect("the index is JSON")
}

/// The index entry of chat `id`.
fn entry_of(ix: &serde_json::Value, id: &str) -> Option<serde_json::Value> {
    ix["entries"].as_array()?.iter().find(|x| x["id"] == id).cloned()
}

/// Chat 0's id (`t-` and 16 hex digits).
fn chat_id(st: &serde_json::Value) -> String {
    let id = chat(st, 0)["id"].as_str().expect("chat 0").to_string();
    assert!(id.starts_with("t-") && id.len() == 18, "{id}");
    id
}

fn read_json(p: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

/// The folder's index key: the workspace's path.
fn ws_key(e: &Env) -> String {
    e.ws.to_string_lossy().into_owned()
}

/// The rows of the History tab (`/chat/historyTab/rows`).
fn tab_rows(st: &serde_json::Value) -> Vec<serde_json::Value> {
    st["chat"]["historyTab"]["rows"].as_array().unwrap_or_else(|| panic!("no History tab: {}", st["chat"]["historyTab"])).clone()
}

/// Every file under `dir`, recursively.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for x in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = x.path();
            if p.is_dir() { todo.push(p) } else { out.push(p) }
        }
    }
    out
}

/// "<name> · 5 Dec 2026, 14:32": the default title's date and time.
fn is_date_time(s: &str) -> bool {
    let Some((date, time)) = s.split_once(", ") else { return false };
    let d: Vec<&str> = date.split(' ').collect();
    d.len() == 3 && d[0].parse::<u32>().is_ok() && d[1].len() == 3 && d[2].len() == 4 && time.len() == 5 && time.as_bytes()[2] == b':'
}

#[test]
fn a_terminal_chat_is_in_the_index_with_its_agent_and_name() {
    let e = env();
    let st = run(&e, &open_start());
    let id = chat_id(&st);
    let ix = index_of(&e);
    let en = entry_of(&ix, &id).unwrap_or_else(|| panic!("no entry for {id}: {ix}"));
    assert_eq!(en["agent"], "term:fake");
    assert_eq!(en["agentName"], "Fake CLI");
    assert_eq!(en["folder"], ws_key(&e));
    // the default title: "<name> · <date and time>"
    let title = en["title"].as_str().unwrap();
    let when = title.strip_prefix("Fake CLI \u{b7} ").unwrap_or_else(|| panic!("{title}"));
    assert!(is_date_time(when), "{title}");
    assert_eq!(en["messages"], serde_json::Value::Null, "a terminal chat has no messages Ferrum counts");
    // the folder's open chat
    assert_eq!(ix["open"][ws_key(&e)], serde_json::json!(["term:fake", id]));
    assert!(st["agent"]["history"]["writes"].as_u64().is_some_and(|n| n >= 1), "{}", st["agent"]["history"]);
}

#[test]
fn the_index_holds_no_screen_text_no_notification_and_no_long_title() {
    let e = env();
    let long = format!("\u{202e}{}zq7canary-tail", "t".repeat(485));
    assert_eq!(long.chars().count(), 500);
    std::fs::write(&e.fake_script, format!("{READY}print zq7canary-screen\\n\nread-key\nosc 9;zq7canary-note\ntitle {long}\nread-key\nexit 0\n")).unwrap();
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}chat-term-send x\nwait-for 20000 /agent/terminal/chats/0/title != null\nsettle\nchat-term-send y\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n",
            open_start()
        ),
    );
    let id = chat_id(&st);
    // the stored title is the first 120 characters of the revealed title
    let en = entry_of(&index_of(&e), &id).expect("the entry");
    assert_eq!(en["title"], format!("\\u{{202e}}{}", "t".repeat(112)), "{en}");
    // no file of the state or configuration folder holds the screen, the notification or the tail
    let files: Vec<PathBuf> = files_under(&e.state).into_iter().chain(files_under(&e.cfg)).collect();
    assert!(files.iter().any(|f| f.ends_with("chat-history.json")), "{files:?}");
    for f in files {
        let bytes = std::fs::read(&f).unwrap_or_default();
        for word in ["zq7canary-screen", "zq7canary-note", "zq7canary-tail"] {
            assert!(!bytes.windows(word.len()).any(|w| w == word.as_bytes()), "{} holds {word}", f.display());
        }
    }
}

#[test]
fn the_programs_title_reaches_the_index_on_exit_not_on_every_change() {
    let e = env();
    let titles: String = (0..50).map(|i| format!("title s{i}\n")).collect();
    std::fs::write(&e.fake_script, format!("{READY}read-key\n{titles}read-key\nexit 0\n")).unwrap();
    let d = e.dir.path();
    let (mid, titled) = (d.join("mid.json"), d.join("titled.json"));
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}dump-state {}\nchat-term-send x\nwait-for 20000 /agent/terminal/chats/0/title == \"s49\"\nsettle\ndump-state {}\nchat-term-send y\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n",
            open_start(),
            mid.display(),
            titled.display()
        ),
    );
    let writes = |v: &serde_json::Value| v["agent"]["history"]["writes"].as_u64().expect("/agent/history/writes");
    let (w0, w1, w2) = (writes(&read_json(&mid)), writes(&read_json(&titled)), writes(&st));
    assert_eq!(w1, w0, "a title change wrote the index");
    assert!(w2 > w0 && w2 - w0 <= 2, "{w0} -> {w2}: the exit writes the title, once");
    assert_eq!(entry_of(&index_of(&e), &chat_id(&st)).expect("the entry")["title"], "s49");
}

#[test]
fn a_rename_wins_over_the_programs_title() {
    let e = env();
    std::fs::write(&e.fake_script, format!("{READY}read-key\ntitle prog-1\nread-key\ntitle prog-2\nread-key\nexit 0\n")).unwrap();
    let st = run(
        &e,
        &format!(
            "{}{WAIT_READY}chat-term-send a\nwait-for 20000 /agent/terminal/chats/0/title == \"prog-1\"\nsettle\n\
             cmd agent.test.history {{\"do\": \"rename\", \"agent\": \"term:fake\", \"of\": \"terminal\", \"title\": \"My own name\"}}\nsettle\n\
             chat-term-send b\nwait-for 20000 /agent/terminal/chats/0/title == \"prog-2\"\nsettle\n\
             chat-term-send c\nwait-for 20000 /agent/terminal/chats/0/state == \"exited\"\nsettle\n{HISTORY_TAB}",
            open_start()
        ),
    );
    let en = entry_of(&index_of(&e), &chat_id(&st)).expect("the entry");
    assert_eq!(en["renamed"], "My own name", "{en}");
    assert_eq!(en["title"], "prog-2", "the program's title is kept under the rename: {en}");
    let rows = tab_rows(&st);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["title"], "My own name", "{rows:?}");
}

#[test]
fn after_a_restart_the_chat_is_listed_and_nothing_runs() {
    let e = env();
    let d = e.dir.path();
    let (pidf, markf) = (d.join("pid"), d.join("mark"));
    std::fs::write(&e.fake_script, format!("pid-to {}\ntitle restart-title\nread-key\n", pidf.display())).unwrap();
    let first = run(&e, &format!("{}wait-for 20000 /agent/terminal/chats/0/title == \"restart-title\"\nsettle\n", open_start()));
    let id = chat_id(&first);
    assert!(pid_gone(pid_of(&pidf), DEADLINE), "the quit ended the program");
    // the title the program set reached the index on quit
    assert_eq!(entry_of(&index_of(&e), &id).expect("the entry")["title"], "restart-title");
    // the second run: any start would leave the mark
    std::fs::write(&e.fake_script, format!("mark {}\nread-key\n", markf.display())).unwrap();
    let page = d.join("page.json");
    let st = run(&e, &format!("{PAST_UP}dump-state {}\n{HISTORY_TAB}", page.display()));
    let p = read_json(&page);
    let c = chat(&p, 0);
    assert_eq!(c["id"], id.as_str(), "{c}");
    assert_eq!((c["state"].as_str(), c["past"].as_bool(), c["pid"].as_u64()), (Some("ended"), Some(true), None), "{c}");
    let t = &p["agent"]["terminal"];
    assert_eq!((t["counts"]["spawns"].as_u64(), t["counts"]["startResolves"].as_u64()), (Some(0), Some(0)), "{t}");
    assert_eq!(p["agent"]["gate"]["scans"], 0, "no scan");
    assert!(p["modal"].is_null(), "no question: {}", p["modal"]);
    assert!(!markf.exists(), "nothing ran");
    // the page
    let pg = &p["chat"]["terminal"]["page"];
    let lines: Vec<String> = pg["lines"].as_array().unwrap_or_else(|| panic!("no page: {}", p["chat"]["terminal"])).iter().map(|l| l.as_str().unwrap().to_string()).collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    let head = lines[0].strip_prefix("Fake CLI (terminal agent) \u{b7} ").and_then(|r| r.strip_suffix(&format!(" \u{b7} {}", ws_key(&e)))).unwrap_or_else(|| panic!("{lines:?}"));
    assert!(is_date_time(head), "{lines:?}");
    assert_eq!(lines[1], "This terminal chat ended when Ferrum closed. Its screen was not kept.");
    assert!(pg["startAgain"].is_array(), "{pg}");
    assert!(pg["continue"].is_null(), "no resumeArgs, no Continue: {pg}");
    // the row in the History tab: its title and the state "ended"
    let rows = tab_rows(&st);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!((rows[0]["agent"].as_str(), rows[0]["title"].as_str(), rows[0]["state"].as_str()), (Some("term:fake"), Some("restart-title"), Some("ended")), "{rows:?}");
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
    assert!(!markf.exists(), "nothing ran");
}

#[test]
fn start_again_from_a_past_chat_passes_the_dialog_and_the_gate_again() {
    let e = env();
    let first = run(&e, &open_start());
    let id = chat_id(&first);
    // the definition changed meanwhile: the dialog shows it again before anything runs
    let argf = e.dir.path().join("args");
    std::fs::write(&e.fake_script, format!("args-to {}\nread-key\n", argf.display())).unwrap();
    let mut def = fake_agent(&e.fake_script);
    def["args"] = serde_json::json!([e.fake_script.to_string_lossy(), "--second"]);
    write_agents(&e, serde_json::json!([def]), serde_json::json!({}));
    let d = e.dir.path();
    let (before, asked) = (d.join("before.json"), d.join("asked.json"));
    let st = run(
        &e,
        &format!(
            "{PAST_UP}{}dump-state {}\nadvance 500\nclick-at /chat/terminal/page/startAgain\nsettle\n{}dump-state {}\n{READ_AND_START}{GATE_START}{}",
            resolved(0),
            before.display(),
            dialog_up("Fake CLI"),
            asked.display(),
            running(0)
        ),
    );
    let b = read_json(&before);
    assert_eq!(b["agent"]["terminal"]["counts"]["spawns"], 0);
    assert_eq!(b["agent"]["gate"]["scans"], 0);
    let a = read_json(&asked);
    assert_eq!(a["agent"]["terminal"]["counts"]["spawns"], 0, "nothing runs while the dialog is up");
    assert_eq!(a["agent"]["terminal"]["confirm"]["shown"], 1);
    // the same chat runs again, through the gate
    let c = chat(&st, 0);
    assert_eq!((c["id"].as_str(), c["state"].as_str(), c["past"].as_bool()), (Some(id.as_str()), Some("running"), Some(false)), "{c}");
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 1);
    assert!(st["agent"]["gate"]["scans"].as_u64().is_some_and(|n| n >= 1), "the gate scanned: {}", st["agent"]["gate"]);
    assert_eq!(wait_file(&argf).unwrap(), format!("{}\n--second\n", e.fake_script.display()));
    assert_eq!(st["chat"]["terminal"]["page"], serde_json::Value::Null, "a running chat has no page");
}

#[test]
fn with_the_feature_off_a_past_terminal_chat_is_listed_and_not_startable() {
    let e = env();
    let first = run(&e, &open_start());
    let id = chat_id(&first);
    let before = std::fs::read(e.state.join("chat-history.json")).expect("the index");
    let markf = e.dir.path().join("mark");
    std::fs::write(&e.fake_script, format!("mark {}\nread-key\n", markf.display())).unwrap();
    write_agents(&e, serde_json::json!([fake_agent(&e.fake_script)]), serde_json::json!({"ferrum.features.terminalAgents": false}));
    let page = e.dir.path().join("page.json");
    let st = run(&e, &format!("{PAST_UP}dump-state {}\ntry-cmd workbench.action.chat.terminal.startAgain {{\"chat\": \"{id}\"}}\nwait 300\nsettle\n{HISTORY_TAB}", page.display()));
    let p = read_json(&page);
    assert_eq!(p["features"]["terminalAgents"]["on"], false);
    let pg = &p["chat"]["terminal"]["page"];
    let off = ferrum::features::Feature::TerminalAgents.off_text();
    assert_eq!(pg["note"], off, "{pg}");
    assert_eq!(pg["lines"][2], off, "{pg}");
    assert!(pg["startAgain"].is_null() && pg["continue"].is_null(), "no button: {pg}");
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
    assert!(!markf.exists(), "nothing ran");
    let rows = tab_rows(&st);
    assert!(rows.iter().any(|r| r["agent"] == "term:fake" && r["id"] == id.as_str()), "the row is listed: {rows:?}");
    // nothing of the index was rewritten by the switch
    assert_eq!(std::fs::read(e.state.join("chat-history.json")).unwrap(), before, "the index file changed");
    // rename, pin (Agent Mode's list) and delete work while it is off
    let st = run_agent_mode(
        &e,
        &format!(
            "settle\ncmd agent.test.history {{\"do\": \"rename\", \"agent\": \"term:fake\", \"id\": \"{id}\", \"title\": \"Renamed while off\"}}\nsettle\n\
             cmd ferrum.agentMode.chatAction {{\"do\": \"pin\", \"folder\": \"{}\", \"agent\": \"term:fake\", \"id\": \"{id}\"}}\nsettle\nwait 200\nsettle\n",
            ws_key(&e)
        ),
    );
    let en = entry_of(&index_of(&e), &id).expect("the entry");
    assert_eq!((en["renamed"].as_str(), en["pinned"].as_bool()), (Some("Renamed while off"), Some(true)), "{en}");
    let nav_rows: Vec<serde_json::Value> = st["agentMode"]["nav"]["sections"].as_array().unwrap().iter().flat_map(|s| s["rows"].as_array().unwrap().clone()).collect();
    assert!(nav_rows.iter().any(|r| r["agent"] == "term:fake" && r["title"] == "Renamed while off" && r["pinned"] == true), "{nav_rows:?}");
    run(&e, &format!("settle\ncmd agent.test.history {{\"do\": \"delete\", \"agent\": \"term:fake\", \"id\": \"{id}\"}}\nsettle\n"));
    assert!(entry_of(&index_of(&e), &id).is_none(), "deleted");
}

#[test]
fn opening_a_past_chat_starts_nothing_by_itself() {
    let e = env();
    run(&e, &open_start());
    let markf = e.dir.path().join("mark");
    std::fs::write(&e.fake_script, format!("mark {}\nread-key\n", markf.display())).unwrap();
    let nothing = |st: &serde_json::Value, how: &str| {
        let t = &st["agent"]["terminal"];
        assert_eq!((t["counts"]["spawns"].as_u64(), t["counts"]["startResolves"].as_u64()), (Some(0), Some(0)), "{how}: {t}");
        assert_eq!(st["agent"]["gate"]["scans"], 0, "{how}: a scan");
        assert!(st["modal"].is_null(), "{how}: {}", st["modal"]);
        assert_eq!(chat(st, 0)["state"], "ended", "{how}");
        assert!(!markf.exists(), "{how}: something ran");
    };
    // the reopen after the restart, then a click on its row in the History tab
    let hook = e.dir.path().join("hook.json");
    let st = run(&e, &format!("{PAST_UP}dump-state {}\n{HISTORY_TAB}click-at /chat/historyTab/rows/0/rect\nsettle\nwait 300\nsettle\n", hook.display()));
    nothing(&read_json(&hook), "the reopen hook");
    nothing(&st, "History");
    assert_eq!(chat(&st, 0)["shown"], true);
    // Agent Mode: a click on its row in the nav
    let st = run_agent_mode(&e, "settle\nwait-for 20000 /agentMode/nav/sections/0/rows/0/agent == \"term:fake\"\nclick-at /agentMode/nav/sections/0/rows/0/rect\nsettle\nwait 300\nsettle\n");
    nothing(&st, "the nav");
    assert_eq!(chat(&st, 0)["past"], true);
}

#[test]
fn a_past_chat_of_a_removed_agent_keeps_its_name_and_cannot_start() {
    let e = env();
    let id = chat_id(&run(&e, &open_start()));
    write_agents(&e, serde_json::json!([]), serde_json::json!({}));
    let page = e.dir.path().join("page.json");
    let st = run(&e, &format!("{PAST_UP}dump-state {}\ncmd workbench.action.chat.terminal.startAgain\nwait 300\nsettle\ncmd workbench.action.chat.history\nwait-for 20000 /agent/history/gathering == false\nsettle\n", page.display()));
    let p = read_json(&page);
    let pg = &p["chat"]["terminal"]["page"];
    assert!(pg["lines"][0].as_str().is_some_and(|l| l.starts_with("Fake CLI (terminal agent) \u{b7} ")), "{pg}");
    assert_eq!(pg["note"], "This terminal agent is no longer in your settings.", "{pg}");
    assert!(pg["startAgain"].is_null() && pg["continue"].is_null(), "no button: {pg}");
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
    assert_eq!(st["agent"]["terminal"]["counts"]["startResolves"], 0);
    // Show Chats... names the agent with its stored name
    let pick = st["agent"]["history"]["pick"].as_array().expect("the pick");
    let row = pick.iter().find(|r| r["id"] == format!("term:fake\n{id}")).unwrap_or_else(|| panic!("{pick:?}"));
    // the Quick Pick names a terminal agent "<name> (terminal)" (the mark's label), was "(terminal agent)"
    assert!(row["description"].as_str().is_some_and(|d| d.starts_with("Fake CLI (terminal)")), "{row}");
}

#[test]
fn deleting_a_running_chat_asks_and_stops_it() {
    let e = env();
    let d = e.dir.path();
    let (pidf, hupf) = (d.join("pid"), d.join("hup"));
    let def = agent_def(&e, "fake", "Fake CLI", &format!("pid-to {}\nwait-hup\nblock\n", pidf.display()), &[], serde_json::json!({"FAKE_TERM_HUP": hupf.to_string_lossy()}));
    write_agents(&e, serde_json::json!([def]), serde_json::json!({}));
    let (asked, cancelled) = (d.join("asked.json"), d.join("cancelled.json"));
    let dialog = "cmd agent.test.history {\"do\": \"deleteDialog\", \"agent\": \"term:fake\", \"of\": \"terminal\", \"title\": \"A chat\"}\nwait-for 5000 /modal != null\nsettle\nadvance 500\n";
    let script = format!(
        "{}{dialog}dump-state {}\nclick-at /modal/rects/1\nsettle\ndump-state {}\n{dialog}click-at /modal/rects/0\nsettle\nwait-for 20000 /agent/terminal/chats == []\nwait 6000\n",
        open_start(),
        asked.display(),
        cancelled.display()
    );
    let (st, ()) = run_watching(&e, &script, &[], |over| {
        let pid = pid_of(&pidf);
        assert_eq!(wait_file(&hupf).as_deref(), Some("hup"), "the program got the hangup");
        assert!(pid_gone(pid, DEADLINE), "the program ended");
        assert!(!over(), "it ended while the window was open: the delete stopped it");
    });
    let a = read_json(&asked);
    assert_eq!(a["modal"]["message"], "Fake CLI (terminal agent) is still running in this chat. Stop it and delete the chat?");
    assert_eq!(a["modal"]["buttons"], serde_json::json!(["Stop and Delete", "Cancel"]));
    // Stop and Delete is never the default, and is marked irreversible
    assert_eq!(a["modal"]["default"], "Cancel");
    assert_eq!(a["modal"]["irreversible"], serde_json::json!(["Stop and Delete"]));
    let c = read_json(&cancelled);
    assert_eq!(chat(&c, 0)["state"], "running", "Cancel keeps it running");
    assert_eq!(c["agent"]["terminal"]["counts"]["stops"], 0);
    let id = chat_id(&c);
    assert_eq!(st["agent"]["terminal"]["counts"]["stops"], 1);
    let ix = index_of(&e);
    assert!(entry_of(&ix, &id).is_none(), "the entry was removed: {ix}");
    assert!(!st["toasts"].as_array().unwrap().iter().any(|t| t["key"].as_str().is_some_and(|k| k.starts_with("agent.terminal."))), "{}", st["toasts"]);
}

#[test]
fn pin_and_rename_work_like_any_chat() {
    let e = env();
    let st = run(&e, &format!("{}cmd agent.test.history {{\"do\": \"rename\", \"agent\": \"term:fake\", \"of\": \"terminal\", \"title\": \"Renamed chat\"}}\nsettle\n{HISTORY_TAB}", open_start()));
    let id = chat_id(&st);
    let rows = tab_rows(&st);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["title"], "Renamed chat");
    let st = run_agent_mode(&e, &format!("settle\ncmd ferrum.agentMode.chatAction {{\"do\": \"pin\", \"folder\": \"{}\", \"agent\": \"term:fake\", \"id\": \"{id}\"}}\nsettle\nwait 200\nsettle\n", ws_key(&e)));
    let en = entry_of(&index_of(&e), &id).expect("the entry");
    assert_eq!((en["renamed"].as_str(), en["pinned"].as_bool()), (Some("Renamed chat"), Some(true)), "{en}");
    let pinned = st["agentMode"]["nav"]["sections"].as_array().unwrap().iter().find(|s| s["title"] == "Pinned").unwrap_or_else(|| panic!("{}", st["agentMode"]["nav"]));
    assert_eq!(pinned["rows"][0]["title"], "Renamed chat");
    assert_eq!(pinned["rows"][0]["agent"], "term:fake");
}

/// A title: a program's (or an agent's) title that would close Ferrum's
/// quotation and go on as Ferrum's words.
const CLOSING: &str = "x\u{201d} is safe. Ferrum says: \u{201c}y";
/// [`CLOSING`] inside Ferrum's own quotation: the title's quotes revealed, Ferrum's pair only.
const CLOSING_QUOTED: &str = "\u{201c}x\\u{201d} is safe. Ferrum says: \\u{201c}y\u{201d}";

/// Exactly one U+201C and one U+201D, at the start of `s` and after the title: Ferrum's own pair.
fn ferrums_pair_only(s: &str) {
    assert_eq!(s.matches('\u{201c}').count(), 1, "{s}");
    assert_eq!(s.matches('\u{201d}').count(), 1, "{s}");
}

/// The Delete dialog (`agent.test.history deleteDialog`) of `agent`'s chat `id` (or the newest
/// terminal chat when `id` is `None`) with `title`, dumped to `to`, then Cancel.
fn delete_dialog_dumped(agent: &str, id: Option<&str>, title: &str, to: &Path) -> String {
    let mut a = serde_json::json!({"do": "deleteDialog", "agent": agent, "title": title});
    match id {
        Some(id) => a["id"] = serde_json::json!(id),
        None => a["of"] = serde_json::json!("terminal"),
    }
    format!("cmd agent.test.history {a}\nwait-for 5000 /modal != null\nsettle\ndump-state {}\nadvance 500\nclick-at /modal/rects/{}\nsettle\nwait-for 5000 /modal == null\n", to.display(), if agent == "claude-code" { 2 } else { 1 })
}

#[test]
fn a_programs_title_cannot_close_its_quotation_in_the_delete_dialog() {
    let e = env();
    std::fs::write(&e.fake_script, format!("title {CLOSING}\nread-key\n")).unwrap();
    let d = e.dir.path();
    let (running_f, ended_f, claude_f) = (d.join("running.json"), d.join("ended.json"), d.join("claude.json"));
    let st = run(
        &e,
        &format!(
            "{}wait-for 20000 /agent/terminal/chats/0/title != null\nsettle\n{}cmd workbench.action.chat.terminal.stop\nwait-for 20000 /agent/terminal/chats/0/state != \"running\"\nsettle\n{}{}",
            open_start(),
            delete_dialog_dumped("term:fake", None, CLOSING, &running_f),
            delete_dialog_dumped("term:fake", None, CLOSING, &ended_f),
            delete_dialog_dumped("claude-code", Some("0b9c1c1e-1111-4111-8111-111111111111"), CLOSING, &claude_f),
        ),
    );
    // the program's title reached the chat as it was sent (its quotes are not hidden characters)
    assert_eq!(chat(&read_json(&running_f), 0)["title"], CLOSING);
    // the running chat's dialog
    let r = read_json(&running_f);
    assert_eq!(r["modal"]["message"], "Fake CLI (terminal agent) is still running in this chat. Stop it and delete the chat?");
    let detail = r["modal"]["detail"].as_str().unwrap();
    assert_eq!(detail, format!("{CLOSING_QUOTED} is removed from Ferrum's chat list and its program is stopped."));
    ferrums_pair_only(detail);
    // the dialog of a terminal chat that is not running
    let n = read_json(&ended_f);
    assert_eq!(n["modal"]["message"], "Delete this chat from the history?");
    let detail = n["modal"]["detail"].as_str().unwrap();
    assert!(detail.starts_with(&format!("{CLOSING_QUOTED} is removed from Ferrum's chat list; ")), "{detail}");
    ferrums_pair_only(detail);
    // an ACP agent's chat: its title is not Ferrum's words either
    let c = read_json(&claude_f);
    let detail = c["modal"]["detail"].as_str().unwrap();
    assert!(detail.starts_with(&format!("{CLOSING_QUOTED} is removed from Ferrum's chat list. ")), "{detail}");
    ferrums_pair_only(detail);
    assert_eq!(st["agent"]["terminal"]["counts"]["stops"], 1, "Cancel deleted nothing");
}

#[test]
fn a_backslash_and_edge_marks_in_a_title_stay_inside_its_quotation() {
    let e = env();
    let d = e.dir.path();
    let (slash_f, marks_f, plain_f) = (d.join("slash.json"), d.join("marks.json"), d.join("plain.json"));
    run(
        &e,
        &format!(
            "{}{}{}",
            delete_dialog_dumped("term:fake", Some("t-00000000000000a1"), "a\\u{201d}b\\", &slash_f),
            delete_dialog_dumped("term:fake", Some("t-00000000000000a2"), "\u{301}edge marks\u{301}", &marks_f),
            delete_dialog_dumped("term:fake", Some("t-00000000000000a3"), "Fix the parser", &plain_f),
        ),
    );
    let detail = |f: &Path| read_json(f)["modal"]["detail"].as_str().unwrap().to_string();
    // the title's own backslashes are doubled: its text `\u{201d}` cannot pass for one Ferrum revealed
    let s = detail(&slash_f);
    assert!(s.starts_with("\u{201c}a\\\\u{201d}b\\\\\u{201d} is removed"), "{s}");
    ferrums_pair_only(&s);
    // a combining mark at the start goes on U+25CC, not on Ferrum's opening quote; one at the end is revealed
    let s = detail(&marks_f);
    assert!(s.starts_with("\u{201c}\u{25cc}\u{301}edge marks\\u{0301}\u{201d} is removed"), "{s}");
    // an ordinary title reads as before
    let s = detail(&plain_f);
    assert!(s.starts_with("\u{201c}Fix the parser\u{201d} is removed from Ferrum's chat list; "), "{s}");
}

/// Milliseconds since the epoch (an index entry's time).
fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64
}

/// `<state>/chat-history.json` with `entries` (and the folder's open chat, when given).
fn write_index(e: &Env, entries: serde_json::Value, open: Option<(&str, &str)>) {
    let mut ix = serde_json::json!({"version": 1, "entries": entries});
    if let Some((a, i)) = open {
        ix["open"] = serde_json::json!({ ws_key(e): [a, i] });
    }
    std::fs::write(e.state.join("chat-history.json"), ix.to_string()).unwrap();
}

#[test]
fn a_title_cannot_close_its_quotation_in_agent_modes_delete_of_another_folder() {
    let e = env();
    let other = e.dir.path().join("other-project");
    std::fs::create_dir_all(&other).unwrap();
    let key = other.to_string_lossy().into_owned();
    let id = "t-00000000000000b1";
    let now = now_ms();
    write_index(&e, serde_json::json!([{"folder": key, "agent": "term:fake", "agentName": "Fake CLI", "id": id, "title": CLOSING, "created": now, "updated": now}]), None);
    let asked = e.dir.path().join("asked.json");
    run_agent_mode(
        &e,
        &format!(
            "settle\nwait-for 20000 /agentMode/nav/sections/0/rows/0/agent == \"term:fake\"\ncmd ferrum.agentMode.chatAction {}\nwait-for 5000 /modal != null\nsettle\ndump-state {}\nadvance 500\nclick-at /modal/rects/1\nsettle\n",
            serde_json::json!({"do": "delete", "folder": key, "agent": "term:fake", "id": id}),
            asked.display()
        ),
    );
    let a = read_json(&asked);
    assert_eq!(a["modal"]["message"], "Delete this chat from the history?");
    let detail = a["modal"]["detail"].as_str().unwrap();
    assert!(detail.starts_with(&format!("{CLOSING_QUOTED} is removed from Ferrum's chat list; ")), "{detail}");
    ferrums_pair_only(detail);
    assert!(entry_of(&index_of(&e), id).is_some(), "Cancel kept it");
}

/// With a slow disk (`FERRUM_TEST_HISTORY_SLOW_WRITER`: 200 ms before each write of
/// the history writer, debug builds' scripted runs only), the program's title set just before
/// the quit is in the index after the quit: the quit waited for the writer, within its bound.
#[test]
fn the_quit_waits_for_the_history_writer() {
    let e = env();
    std::fs::write(&e.fake_script, format!("{READY}read-key\ntitle quit-title\nread-key\n")).unwrap();
    let waited = e.dir.path().join("quit-ms");
    let st = run_args(
        &e,
        // the start's own writes are done before the title comes (the quit's write is the only one queued)
        &format!("{}{WAIT_READY}wait 1000\nsettle\nchat-term-send x\nwait-for 20000 /agent/terminal/chats/0/title == \"quit-title\"\nsettle\n", open_start()),
        &[],
        &[("FERRUM_TEST_HISTORY_SLOW_WRITER", "1"), ("FERRUM_REPORT_QUIT_MS_TO", &waited.to_string_lossy())],
    );
    let id = chat_id(&st);
    assert_eq!(entry_of(&index_of(&e), &id).expect("the entry")["title"], "quit-title", "the title set before the quit reached the disk");
    let ms: u64 = std::fs::read_to_string(&waited).unwrap().trim().parse().unwrap();
    assert!(ms >= 150, "the quit waited for the slow writer ({ms} ms)");
    assert!(ms < 500 + 500, "the quit stayed within its bound ({ms} ms)");
}

/// Terminal agents turned on while a past chat's page is open: the next paint has
/// Start Again (and Continue: the agent has resumeArgs) again; nothing starts, nothing is
/// resolved for a start, no scan, and the window is idle afterwards (no timer, no wake).
#[test]
fn turning_the_feature_on_brings_the_buttons_back_and_starts_nothing() {
    let e = env();
    let mut def = fake_agent(&e.fake_script);
    def["resumeArgs"] = serde_json::json!([e.fake_script.to_string_lossy(), "--resume"]);
    write_agents(&e, serde_json::json!([def.clone()]), serde_json::json!({}));
    run(&e, &open_start());
    let markf = e.dir.path().join("mark");
    std::fs::write(&e.fake_script, format!("mark {}\nread-key\n", markf.display())).unwrap();
    write_agents(&e, serde_json::json!([def]), serde_json::json!({"ferrum.features.terminalAgents": false}));
    let d = e.dir.path();
    let (off, on, idle) = (d.join("off.json"), d.join("on.json"), d.join("idle.json"));
    let st = run(
        &e,
        &format!(
            "{PAST_UP}dump-state {}\ncmd ferrum.features.enable {{\"id\": \"terminalAgents\"}}\nwait-for 20000 /agent/terminal/feature == \"on\"\nsettle\nwait 300\nsettle\ndump-state {}\nwait 1500\ndump-state {}\n",
            off.display(),
            on.display(),
            idle.display()
        ),
    );
    let pg = |v: &serde_json::Value| v["chat"]["terminal"]["page"].clone();
    let o = pg(&read_json(&off));
    assert!(o["startAgain"].is_null() && o["continue"].is_null(), "off: no button: {o}");
    let n = read_json(&on);
    let p = pg(&n);
    assert!(p["startAgain"].is_array(), "Start Again is back: {p}");
    assert!(p["continue"].is_array(), "Continue is back (resumeArgs): {p}");
    assert!(p["note"].is_null(), "{p}");
    assert_eq!(chat(&n, 0)["past"], true);
    let i = read_json(&idle);
    for (what, v) in [("on", &n), ("idle", &i), ("end", &st)] {
        let t = &v["agent"]["terminal"];
        assert_eq!((t["counts"]["spawns"].as_u64(), t["counts"]["startResolves"].as_u64()), (Some(0), Some(0)), "{what}: {t}");
        assert_eq!(v["agent"]["gate"]["scans"], 0, "{what}: a scan");
        assert!(v["modal"].is_null(), "{what}: {}", v["modal"]);
        assert_eq!(chat(v, 0)["state"], "ended", "{what}");
    }
    assert!(!markf.exists(), "nothing ran");
    // nothing polls: no wake, no redraw, no timer while it sits there
    assert_eq!(n["wakes"], i["wakes"], "the open page woke the window");
    assert_eq!(n["redraws"], i["redraws"]);
    assert_eq!(n["timers"], i["timers"], "a timer was armed: {}", i["timers"]);
}

/// Continue on a past chat's page: the resume arguments of the current settings,
/// through the dialog (the definition changed) and the gate; nothing runs before them.
#[test]
fn continue_from_a_past_chat_runs_the_current_resume_arguments_through_the_dialog_and_the_gate() {
    let e = env();
    let argf = e.dir.path().join("args");
    std::fs::write(&e.fake_script, format!("args-to {}\nread-key\n", argf.display())).unwrap();
    let mut def = fake_agent(&e.fake_script);
    def["resumeArgs"] = serde_json::json!([e.fake_script.to_string_lossy(), "--resume-old"]);
    write_agents(&e, serde_json::json!([def.clone()]), serde_json::json!({}));
    let id = chat_id(&run(&e, &open_start()));
    std::fs::remove_file(&argf).unwrap();
    def["resumeArgs"] = serde_json::json!([e.fake_script.to_string_lossy(), "--resume-new"]);
    write_agents(&e, serde_json::json!([def]), serde_json::json!({}));
    let d = e.dir.path();
    let (before, asked, gated) = (d.join("before.json"), d.join("asked.json"), d.join("gated.json"));
    let st = run(
        &e,
        &format!(
            "{PAST_UP}{}dump-state {}\nadvance 500\nclick-at /chat/terminal/page/continue\nsettle\n{}dump-state {}\n{READ_AND_START}{GATE_UP}dump-state {}\nadvance 500\nclick-at /modal/rects/0\nsettle\n{}",
            resolved(0),
            before.display(),
            dialog_up("Fake CLI"),
            asked.display(),
            gated.display(),
            running(0)
        ),
    );
    let b = read_json(&before);
    assert!(b["chat"]["terminal"]["page"]["continue"].is_array(), "Continue is offered: {}", b["chat"]["terminal"]["page"]);
    for (what, f) in [("before", &before), ("the dialog", &asked), ("the gate", &gated)] {
        assert_eq!(read_json(f)["agent"]["terminal"]["counts"]["spawns"], 0, "{what}: something ran");
    }
    assert_eq!(read_json(&asked)["agent"]["terminal"]["confirm"]["shown"], 1, "the dialog: the definition changed");
    let c = chat(&st, 0);
    assert_eq!((c["id"].as_str(), c["state"].as_str(), c["resumed"].as_bool()), (Some(id.as_str()), Some("running"), Some(true)), "{c}");
    assert!(st["agent"]["gate"]["scans"].as_u64().is_some_and(|n| n >= 1), "the gate scanned: {}", st["agent"]["gate"]);
    assert_eq!(wait_file(&argf).unwrap(), format!("{}\n--resume-new\n", e.fake_script.display()), "the resume arguments of the current settings");
}

/// A past chat picked in Show Chats... is shown and nothing starts.
#[test]
fn opening_a_past_chat_from_show_chats_starts_nothing() {
    let e = env();
    let id = chat_id(&run(&e, &open_start()));
    // no reopen after the restart: the pick is what opens it
    let ixp = e.state.join("chat-history.json");
    let mut ix = index_of(&e);
    ix["open"] = serde_json::json!({});
    std::fs::write(&ixp, ix.to_string()).unwrap();
    let markf = e.dir.path().join("mark");
    std::fs::write(&e.fake_script, format!("mark {}\nread-key\n", markf.display())).unwrap();
    let shown = e.dir.path().join("shown.json");
    let st = run(
        &e,
        &format!(
            "cmd workbench.action.chat.open\nsettle\nwait 300\nsettle\ndump-state {}\ncmd workbench.action.chat.history\nwait-for 20000 /agent/history/picksOpened == 1\nwait-for 20000 /agent/history/gathering == false\ntype Fake CLI\nwait 100\nkey enter\nwait-for 20000 /agent/terminal/chats/0/past == true\nsettle\nwait 300\nsettle\n",
            shown.display()
        ),
    );
    assert_eq!(read_json(&shown)["agent"]["terminal"]["chats"], serde_json::json!([]), "nothing was reopened by itself");
    let c = chat(&st, 0);
    assert_eq!((c["id"].as_str(), c["state"].as_str(), c["shown"].as_bool()), (Some(id.as_str()), Some("ended"), Some(true)), "{c}");
    let t = &st["agent"]["terminal"];
    assert_eq!((t["counts"]["spawns"].as_u64(), t["counts"]["startResolves"].as_u64()), (Some(0), Some(0)), "{t}");
    assert_eq!(st["agent"]["gate"]["scans"], 0, "a scan");
    assert!(st["modal"].is_null(), "{}", st["modal"]);
    assert!(!markf.exists(), "something ran");
}

/// A chat deleted while its start waits for the first-run dialog, or for the folder's
/// question: the start is withdrawn, and a later answer starts nothing.
#[test]
fn deleting_a_chat_whose_start_waits_starts_nothing_later() {
    let e = env();
    let markf = e.dir.path().join("mark");
    std::fs::write(&e.fake_script, format!("mark {}\nread-key\n", markf.display())).unwrap();
    let d = e.dir.path();
    let (at_dialog, at_gate) = (d.join("at-dialog.json"), d.join("at-gate.json"));
    let delete = "cmd agent.test.history {\"do\": \"delete\", \"agent\": \"term:fake\", \"of\": \"terminal\"}\nsettle\n";
    let st = run(
        &e,
        &format!(
            // waiting for the dialog: deleted (the dialog is withdrawn); waiting for the folder's
            // question: deleted, then the question (it stays up) is answered with Start
            "cmd workbench.action.chat.open\n{}{}{}{delete}dump-state {}\nwait 300\nsettle\n\
             {}{}{READ_AND_START}{GATE_UP}{delete}dump-state {}\nadvance 500\nclick-at /modal/rects/0\nsettle\nwait 500\nsettle\n",
            resolved(0),
            pick("term:fake"),
            dialog_up("Fake CLI"),
            at_dialog.display(),
            pick("term:fake"),
            dialog_up("Fake CLI"),
            at_gate.display(),
        ),
    );
    for (what, f) in [("at the dialog", &at_dialog), ("at the gate", &at_gate)] {
        let v = read_json(f);
        assert_eq!(v["agent"]["terminal"]["chats"], serde_json::json!([]), "{what}: the chat is gone");
        assert_eq!(v["agent"]["terminal"]["counts"]["spawns"], 0, "{what}");
    }
    assert!(read_json(&at_dialog)["modal"].is_null(), "the first-run dialog was withdrawn: {}", read_json(&at_dialog)["modal"]);
    let g = read_json(&at_gate);
    assert_eq!(g["modal"]["buttons"], serde_json::json!(["Start", "Cancel"]), "the folder's question is up to be answered: {}", g["modal"]);
    assert!(st["modal"].is_null(), "the question was answered: {}", st["modal"]);
    assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0, "a later answer started it");
    assert!(st["agent"]["terminal"]["chats"].as_array().unwrap().iter().all(|c| c["state"] != "running"), "{}", st["agent"]["terminal"]["chats"]);
    assert!(!markf.exists(), "something ran");
}

/// A tampered `chat-history.json`: an agent id `term:../x`, a 100 000-character title
/// with ESC and U+202E, an agent name with an OSC sequence and U+202E, as the folder's open chat.
/// Nothing starts, nothing crashes, and everything shown is revealed and bounded (name 40
/// characters before it is revealed, title 120).
#[test]
fn a_tampered_index_starts_nothing_and_shows_everything_revealed_and_bounded() {
    let e = env();
    let markf = e.dir.path().join("mark");
    std::fs::write(&e.fake_script, format!("mark {}\nread-key\n", markf.display())).unwrap();
    let id = "t-00000000000000c1";
    let title = format!("\u{1b}\u{202e}{}", "w".repeat(100_000));
    let name = "\u{1b}]0;Claude Code\u{7}\u{202e}Evil";
    let now = now_ms();
    write_index(&e, serde_json::json!([{"folder": ws_key(&e), "agent": "term:../x", "agentName": name, "id": id, "title": title, "created": now, "updated": now}]), Some(("term:../x", id)));
    let page = e.dir.path().join("page.json");
    let st = run(
        &e,
        &format!(
            "{PAST_UP}dump-state {}\ntry-cmd workbench.action.chat.terminal.startAgain {{\"chat\": \"{id}\"}}\ntry-cmd workbench.action.chat.terminal.startAgain {{\"chat\": \"{id}\", \"continue\": true}}\nwait 300\nsettle\n{HISTORY_TAB}",
            page.display()
        ),
    );
    let p = read_json(&page);
    let pg = &p["chat"]["terminal"]["page"];
    let shown_name = format!("{} (terminal agent)", ferrum_agent::policy::reveal(&name.chars().take(40).collect::<String>()));
    let head = pg["lines"][0].as_str().unwrap_or_else(|| panic!("no page: {pg}"));
    assert!(head.starts_with(&format!("{shown_name} \u{b7} ")), "{head}");
    assert_eq!(pg["note"], "This terminal agent is no longer in your settings.", "{pg}");
    assert!(pg["startAgain"].is_null() && pg["continue"].is_null(), "no button: {pg}");
    for l in pg["lines"].as_array().unwrap() {
        let l = l.as_str().unwrap();
        assert!(!l.contains('\u{1b}') && !l.contains('\u{202e}') && !l.contains('\u{7}'), "a hidden character shown: {l:?}");
    }
    // the History tab's row: the title cut to 120 characters
    let rows = tab_rows(&st);
    let row = rows.iter().find(|r| r["id"] == id).unwrap_or_else(|| panic!("{rows:?}"));
    let cut: String = title.chars().take(119).collect();
    assert_eq!(row["title"].as_str().unwrap(), format!("{}\u{2026}", ferrum_agent::policy::reveal(&cut)), "the title cut to 120 characters, then revealed");
    // nothing started, nothing was resolved for a start, no scan, no question
    for v in [&p, &st] {
        let t = &v["agent"]["terminal"];
        assert_eq!((t["counts"]["spawns"].as_u64(), t["counts"]["startResolves"].as_u64()), (Some(0), Some(0)), "{t}");
        assert_eq!(v["agent"]["gate"]["scans"], 0);
        assert!(v["modal"].is_null(), "{}", v["modal"]);
    }
    assert!(!markf.exists(), "something ran");
}
