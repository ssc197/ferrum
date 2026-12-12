//! The server starts the host user's shell by its own
//! rules, whatever the client asks: an absolute `shell` or the login shell, the folder as a
//! plain terminal's, the login environment without any `FERRUM_` name (nor `FERRUM_REMOTE`),
//! OSC 52 denied, killed with the server together with its background jobs, no frame while
//! hidden; `chat` beside a terminal-agent field or a client variable is refused. A plain
//! terminal is as before.
//!
//! The server is started through `env -i` with an environment built from scratch (a temp
//! `HOME`, `PATH` of the system folders and the test's own `bin`, and a canary `FERRUM_` name);
//! the programs are `sh` scripts in a private temp dir. A guard kills every process whose
//! command line names the test's temp dir on every exit path, and every wait has a deadline.
#![cfg(target_os = "linux")]

#[path = "../../ferrum-remote/tests/common/mod.rs"]
mod common;

use common::*;
use ferrum_remote::msg_types::*;
use ferrum_remote::*;
use ferrum_remote_proto::wire::Bytes;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn server_bin() -> String {
    std::env::var("FERRUM_E2E_SERVER").unwrap_or_else(|_| env!("CARGO_BIN_EXE_ferrum-server").to_string())
}

/// Failure timeout of a start, an exit or a file (the machine may be loaded).
const DEADLINE: Duration = Duration::from_secs(20);
/// The refusal of `chat` beside a terminal-agent field (`ferrum-server`'s `term::CHAT_NOT_AN_AGENT`).
const NOT_AN_AGENT: &str = "refused: a terminal in a chat cannot carry the fields of a terminal agent; nothing was started";
/// The refusal of a `shell` that is not an absolute path (`term::CHAT_RELATIVE_SHELL`).
const RELATIVE_SHELL: &str = "refused: the shell of a terminal in a chat must be an absolute path; nothing was started";
/// The refusal of a chat terminal's client variables (`term::CHAT_NO_ENV`).
const NO_ENV: &str = "refused: a terminal in a chat cannot carry environment variables; nothing was started";
/// The canary `FERRUM_` name the server process is always started with.
const CANARY: (&str, &str) = ("FERRUM_ZQ7CANARY", "zq7canary-env");

struct T {
    e: Option<Env>,
    /// How the server was started (a raw client starts one more the same way).
    spec: SpawnSpec,
    _x: tempfile::TempDir,
    base: PathBuf,
    ws: PathBuf,
    bin: PathBuf,
}

impl T {
    fn e(&self) -> &Env {
        self.e.as_ref().expect("env")
    }

    fn finish(mut self) {
        sweep(&self.base);
        if let Some(e) = self.e.take() {
            e.finish();
        }
    }
}

impl Drop for T {
    /// Every exit path: no process of this test outlives it.
    fn drop(&mut self) {
        sweep(&self.base);
    }
}

/// SIGKILL to every process group whose leader's command line names a file under `base`
/// (the test's programs; `sleep` children are in their group), then to every remaining
/// process that names `base`. Only processes of this test match: `base` is a fresh temp dir.
fn sweep(base: &Path) {
    let needle = base.to_string_lossy().into_owned();
    for _ in 0..2 {
        let Ok(rd) = std::fs::read_dir("/proc") else { return };
        for d in rd.flatten() {
            let Some(pid) = d.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else { continue };
            let Ok(cmd) = std::fs::read(format!("/proc/{pid}/cmdline")) else { continue };
            if !String::from_utf8_lossy(&cmd).contains(&needle) {
                continue;
            }
            // SAFETY: plain signal syscalls on a process of this test (and its group).
            unsafe {
                if pgid_of(pid) == Some(pid) {
                    libc::killpg(pid, libc::SIGKILL);
                }
                libc::kill(pid, libc::SIGKILL);
            }
        }
    }
}

fn pgid_of(pid: i32) -> Option<i32> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &s[s.rfind(')')? + 2..];
    rest.split_whitespace().nth(2)?.parse().ok()
}

/// The session id of `pid` (`/proc/<pid>/stat` field 6).
fn sid_of(pid: i32) -> Option<i32> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &s[s.rfind(')')? + 2..];
    rest.split_whitespace().nth(3)?.parse().ok()
}

/// The processes a job-control shell of this test started and wrote down (its own pid, then its
/// background jobs'): SIGKILL to each on every exit path, by pid, and only while it is still in
/// the shell's session (so a recycled pid is never signalled).
struct Jobs {
    shell: i32,
    jobs: Vec<i32>,
}

impl Drop for Jobs {
    fn drop(&mut self) {
        for &p in self.jobs.iter().chain([&self.shell]) {
            if p > 1 && sid_of(p) == Some(self.shell) {
                // SAFETY: plain signal syscall on a process this test started (checked above).
                unsafe {
                    libc::kill(p, libc::SIGKILL);
                }
            }
        }
    }
}

/// A chat shell with job control (`set -m`) that starts each of `cmds` in the background (each
/// its own process group, in the shell's session), writes down its pid and theirs and waits.
/// Returns the shell started, and the pids once written (checked: each job leads its own group
/// in the shell's session).
fn job_shell(t: &T, name: &str, cmds: &[&str]) -> (Started, Jobs) {
    let out = t.base.join(format!("{name}.pids"));
    let sh = t.bin.join(name);
    let starts: String = cmds.iter().map(|c| format!("{c} &\npids=\"$pids $!\"\n")).collect();
    script(&sh, &format!("set -m\npids=$$\n{starts}echo \"$pids\" > {o}.tmp; mv {o}.tmp {o}\nwait", o = out.display()));
    let s = start(t, chat_open(t, Some(&sh), &[])).unwrap();
    let pids: Vec<i32> = read_when(&out).split_whitespace().map(|p| p.parse().unwrap()).collect();
    let jobs = Jobs { shell: pids[0], jobs: pids[1..].to_vec() };
    assert_eq!(jobs.shell, s.pid as i32, "the shell wrote its pid");
    assert_eq!(jobs.jobs.len(), cmds.len(), "every job's pid");
    assert_eq!(sid_of(jobs.shell), Some(jobs.shell), "the shell leads its session");
    for &j in &jobs.jobs {
        assert_eq!(pgid_of(j), Some(j), "the job leads its own process group");
        assert_eq!(sid_of(j), Some(jobs.shell), "the job is in the shell's session");
    }
    (s, jobs)
}

/// Gone: no such process, or a zombie nobody reaped yet.
fn gone(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(s) => s.rfind(')').and_then(|i| s[i + 2..].chars().next()) == Some('Z'),
    }
}

/// The children of `pid` (from `/proc/<pid>/task/*/children`).
fn children(pid: i32) -> Vec<i32> {
    let mut v = Vec::new();
    if let Ok(rd) = std::fs::read_dir(format!("/proc/{pid}/task")) {
        for t in rd.flatten() {
            let s = std::fs::read_to_string(t.path().join("children")).unwrap_or_default();
            v.extend(s.split_whitespace().filter_map(|p| p.parse::<i32>().ok()));
        }
    }
    v
}

/// The `ferrum-ptywatch` watchers that guard terminal child `pid`.
fn watchers_of(pid: u32) -> Vec<i32> {
    let want = format!("--ferrum-ptywatch\0{pid}\0");
    let mut v = Vec::new();
    if let Ok(rd) = std::fs::read_dir("/proc") {
        for d in rd.flatten() {
            let Some(p) = d.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else { continue };
            if std::fs::read(format!("/proc/{p}/cmdline")).is_ok_and(|c| String::from_utf8_lossy(&c).contains(&want)) {
                v.push(p);
            }
        }
    }
    v
}

/// The watchers of terminal child `pid` once one is visible (up to [`DEADLINE`]; an empty list
/// after that). (`posix_spawn` returns once the watcher's exec has begun, which
/// can be before its new command line is readable in `/proc` on a loaded machine; a watcher
/// that is really missing still gives an empty list, so the count asserted is unchanged.)
fn watchers_when_started(pid: u32) -> Vec<i32> {
    let end = Instant::now() + DEADLINE;
    loop {
        let w = watchers_of(pid);
        if !w.is_empty() || Instant::now() >= end {
            return w;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A server started with `env -i` and only: `HOME` (the test's), `PATH` (the test's `bin`, then
/// the system folders), the XDG folders in the temp dir, `SHELL` (`shell`, or `/bin/sh`), the
/// canary `FERRUM_` name and `extra`. With `profile`, the login environment capture is ON and
/// reads it as the test HOME's `.profile` (`/bin/sh -l -i`); otherwise it is off.
fn setup_full(extra: &[(&str, &str)], profile: Option<&str>, shell: Option<&dyn Fn(&Path) -> String>) -> T {
    let x = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(x.path()).unwrap();
    let (ws, bin, home) = (base.join("ws"), base.join("bin"), base.join("home"));
    for d in [&ws, &bin, &home] {
        std::fs::create_dir_all(d).unwrap();
    }
    if let Some(p) = profile {
        std::fs::write(home.join(".profile"), p).unwrap();
    }
    let shell = shell.map_or_else(|| "/bin/sh".to_string(), |f| f(&bin));
    let mut env: Vec<(String, String)> = vec![
        ("HOME".into(), home.display().to_string()),
        ("PATH".into(), format!("{}:/usr/bin:/bin", bin.display())),
        ("XDG_DATA_HOME".into(), base.display().to_string()),
        ("XDG_CONFIG_HOME".into(), base.display().to_string()),
        ("SHELL".into(), shell),
        (CANARY.0.into(), CANARY.1.into()),
    ];
    if profile.is_none() {
        env.push(("FERRUM_SERVER_NO_LOGIN_ENV".into(), "1".into()));
    }
    env.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    let mut spec = SpawnSpec::direct("/usr/bin/env");
    spec.args = std::iter::once("-i".into()).chain(env.iter().map(|(k, v)| format!("{k}={v}").into())).chain([server_bin().into(), "--stdio".into()]).collect();
    T { e: Some(Env::new(spec.clone(), None)), spec, _x: x, base, ws, bin }
}

fn setup() -> T {
    setup_full(&[], None, None)
}

fn rp_of(p: &Path) -> RemotePath {
    rp(&p.to_string_lossy())
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A script that writes its whole environment to `out` (atomically, ending in `end`).
fn envdump(t: &T, name: &str, out: &Path) -> PathBuf {
    let p = t.bin.join(name);
    script(&p, &format!("env > {o}.tmp; echo end >> {o}.tmp; mv {o}.tmp {o}", o = out.display()));
    p
}

/// A chat terminal's open message as the client builds it: `shell` (`None`: the login shell),
/// the folder as `cwd`, `notify`, nothing else.
fn chat_open(t: &T, shell: Option<&Path>, args: &[&str]) -> OpenTerminal {
    OpenTerminal {
        shell: shell.map(|p| p.display().to_string()),
        args: args.iter().map(|a| a.to_string()).collect(),
        cwd: Some(rp_of(&t.ws)),
        env: vec![],
        cols: 80,
        rows: 24,
        scrollback: 1000,
        osc52: 0,
        visibility: 0,
        agent_host: 0,
        expect: None,
        gate: None,
        notify: true,
        expect_launch: LaunchW::default(),
        chat: true,
    }
}

/// An ordinary terminal's open message: `/bin/sh -c <script>` in the folder.
fn plain_open(t: &T, script: &str) -> OpenTerminal {
    OpenTerminal { shell: Some("/bin/sh".into()), args: vec!["-c".into(), script.into()], notify: false, chat: false, ..chat_open(t, None, &[]) }
}

struct Started {
    term: RemoteTerminal,
    pid: u32,
    events: Vec<RemoteTermEvent>,
}

/// Open `o`; wait for the start (`Ok`) or the failure (`Err`: the text the client shows).
fn start(t: &T, o: OpenTerminal) -> Result<Started, String> {
    let mut term = RemoteTerminal::open(&t.e().conn, o, t.e().waker.clone());
    let mut events = Vec::new();
    let end = Instant::now() + DEADLINE;
    loop {
        for e in term.poll() {
            match e {
                RemoteTermEvent::Failed(m) => return Err(m),
                e => events.push(e),
            }
        }
        if let Some(pid) = events.iter().find_map(|e| if let RemoteTermEvent::Started { pid } = e { Some(*pid) } else { None }) {
            return Ok(Started { term, pid, events });
        }
        assert!(Instant::now() < end, "no start and no failure");
        let _ = t.e().rx.recv_timeout(Duration::from_millis(50));
    }
}

/// Every event up to the exit (inclusive).
fn to_exit(t: &T, s: &mut Started) -> Vec<RemoteTermEvent> {
    let mut out = std::mem::take(&mut s.events);
    let end = Instant::now() + DEADLINE;
    while !out.iter().any(|e| matches!(e, RemoteTermEvent::Exit(_) | RemoteTermEvent::Failed(_))) {
        assert!(Instant::now() < end, "no exit: {out:?}");
        let _ = t.e().rx.recv_timeout(Duration::from_millis(50));
        out.extend(s.term.poll());
    }
    out
}

/// Start `o`, wait for its exit; the events.
fn run(t: &T, o: OpenTerminal) -> Result<Vec<RemoteTermEvent>, String> {
    let mut s = start(t, o)?;
    Ok(to_exit(t, &mut s))
}

fn read_when(path: &Path) -> String {
    let end = Instant::now() + DEADLINE;
    loop {
        if let Ok(s) = std::fs::read_to_string(path)
            && s.ends_with('\n')
        {
            return s;
        }
        assert!(Instant::now() < end, "the output file was not written");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_gone(pids: &[i32], within: Duration) -> Result<(), Vec<i32>> {
    let end = Instant::now() + within;
    loop {
        let left: Vec<i32> = pids.iter().copied().filter(|p| !gone(*p)).collect();
        if left.is_empty() {
            return Ok(());
        }
        if Instant::now() >= end {
            return Err(left);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The names of an `env` dump, and the `FERRUM_` ones among them (any case).
fn ferrum_names(env: &str) -> (Vec<String>, Vec<String>) {
    let names: Vec<String> = env.lines().filter_map(|l| l.split_once('=').map(|(k, _)| k.to_string())).collect();
    let ferrum = names.iter().filter(|n| n.to_ascii_uppercase().starts_with("FERRUM_")).cloned().collect();
    (names, ferrum)
}

/// No `shell`: the server's `$SHELL` (absolute) runs, in the folder, with the arguments as
/// sent; it is watched (`die_with_parent`) and `Opened.info` is empty.
#[test]
fn a_chat_terminal_starts_the_login_shell_in_the_folder() {
    let t = setup_full(&[], None, Some(&|bin: &Path| bin.join("loginshell").display().to_string()));
    let out = t.base.join("out");
    script(&t.bin.join("loginshell"), &format!("printf '%s|%s|%s|%s\\n' \"$0\" \"$(pwd)\" \"$1\" \"$2\" > {o}.tmp; mv {o}.tmp {o}; exec sleep 1000", o = out.display()));
    let s = start(&t, chat_open(&t, None, &["zq7-a", "b c"])).unwrap();
    assert_eq!(read_when(&out), format!("{}|{}|zq7-a|b c\n", t.bin.join("loginshell").display(), t.ws.display()));
    assert_eq!(s.term.info(), "");
    assert_eq!(watchers_of(s.pid).len(), 1, "one watcher: the shell dies with the server");
    drop(s);
    // an absolute `shell` the client sends wins over `$SHELL`
    let out2 = t.base.join("out2");
    script(&t.bin.join("usershell"), &format!("printf '%s\\n' \"$(pwd)\" > {o}.tmp; mv {o}.tmp {o}", o = out2.display()));
    run(&t, chat_open(&t, Some(&t.bin.join("usershell")), &[])).unwrap();
    assert_eq!(read_when(&out2), format!("{}\n", t.ws.display()));
    t.finish();
}

/// No terminal in a chat gets the Vault's address or a key. A server started
/// with `FERRUM_VAULT_URL` (and the same name in other cases), other `FERRUM_` names and the
/// canary starts a chat shell whose environment has none of them, in any case.
#[test]
fn the_vault_address_is_never_inherited() {
    let url = "http://127.0.0.1:9/zq7canary-vault";
    let extra = [("FERRUM_VAULT_URL", url), ("ferrum_vault_url", url), ("Ferrum_Vault_Url", url), ("FERRUM_OTHER_SETTING", "zq7canary-other"), ("ferrum_lower", "zq7canary-lower")];
    let t = setup_full(&extra, None, None);
    let out = t.base.join("out");
    let sh = envdump(&t, "envdump", &out);
    run(&t, chat_open(&t, Some(&sh), &[])).unwrap(); // no client variable (refused now)
    let env = read_when(&out);
    let (names, ferrum) = ferrum_names(&env);
    assert!(names.iter().any(|n| n == "PATH") && names.iter().any(|n| n == "HOME"), "the dump is the shell's environment: {names:?}");
    assert!(ferrum.is_empty(), "FERRUM_ names reached the chat shell: {ferrum:?}");
    assert!(!env.contains("zq7canary"), "a FERRUM_ value reached the chat shell");
    t.finish();
}

/// The login environment capture ON (as on a real host): neither a `FERRUM_` name the server
/// was started with nor one the rc file exports (also mixed case, also the Vault's address in
/// three spellings, also `FERRUM_REMOTE`) reaches the chat shell; and the server adds no
/// `FERRUM_REMOTE`. An ordinary rc variable does (control). (was
/// `no_ferrum_name_of_the_login_environment_or_the_client_reaches_the_shell`; a client's
/// variables are refused now: `a_chat_terminal_with_client_variables_is_refused`.)
#[test]
fn no_ferrum_name_of_the_login_environment_reaches_the_shell() { // renamed
    let profile = "export ferrum_from_rc=zq7canary-rc\nexport Ferrum_Rc_Mixed=zq7canary-rc2\nexport FERRUM_RC_UPPER=zq7canary-rc3\nexport PLAIN_FROM_RC=yes\n\
        export FERRUM_VAULT_URL=http://127.0.0.1:1/zq7canary-rc4\nexport ferrum_vault_url=http://127.0.0.1:1/zq7canary-rc5\n\
        export Ferrum_Vault_Url=http://127.0.0.1:1/zq7canary-rc6\nexport FERRUM_REMOTE=zq7canary-rc7\n"; // changed
    let url = "http://127.0.0.1:1/zq7canary-srv2";
    let extra = [("FERRUM_FROM_SERVER", "zq7canary-srv"), ("FERRUM_VAULT_URL", url), ("ferrum_vault_url", url), ("Ferrum_Vault_Url", url)];
    let t = setup_full(&extra, Some(profile), None);
    let out = t.base.join("out");
    let sh = envdump(&t, "envdump", &out);
    run(&t, chat_open(&t, Some(&sh), &[])).unwrap(); // no client variable (refused now)
    let env = read_when(&out);
    let (names, ferrum) = ferrum_names(&env);
    assert!(names.iter().any(|n| n == "PLAIN_FROM_RC"), "control: the login environment was captured and passed on: {names:?}");
    assert!(ferrum.is_empty(), "FERRUM_ names reached the chat shell: {ferrum:?}");
    assert!(!env.contains("zq7canary"));
    // and without any client variable: the server adds no `FERRUM_REMOTE` itself
    let out2 = t.base.join("out2");
    let sh2 = envdump(&t, "envdump2", &out2);
    run(&t, chat_open(&t, Some(&sh2), &[])).unwrap();
    let (_, ferrum) = ferrum_names(&read_when(&out2));
    assert!(ferrum.is_empty(), "FERRUM_ names reached the chat shell: {ferrum:?}");
    t.finish();
}

/// A `shell` that is not an absolute path (a bare name found on `PATH`, a relative path, an
/// empty text) is refused with one fixed sentence that holds no program; nothing runs.
#[test]
fn a_relative_program_is_refused() {
    let t = setup();
    let marker = t.base.join("ran");
    script(&t.bin.join("zq7relshell"), &format!("touch {}", marker.display()));
    for shell in ["zq7relshell", "bin/zq7relshell", "./zq7relshell", ""] {
        let mut o = chat_open(&t, None, &[]);
        o.shell = Some(shell.into());
        o.cwd = Some(rp_of(&t.base));
        let r = start(&t, o).map(|s| s.pid);
        assert_eq!(r, Err(RELATIVE_SHELL.to_string()), "shell {shell:?}");
    }
    std::thread::sleep(Duration::from_millis(300));
    assert!(!marker.exists(), "nothing ran");
    t.finish();
}

/// `chat` together with any terminal-agent field (`agent_host`, a gate, `expect`, a non-empty
/// `expect_launch`) is refused with one fixed sentence; nothing runs.
#[test]
fn chat_together_with_the_agent_fields_is_refused() {
    let t = setup();
    let marker = t.base.join("ran");
    let sh = t.bin.join("markshell");
    script(&sh, &format!("touch {}", marker.display()));
    let gate = AgentGateW { tag: "term:fake terminal".into(), accepted: None, once: false, decision: 0 };
    let mut cases = Vec::new();
    let mut o = chat_open(&t, Some(&sh), &[]);
    o.agent_host = 7;
    cases.push(("agent_host", o));
    let mut o = chat_open(&t, Some(&sh), &[]);
    o.gate = Some(gate);
    cases.push(("gate", o));
    let mut o = chat_open(&t, Some(&sh), &[]);
    o.expect = Some(rp_of(&sh));
    cases.push(("expect", o));
    let mut o = chat_open(&t, Some(&sh), &[]);
    o.expect_launch = LaunchW(vec![Bytes(sh.display().to_string().into_bytes())]);
    cases.push(("expect_launch", o));
    for (what, o) in cases {
        let r = start(&t, o).map(|s| s.pid);
        assert_eq!(r, Err(NOT_AN_AGENT.to_string()), "{what}");
    }
    std::thread::sleep(Duration::from_millis(300));
    assert!(!marker.exists(), "nothing ran");
    t.finish();
}

/// OSC 52 is denied for a chat terminal, also when the open message or a later `TermOsc52`
/// asks for it; an ordinary terminal that asks still gets it (control).
#[test]
fn osc52_is_denied_for_a_chat_terminal_even_when_asked() {
    let t = setup();
    let body = r"sleep 0.5; printf '\033]52;c;enE3Y2xpcA==\007'; sleep 0.3";
    let sh = t.bin.join("clipshell");
    script(&sh, body);
    let mut o = chat_open(&t, Some(&sh), &[]);
    o.osc52 = 1;
    let mut s = start(&t, o).unwrap();
    s.term.set_osc52_policy(ferrum_term::Osc52Policy::Allow);
    let evs = to_exit(&t, &mut s);
    assert!(!evs.iter().any(|e| matches!(e, RemoteTermEvent::ClipboardStore(_))), "{evs:?}");
    assert!(evs.iter().any(|e| matches!(e, RemoteTermEvent::ClipboardStoreBlocked { .. })), "{evs:?}");
    let mut o = plain_open(&t, body);
    o.osc52 = 1;
    let evs = run(&t, o).unwrap();
    assert!(evs.iter().any(|e| matches!(e, RemoteTermEvent::ClipboardStore(c) if c == "zq7clip")), "ordinary terminal: {evs:?}");
    drop(s);
    t.finish();
}

/// Closing the channel ends the shell and its group, also one that ignores hangup; and when
/// the server itself dies (SIGKILL: none of its code runs), the watcher kills them.
#[test]
fn a_dropped_channel_kills_the_shell_even_if_it_ignores_hangup() {
    let t = setup();
    let sh = t.bin.join("hupshell");
    script(&sh, "trap '' HUP; sleep 1000; echo survived");
    let group = |t: &T, s: &Started| -> Vec<i32> {
        let pid = s.pid as i32;
        let end = Instant::now() + DEADLINE;
        loop {
            let c = children(pid);
            if !c.is_empty() {
                return [vec![pid], c].concat();
            }
            assert!(Instant::now() < end, "the script did not start sleep");
            let _ = t.e().rx.recv_timeout(Duration::from_millis(20));
        }
    };
    // the channel closes
    let s = start(&t, chat_open(&t, Some(&sh), &[])).unwrap();
    let pids = group(&t, &s);
    drop(s);
    assert_eq!(wait_gone(&pids, Duration::from_secs(5)), Ok(()), "alive 5 s after the close");
    // the server dies
    let s = start(&t, chat_open(&t, Some(&sh), &[])).unwrap();
    let pids = group(&t, &s);
    let watchers = watchers_when_started(s.pid);
    t.e().conn.kill();
    assert_eq!(wait_gone(&pids, Duration::from_secs(5)), Ok(()), "alive 5 s after the server died");
    assert_eq!(watchers.len(), 1, "one watcher");
    assert_eq!(wait_gone(&watchers, Duration::from_secs(5)), Ok(()), "the watcher exits");
    drop(s);
    t.finish();
}

/// A chat terminal opened hidden sends no frame while the shell writes, also when a client
/// message (a resize, a palette) would otherwise send one; shown again, its screen comes.
#[test]
fn a_hidden_chat_terminal_sends_no_frame() {
    let t = setup();
    let sh = t.bin.join("chattyshell");
    script(&sh, "for i in 1 2 3 4 5 6 7 8; do echo zq7-line$i; sleep 0.1; done; exec sleep 1000");
    let mut o = chat_open(&t, Some(&sh), &[]);
    o.visibility = 2;
    let mut s = start(&t, o).unwrap();
    let end = Instant::now() + Duration::from_millis(2500);
    let mut nudged = false;
    while Instant::now() < end {
        let _ = t.e().rx.recv_timeout(Duration::from_millis(50));
        s.events.extend(s.term.poll());
        if !nudged && Instant::now() + Duration::from_millis(1000) > end {
            s.term.resize(81, 24);
            s.term.set_palette(ferrum_term::Palette::default());
            nudged = true;
        }
    }
    assert_eq!(s.term.frames(), 0, "a frame of a hidden chat terminal was sent");
    // shown again (the client's state was visible: hide, then show)
    s.term.set_visibility(ferrum_term::Visibility::Hidden);
    s.term.set_visibility(ferrum_term::Visibility::Visible);
    let end = Instant::now() + DEADLINE;
    while s.term.frames() == 0 {
        assert!(Instant::now() < end, "no frame after the chat was shown");
        let _ = t.e().rx.recv_timeout(Duration::from_millis(50));
        s.events.extend(s.term.poll());
    }
    drop(s);
    t.finish();
}

/// An ordinary terminal (`chat` false, `agent_host` 0) is as before: the server's `PATH` as it
/// is, `FERRUM_REMOTE=1` (the terminal panel's), no `Opened.info`, no watcher, the cwd as asked.
#[test]
fn a_plain_terminal_is_unchanged() {
    let t = setup();
    let out = t.base.join("out");
    std::fs::create_dir_all(t.ws.join("sub")).unwrap();
    let mut o = plain_open(&t, &format!("printf '%s|%s|%s\\n' \"$PATH\" \"$FERRUM_REMOTE\" \"$(pwd)\" > {}; exec sleep 1000", out.display()));
    o.cwd = Some(rp_of(&t.ws.join("sub")));
    let s = start(&t, o).unwrap();
    assert_eq!(read_when(&out), format!("{}:/usr/bin:/bin|1|{}/sub\n", t.bin.display(), t.ws.display()));
    assert_eq!(s.term.info(), "");
    assert_eq!(watchers_of(s.pid), Vec::<i32>::new(), "no watcher for an ordinary terminal");
    drop(s);
    t.finish();
}

/// The server announces `terminal-chat`, and with it its rules hold: a relative program is
/// refused and a chat shell has no `FERRUM_` name.
#[test]
fn the_server_announces_terminal_chat() {
    let t = setup();
    assert!(t.e().info.caps.iter().any(|c| c == "terminal-chat"), "{:?}", t.e().info.caps);
    let mut o = chat_open(&t, None, &[]);
    o.shell = Some("sh".into());
    assert_eq!(start(&t, o).map(|s| s.pid), Err(RELATIVE_SHELL.to_string()));
    let out = t.base.join("out");
    let sh = envdump(&t, "envdump", &out);
    run(&t, chat_open(&t, Some(&sh), &[])).unwrap();
    let (_, ferrum) = ferrum_names(&read_when(&out));
    assert!(ferrum.is_empty(), "FERRUM_ names reached the chat shell: {ferrum:?}");
    t.finish();
}

/// A chat terminal carries no variable of the client: any (an ordinary
/// one, a `FERRUM_` one, `FERRUM_REMOTE`, the Vault's address) is refused with one fixed
/// sentence that names none of them; nothing runs. (The client sends none.)
#[test]
fn a_chat_terminal_with_client_variables_is_refused() {
    let t = setup();
    let marker = t.base.join("ran");
    let sh = t.bin.join("markshell");
    script(&sh, &format!("touch {}", marker.display()));
    for (k, v) in [("PLAIN_FROM_CLIENT", "yes"), ("FERRUM_FROM_CLIENT", "zq7canary-cl"), ("Ferrum_Client_Mixed", "zq7canary-cl2"), ("FERRUM_REMOTE", "zq7canary-remote"), ("FERRUM_VAULT_URL", "http://127.0.0.1:1/zq7canary")] {
        let mut o = chat_open(&t, Some(&sh), &[]);
        o.env = vec![(k.into(), v.into())];
        let r = start(&t, o).map(|s| s.pid);
        assert_eq!(r, Err(NO_ENV.to_string()), "a client variable");
    }
    std::thread::sleep(Duration::from_millis(300));
    assert!(!marker.exists(), "nothing ran");
    t.finish();
}

/// A server whose `terminal-chat` is hidden by the debug switch behaves like a
/// protocol 19 server: it does not list the capability and `chat` is not honoured (a plain
/// terminal: `FERRUM_REMOTE` and its own `FERRUM_` names, no watcher).
#[test]
fn a_server_without_terminal_chat_starts_a_plain_terminal() {
    let t = setup_full(&[("FERRUM_SERVER_WITHOUT_CAPS", "terminal-chat")], None, None);
    assert!(!t.e().info.caps.iter().any(|c| c == "terminal-chat"), "{:?}", t.e().info.caps);
    let out = t.base.join("out");
    let sh = t.bin.join("plainshell");
    script(&sh, &format!("env > {o}.tmp; echo end >> {o}.tmp; mv {o}.tmp {o}; exec sleep 1000", o = out.display()));
    // the client refuses to send `chat` to this server (nothing is sent:
    // `RemoteTerminal::open`); what the server would do with it is shown through a raw link
    assert_eq!(start(&t, chat_open(&t, Some(&sh), &[])).map(|s| s.pid), Err("Reconnect to update the Ferrum server to use Terminal here.".to_string()));
    let raw = Raw::start(&t);
    let pid = raw.open(chat_open(&t, Some(&sh), &[]));
    let (names, _) = ferrum_names(&read_when(&out));
    assert!(names.iter().any(|n| n == "FERRUM_REMOTE") && names.iter().any(|n| n == CANARY.0), "a plain terminal's environment: {names:?}");
    assert_eq!(watchers_of(pid), Vec::<i32>::new(), "no watcher: a plain terminal");
    drop(raw);
    t.finish();
}

/// A raw client on its own server, started as the test's (`T::spec`): the protocol's
/// own link, no `ferrum_remote::Connection`, so an `OpenTerminal` is sent exactly as given (the
/// confused client the server's own rules are tested against; `RemoteTerminal::open` refuses
/// `chat` to a server without `terminal-chat`).
struct Raw {
    link: ferrum_remote_proto::Link,
    rx: std::sync::mpsc::Receiver<(u32, Msg)>,
    child: std::process::Child,
}

struct Fwd(std::sync::Mutex<std::sync::mpsc::Sender<(u32, Msg)>>);

impl ferrum_remote_proto::Handler for Fwd {
    fn message(&self, link: &ferrum_remote_proto::Link, chan: u32, m: Msg, size: u32) {
        link.consumed(chan, size);
        let _ = self.0.lock().unwrap().send((chan, m));
    }
    fn closed(&self, _reason: &str) {}
}

impl Raw {
    /// The server, its `Welcome` waited for.
    fn start(t: &T) -> Raw {
        let mut child = std::process::Command::new(&t.spec.program)
            .args(&t.spec.args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("the server");
        let (stdin, stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let opts = ferrum_remote_proto::LinkOptions { preamble_scan: 64 * 1024, ..Default::default() };
        let link = ferrum_remote_proto::Link::start(stdout, stdin, std::sync::Arc::new(Fwd(std::sync::Mutex::new(tx))), opts).expect("the link");
        use ferrum_remote_proto::version::{MIN_COMPATIBLE, PROTOCOL_VERSION};
        link.send(ferrum_remote_proto::frame::CONTROL, &Msg::Hello(Hello { proto: PROTOCOL_VERSION, min_compat: MIN_COMPATIBLE, build_id: "raw".into(), version: "0".into(), caps: Vec::new() }));
        let raw = Raw { link, rx, child };
        let w = raw.next(|m| matches!(m, Msg::Welcome(_)));
        let Msg::Welcome(w) = w else { unreachable!() };
        assert!(!w.caps.iter().any(|c| c == "terminal-chat"), "{:?}", w.caps);
        raw
    }

    /// The next message `want` matches, within [`DEADLINE`].
    fn next(&self, want: impl Fn(&Msg) -> bool) -> Msg {
        let end = Instant::now() + DEADLINE;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok((_, m)) if want(&m) => return m,
                Ok(_) => {}
                Err(e) => panic!("no such message from the server: {e}"),
            }
        }
    }

    /// `o` on a new channel; the pid the server started (`Opened`).
    fn open(&self, o: OpenTerminal) -> u32 {
        self.link.send(1, &Msg::OpenTerminal(o));
        match self.next(|m| matches!(m, Msg::Opened(_) | Msg::Error(_))) {
            Msg::Opened(o) => o.pid,
            m => panic!("not opened: {m:?}"),
        }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        self.link.close("done");
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A chat shell has job control: `cmd &` runs in its own process group, in
/// the shell's session. Closing the channel stops it too (the shell's group alone would not).
#[test]
fn a_dropped_channel_stops_the_shells_background_jobs() {
    let t = setup();
    let (s, jobs) = job_shell(&t, "jobshell", &["sleep 1000"]);
    drop(s);
    assert_eq!(wait_gone(&jobs.jobs, Duration::from_secs(5)), Ok(()), "the background job is alive 5 s after the close");
    assert_eq!(wait_gone(&[jobs.shell], Duration::from_secs(5)), Ok(()), "the shell is alive 5 s after the close");
    drop(jobs);
    t.finish();
}

/// When the server dies (SIGKILL: none of its code runs), the watcher stops
/// the shell's background jobs too, not only the shell's own process group.
#[test]
fn a_killed_server_stops_the_shells_background_jobs() {
    let t = setup();
    let (s, jobs) = job_shell(&t, "jobshell", &["sleep 1000", "sh -c 'trap \"\" HUP; exec sleep 1000'"]);
    let watchers = watchers_when_started(s.pid);
    assert_eq!(watchers.len(), 1, "one watcher");
    t.e().conn.kill();
    assert_eq!(wait_gone(&jobs.jobs, Duration::from_secs(5)), Ok(()), "the background job is alive 5 s after the server died");
    assert_eq!(wait_gone(&[jobs.shell], Duration::from_secs(5)), Ok(()), "the shell is alive 5 s after the server died");
    assert_eq!(wait_gone(&watchers, Duration::from_secs(5)), Ok(()), "the watcher exits");
    drop(s);
    drop(jobs);
    t.finish();
}

/// Fail closed: once the shell itself exited and the server reaped it, its
/// session id may no longer name its session (a session left empty frees its number), so a
/// server that dies later has its watcher kill only the shell's group, never by session: a
/// job left by a shell that exited on its own keeps running (the documented limit).
#[test]
fn after_the_shell_was_reaped_the_watcher_does_not_scan_its_session() {
    let t = setup();
    let out = t.base.join("gone.pids");
    let sh = t.bin.join("exitshell");
    script(&sh, &format!("set -m\nsleep 1000 &\necho \"$$ $!\" > {o}.tmp; mv {o}.tmp {o}", o = out.display()));
    let mut s = start(&t, chat_open(&t, Some(&sh), &[])).unwrap();
    let pids: Vec<i32> = read_when(&out).split_whitespace().map(|p| p.parse().unwrap()).collect();
    let jobs = Jobs { shell: pids[0], jobs: vec![pids[1]] };
    assert_eq!(sid_of(jobs.jobs[0]), Some(jobs.shell), "the job is in the shell's session");
    to_exit(&t, &mut s);
    let watchers = watchers_when_started(s.pid);
    assert_eq!(watchers.len(), 1, "the watcher stays while the channel is open");
    t.e().conn.kill();
    assert_eq!(wait_gone(&watchers, Duration::from_secs(5)), Ok(()), "the watcher exits");
    assert!(!gone(jobs.jobs[0]), "the session of a reaped shell was scanned");
    drop(s);
    drop(jobs);
    t.finish();
}

/// Closing the channel ends the shell's jobs as it ends the shell: the
/// hangup first (a job that handles it gets to run its handler), then, after the grace,
/// SIGKILL to a job that ignores it.
#[test]
fn a_dropped_channel_hangs_up_the_jobs_then_kills_those_that_ignore_it() {
    let t = setup();
    let marker = t.base.join("hup");
    let ready = t.base.join("trapped"); // the close waits for the trap
    let polite = format!("sh -c 'trap \"echo hup > {m}.tmp; mv {m}.tmp {m}; exit 0\" HUP; echo > {r}; sleep 1000 & wait'", m = marker.display(), r = ready.display());
    let (s, jobs) = job_shell(&t, "jobshell", &[&polite, "sh -c 'trap \"\" HUP; exec sleep 1000'"]);
    read_when(&ready);
    drop(s);
    assert_eq!(wait_gone(&jobs.jobs, Duration::from_secs(5)), Ok(()), "a job is alive 5 s after the close");
    assert_eq!(read_when(&marker), "hup\n", "the job that handles the hangup got it");
    drop(jobs);
    t.finish();
}

/// Every reap of the shell tells the watcher, also the one in the pty
/// thread's closing code (here reached through a failed pty write, forced by the debug build's
/// test switch, while the terminal stays open): a server that dies afterwards has its watcher
/// kill only the shell's group, never by session, so the job the test started stays alive.
#[test]
fn after_a_failed_pty_write_the_watcher_does_not_scan_the_shells_session() {
    let t = setup_full(&[("FERRUM_TERM_TEST_FAIL_WRITE", "zq7-fail-write")], None, None);
    let (mut s, jobs) = job_shell(&t, "jobshell", &["sleep 1000"]);
    s.term.write(b"zq7-fail-write");
    to_exit(&t, &mut s);
    assert_eq!(wait_gone(&[jobs.shell], Duration::from_secs(5)), Ok(()), "the shell ended with the pty thread");
    let watchers = watchers_when_started(s.pid);
    assert_eq!(watchers.len(), 1, "the watcher stays while the channel is open");
    t.e().conn.kill();
    assert_eq!(wait_gone(&watchers, Duration::from_secs(5)), Ok(()), "the watcher exits");
    assert!(!gone(jobs.jobs[0]), "the session of a reaped shell was scanned");
    drop(s);
    drop(jobs);
    t.finish();
}

/// A close after the shell exited on its own does not search its session
/// either (the documented limit): the job it left behind stays alive.
#[test]
fn after_the_shell_exited_a_close_does_not_scan_its_session() {
    let t = setup();
    let out = t.base.join("gone.pids");
    let sh = t.bin.join("exitshell");
    script(&sh, &format!("set -m\nsleep 1000 &\necho \"$$ $!\" > {o}.tmp; mv {o}.tmp {o}", o = out.display()));
    let mut s = start(&t, chat_open(&t, Some(&sh), &[])).unwrap();
    let pids: Vec<i32> = read_when(&out).split_whitespace().map(|p| p.parse().unwrap()).collect();
    let jobs = Jobs { shell: pids[0], jobs: vec![pids[1]] };
    assert_eq!(sid_of(jobs.jobs[0]), Some(jobs.shell), "the job is in the shell's session");
    to_exit(&t, &mut s);
    let watchers = watchers_when_started(s.pid);
    assert_eq!(watchers.len(), 1, "the watcher stays while the channel is open");
    drop(s);
    // the close is over once the watcher stood down (after the close's session step)
    assert_eq!(wait_gone(&watchers, Duration::from_secs(5)), Ok(()), "the watcher stands down");
    std::thread::sleep(Duration::from_millis(200));
    assert!(!gone(jobs.jobs[0]), "the close searched the session of a shell that had exited");
    drop(jobs);
    t.finish();
}
