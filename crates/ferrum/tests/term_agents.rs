//! Terminal agents: the fake terminal agent and its harness
//! Later tasks add their suites as `term_agents_*.rs` beside this file; this one
//! holds the smoke test of the fake itself.
#![cfg(unix)]

#[path = "term_env/mod.rs"]
mod term_env;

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
    assert_eq!(t["agents"][0]["why"], "ferrum-no-such-agent was not found on your PATH.", "{}", t["agents"][0]);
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
