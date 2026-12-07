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
