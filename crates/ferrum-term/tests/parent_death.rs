//! `TerminalConfig::die_with_parent` (Linux): when the process that started the terminal dies
//! for any reason (here: SIGKILL, so no cleanup code of its runs), the terminal's child and
//! every process still in its process group are killed, also ones that ignore hangup.
//!
//! The "editor" is a helper process: this test binary run again with
//! `FERRUM_TERM_PD_HELPER` set (the `helper_process` test), which starts the terminal, waits
//! until the script printed `READY <pids>`, reports `PIDS <pids>` on its stdout and then
//! blocks reading stdin. The test kills it with SIGKILL and watches the pids through pidfds
//! (an exit is an event; the deadlines are failure timeouts only). Every process a test
//! signals is one it started (the helper, a bystander, a watcher its terminal started) or
//! one in a process group its helper created, signalled through a pidfd (no pid is reused
//! under it). Guards kill all of them on every exit path, so a failing run (or broken code
//! under test) ends and leaves nothing behind.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrum_term::*;

/// The watcher a `die_with_parent` terminal starts is this binary run again with
/// `PTYWATCH_ARG`: enter it before the test harness parses the arguments.
#[used]
#[unsafe(link_section = ".init_array")]
static PTYWATCH_HOOK: extern "C" fn() = {
    extern "C" fn hook() {
        ferrum_term::ptywatch_main_if_requested();
    }
    hook
};

/// Failure timeout for an exit or a file to appear (the machine may be heavily loaded).
const DEADLINE: Duration = Duration::from_secs(20);
const HELPER: &str = "FERRUM_TERM_PD_HELPER";
const SCRIPT: &str = "FERRUM_TERM_PD_SCRIPT";
/// Set: the helper prints `WAITING` and reads one line before it starts the terminal.
const WAIT_GO: &str = "FERRUM_TERM_PD_WAIT_GO";
/// `pidfd_send_signal` flag: signal the process group whose id is the pidfd's pid.
const PIDFD_SIGNAL_PROCESS_GROUP: libc::c_uint = 1 << 2;

/// Not a test of its own: the helper process's body (a no-op when the variable is unset).
#[test]
fn helper_process() {
    let Ok(flag) = std::env::var(HELPER) else { return };
    let script = std::env::var(SCRIPT).expect("script");
    let mut stdin = std::io::stdin().lock();
    if std::env::var_os(WAIT_GO).is_some() {
        println!("WAITING");
        std::io::stdout().flush().unwrap();
        stdin.read_line(&mut String::new()).unwrap();
    }
    let t = Terminal::spawn(
        TerminalConfig {
            shell: Some("/bin/sh".into()),
            args: vec!["-c".into(), script],
            die_with_parent: flag == "1",
            ..Default::default()
        },
        Arc::new(|| {}),
    )
    .expect("spawn");
    let mut buf = RenderBuf::new();
    let end = Instant::now() + DEADLINE;
    let pids = loop {
        t.snapshot(&mut buf);
        let row = (0..buf.rows).map(|r| buf.row_text(r).trim_end().to_string()).find(|r| r == "READY" || r.starts_with("READY "));
        if let Some(row) = row {
            break row["READY".len()..].trim().to_string();
        }
        assert!(Instant::now() < end, "the script never printed READY");
        std::thread::sleep(Duration::from_millis(5));
    };
    let mut out = std::io::stdout().lock();
    writeln!(out, "PIDS {} {pids}", t.pid()).unwrap();
    out.flush().unwrap();
    // Until the test kills us (or goes away: stdin then closes and the terminal is dropped).
    let _ = stdin.read_to_end(&mut Vec::new());
    t.shutdown_blocking(Duration::from_secs(5));
}

/// The helper process; killed (SIGKILL) and reaped on drop.
struct Helper {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: std::io::Lines<BufReader<std::process::ChildStdout>>,
    /// The terminal's child first, then the pids the script printed after `READY`.
    pids: Vec<i32>,
}

impl Helper {
    fn start(exe: &Path, die_with_parent: bool, script: &str, wait_go: bool) -> Helper {
        let mut cmd = Command::new(exe);
        cmd.args(["--exact", "helper_process", "--nocapture", "--test-threads=1", "--quiet"])
            .env(HELPER, if die_with_parent { "1" } else { "0" })
            .env(SCRIPT, script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        if wait_go {
            cmd.env(WAIT_GO, "1");
        }
        let mut child = cmd.spawn().unwrap();
        let stdin = child.stdin.take();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        Helper { child, stdin, lines, pids: Vec::new() }
    }
    /// The next line starting with `prefix` (the helper exits, closing stdout, if it fails,
    /// so this ends either way).
    fn line(&mut self, prefix: &str) -> String {
        loop {
            let line = self.lines.next().expect("the helper exited early").unwrap();
            if let Some(rest) = line.strip_prefix(prefix) {
                return rest.to_string();
            }
        }
    }
    fn read_pids(&mut self) {
        self.pids = self.line("PIDS ").split_whitespace().map(|p| p.parse::<i32>().unwrap()).collect();
    }
    /// SIGKILL the helper (our own unreaped child) and reap it.
    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        self.kill();
    }
}

fn helper(die_with_parent: bool, script: &str) -> Helper {
    let mut h = Helper::start(&std::env::current_exe().unwrap(), die_with_parent, script, false);
    h.read_pids();
    h
}

fn ppid(pid: i32) -> i32 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    stat[stat.rfind(')').unwrap() + 2..].split_whitespace().nth(1).unwrap().parse().unwrap()
}

fn pidfd_open(pid: i32) -> Option<OwnedFd> {
    // SAFETY: plain syscall; the returned fd is owned below.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    // SAFETY: a fresh fd from the kernel.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

/// A pidfd for `pid`, checked to be the process we mean: `pid`'s parent is `parent`, read
/// AFTER the pidfd was opened (so the pidfd cannot name a recycled pid).
fn pidfd(pid: i32, parent: i32) -> OwnedFd {
    let fd = pidfd_open(pid).unwrap_or_else(|| panic!("pidfd_open({pid}): {}", std::io::Error::last_os_error()));
    assert_eq!(ppid(pid), parent, "pid {pid} is not the child of {parent}");
    fd
}

fn send(fd: &OwnedFd, sig: libc::c_int, flags: libc::c_uint) -> bool {
    // SAFETY: plain syscall on a pidfd we own.
    unsafe { libc::syscall(libc::SYS_pidfd_send_signal, fd.as_raw_fd(), sig, std::ptr::null::<libc::siginfo_t>(), flags) == 0 }
}

/// Waits (up to `timeout`) until the process behind `fd` has exited.
fn exited_within(fd: &OwnedFd, timeout: Duration) -> bool {
    let end = Instant::now() + timeout;
    loop {
        let mut p = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let ms = end.saturating_duration_since(Instant::now()).as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: one valid pollfd.
        let r = unsafe { libc::poll(&mut p, 1, ms) };
        if r > 0 {
            return true;
        }
        if r == 0 {
            return false;
        }
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EINTR));
    }
}

/// SIGKILL to the process group whose leader is the process behind `fd` (one our helper
/// created); before Linux 6.9 by number, only while the leader is unreaped.
fn kill_group(fd: &OwnedFd, leader: i32) {
    if !send(fd, libc::SIGKILL, PIDFD_SIGNAL_PROCESS_GROUP) && send(fd, 0, 0) {
        // SAFETY: plain signal syscall; the leader is unreaped, so its number names its group.
        unsafe {
            libc::kill(-leader, libc::SIGKILL);
        }
    }
}

/// The watcher of the terminal whose child is `leader`: named `ferrum-ptywatch`, holding a
/// pidfd for `leader` (its fdinfo says `Pid: <leader>`).
fn watcher_of(leader: i32) -> Option<i32> {
    std::fs::read_dir("/proc").ok()?.flatten().filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok()).find(|pid| {
        std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim_end() == "ferrum-ptywatch")
            && std::fs::read_dir(format!("/proc/{pid}/fdinfo")).is_ok_and(|d| {
                d.flatten().any(|f| std::fs::read_to_string(f.path()).is_ok_and(|s| s.lines().any(|l| l.split_whitespace().eq(["Pid:".to_string(), leader.to_string()]))))
            })
    })
}

/// A watcher found for a test: SIGKILLed through its pidfd on drop (a no-op when it exited).
struct Watcher {
    pid: i32,
    fd: OwnedFd,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        send(&self.fd, libc::SIGKILL, 0);
    }
}

/// Finds the watcher of `leader` (failing after [`DEADLINE`]) and holds it in a guard.
fn watcher(leader: i32) -> Watcher {
    let end = Instant::now() + DEADLINE;
    loop {
        if let Some(pid) = watcher_of(leader)
            && let Some(fd) = pidfd_open(pid)
            && watcher_of(leader) == Some(pid)
        {
            return Watcher { pid, fd };
        }
        assert!(Instant::now() < end, "no watcher for {leader}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Leaves nothing behind whatever the outcome: on drop, kills the helper, the terminal
/// child's process group (through the LEADER's pidfd: the group flag names the group whose
/// id is that process's pid), every process it tracks (each through its own pidfd) and the
/// watcher (its guard).
struct Cleanup {
    helper: Option<Helper>,
    leader: Option<OwnedFd>,
    leader_pid: i32,
    others: Vec<OwnedFd>,
    watcher: Option<Watcher>,
}

impl Cleanup {
    fn new(helper: Helper, with_watcher: bool) -> Cleanup {
        let leader_pid = helper.pids[0];
        let leader = pidfd(leader_pid, helper.child.id() as i32);
        let mut c = Cleanup { helper: Some(helper), leader: Some(leader), leader_pid, others: Vec::new(), watcher: None };
        if with_watcher {
            c.watcher = Some(watcher(leader_pid));
        }
        c
    }
    fn leader(&self) -> &OwnedFd {
        self.leader.as_ref().unwrap()
    }
    fn kill_helper(&mut self) {
        self.helper.as_mut().unwrap().kill();
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        self.helper.take();
        if let Some(l) = &self.leader {
            kill_group(l, self.leader_pid);
            send(l, libc::SIGKILL, 0);
        }
        for fd in &self.others {
            send(fd, libc::SIGKILL, 0);
        }
        self.watcher.take();
    }
}

#[test]
fn a_cooperative_child_dies_when_its_parent_is_killed() {
    let mut c = Cleanup::new(helper(true, "echo READY; sleep 1000"), true);
    c.kill_helper();
    assert!(exited_within(c.leader(), DEADLINE), "the terminal's child outlived its parent");
    assert!(exited_within(&c.watcher.as_ref().unwrap().fd, DEADLINE), "the watcher did not exit after its work");
}

#[test]
fn a_child_that_ignores_hangup_dies_when_its_parent_is_killed() {
    let mut bystander = Command::new("/bin/sleep").arg("1000").process_group(0).spawn().unwrap();
    let mut c = Cleanup::new(helper(true, "trap '' HUP; echo READY; sleep 1000"), true);
    c.kill_helper();
    let gone = exited_within(c.leader(), DEADLINE);
    // Nothing else was killed: a process of ours in its own group still runs.
    let bystander_ran = bystander.try_wait().unwrap().is_none();
    let _ = bystander.kill();
    let _ = bystander.wait();
    drop(c);
    assert!(gone, "a child that ignores hangup outlived its parent");
    assert!(bystander_ran, "a bystander was killed");
}

#[test]
fn a_grandchild_in_the_group_dies_too() {
    let mut c = Cleanup::new(helper(true, "trap '' HUP; sleep 1000 & echo READY $!; wait"), true);
    let (leader, grandchild) = {
        let h = c.helper.as_ref().unwrap();
        (h.pids[0], h.pids[1])
    };
    c.others.push(pidfd(grandchild, leader));
    c.kill_helper();
    assert!(exited_within(&c.others[0], DEADLINE), "a grandchild in the terminal's process group outlived its parent");
    assert!(exited_within(c.leader(), DEADLINE), "the terminal's child outlived its parent");
}

#[test]
fn without_the_flag_nothing_changes() {
    // The existing behaviour: the parent's death hangs the pty up (the script records the
    // SIGHUP) and a program that handles it keeps running. No watcher is started.
    let dir = std::env::temp_dir().join(format!("ferrum-term-parent-death-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mark = dir.join("hup");
    let _ = std::fs::remove_file(&mark);
    let script = format!("trap 'echo hup > \"{}\"' HUP; echo READY; while :; do sleep 1; done", mark.display());
    let mut c = Cleanup::new(helper(false, &script), false);
    let no_watcher = watcher_of(c.leader_pid).is_none();
    c.kill_helper();
    let end = Instant::now() + DEADLINE;
    while !mark.exists() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    let hung_up = mark.exists();
    let alive = !exited_within(c.leader(), Duration::ZERO);
    kill_group(c.leader(), c.leader_pid);
    let cleaned = exited_within(c.leader(), DEADLINE);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(no_watcher, "a watcher was started without the flag");
    assert!(hung_up, "the parent's death did not hang the pty up");
    assert!(alive, "without die_with_parent a program that handles hangup must keep running");
    assert!(cleaned, "cleanup: the test's own process group did not die");
}

#[test]
fn the_terminal_still_works_under_the_flag() {
    let t = Terminal::spawn(
        TerminalConfig {
            shell: Some("/bin/sh".into()),
            args: vec!["-c".into(), "read x; echo \"GOT $x SIZE=$(stty size)\"; read y; echo \"SIZE=$(stty size)\"; read z; exit 7".into()],
            die_with_parent: true,
            ..Default::default()
        },
        Arc::new(|| {}),
    )
    .unwrap();
    let _w = watcher(t.pid() as i32);
    let mut buf = RenderBuf::new();
    let mut events = Vec::new();
    let mut wait = |what: &str, pred: &dyn Fn(&RenderBuf, &[TermEvent]) -> bool| {
        let end = Instant::now() + DEADLINE;
        loop {
            t.snapshot(&mut buf);
            events.extend(t.poll());
            if pred(&buf, &events) {
                return;
            }
            assert!(Instant::now() < end, "timeout waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let has = |b: &RenderBuf, s: &str| (0..b.rows).any(|r| b.row_text(r).contains(s));
    t.write(b"hello\n");
    wait("echo", &|b, _| has(b, "GOT hello SIZE=24 80"));
    t.resize(100, 30);
    t.write(b"\n");
    wait("resize", &|b, _| has(b, "SIZE=30 100"));
    t.write(b"\n");
    wait("exit", &|_, e| e.iter().any(|e| matches!(e, TermEvent::Exit(_))));
    assert!(events.contains(&TermEvent::Exit(Some(7))), "{events:?}");
    assert!(t.shutdown_blocking(Duration::from_secs(10)));
}

fn switches(pid: i32) -> u64 {
    let s = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    s.lines().filter(|l| l.contains("ctxt_switches:")).map(|l| l.split_whitespace().nth(1).unwrap().parse::<u64>().unwrap()).sum()
}

#[test]
fn the_watcher_sleeps_while_idle_and_leaves_with_the_terminal() {
    let t = Terminal::spawn(
        TerminalConfig { shell: Some("/bin/sh".into()), args: vec!["-c".into(), "sleep 1000".into()], die_with_parent: true, ..Default::default() },
        Arc::new(|| {}),
    )
    .unwrap();
    let w = watcher(t.pid() as i32);
    // Settle (the watcher has just started), then measure a quiet second.
    let mut before = switches(w.pid);
    let end = Instant::now() + DEADLINE;
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let now = switches(w.pid);
        if now == before {
            break;
        }
        assert!(Instant::now() < end, "the watcher never went quiet");
        before = now;
    }
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(switches(w.pid), before, "the watcher woke while idle");
    assert!(!exited_within(&w.fd, Duration::ZERO));
    // A normal close: the watcher leaves, and the closing is the plain one (hangup).
    assert!(t.shutdown_blocking(Duration::from_secs(10)));
    assert!(exited_within(&w.fd, DEADLINE), "the watcher outlived its terminal");
}

fn kb(pid: i32, field: &str) -> u64 {
    let s = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).unwrap();
    s.lines().find(|l| l.starts_with(field)).unwrap().split_whitespace().nth(1).unwrap().parse().unwrap()
}

#[test]
fn the_watcher_holds_only_its_two_fds_and_little_memory() {
    // An fd left open across exec by its owner (not close-on-exec): the watcher must not keep
    // it (nor stdin, stdout, stderr).
    // SAFETY: plain dup (the copy has no close-on-exec), closed below.
    let stray = unsafe { libc::dup(2) };
    assert!(stray >= 0);
    // SAFETY: a fresh fd we own.
    let stray = unsafe { OwnedFd::from_raw_fd(stray) };
    let t = Terminal::spawn(
        TerminalConfig { shell: Some("/bin/sh".into()), args: vec!["-c".into(), "sleep 1000".into()], die_with_parent: true, ..Default::default() },
        Arc::new(|| {}),
    )
    .unwrap();
    drop(stray);
    let leader = t.pid() as i32;
    let w = watcher(leader);
    let mut fds: Vec<String> = std::fs::read_dir(format!("/proc/{}/fd", w.pid)).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    fds.sort();
    assert_eq!(fds, ["3", "4"], "the watcher's fds");
    let pipe = std::fs::read_link(format!("/proc/{}/fd/3", w.pid)).unwrap();
    assert!(pipe.to_string_lossy().starts_with("pipe:"), "fd 3: {pipe:?}");
    let info = std::fs::read_to_string(format!("/proc/{}/fdinfo/4", w.pid)).unwrap();
    assert!(info.lines().any(|l| l.split_whitespace().eq(["Pid:".to_string(), leader.to_string()])), "fd 4: {info}");
    // Its own session, every signal blocked, an empty environment.
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", w.pid)).unwrap();
    let sid: i32 = stat[stat.rfind(')').unwrap() + 2..].split_whitespace().nth(3).unwrap().parse().unwrap();
    assert_eq!(sid, w.pid, "the watcher leads its own session");
    let status = std::fs::read_to_string(format!("/proc/{}/status", w.pid)).unwrap();
    let blocked = status.lines().find(|l| l.starts_with("SigBlk:")).unwrap().split_whitespace().nth(1).unwrap().to_string();
    let mask = u64::from_str_radix(&blocked, 16).unwrap();
    for sig in [libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGUSR1, libc::SIGPIPE, libc::SIGTSTP] {
        assert!(mask & (1 << (sig - 1)) != 0, "signal {sig} not blocked: SigBlk {blocked}");
    }
    assert_eq!(std::fs::read(format!("/proc/{}/environ", w.pid)).unwrap(), b"", "the watcher's environment");
    // Its own memory: a fresh exec of this binary that ran only the hook.
    let private = kb(w.pid, "Private_Clean:") + kb(w.pid, "Private_Dirty:");
    eprintln!("ferrum-ptywatch private memory: {private} kB (Rss {} kB)", kb(w.pid, "Rss:"));
    assert!(private < 2048, "the watcher holds {private} kB of private memory");
    assert!(t.shutdown_blocking(Duration::from_secs(10)));
    assert!(exited_within(&w.fd, DEADLINE), "the watcher outlived its terminal");
}

#[test]
fn a_replaced_binary_still_starts_its_watcher() {
    // Ferrum updated on disk while it runs: `/proc/self/exe` still execs the running inode.
    let dir = std::env::temp_dir().join(format!("ferrum-term-replaced-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let exe = dir.join("old-binary");
    // The copy is made by `/bin/cp`, a process of its own, so no write
    // descriptor of `exe` is ever in this process: a fork of another test running at the same
    // time cannot inherit one until its exec, which made the start below fail with ETXTBSY
    let copied = Command::new("/bin/cp").arg(std::env::current_exe().unwrap()).arg(&exe).status().unwrap();
    assert!(copied.success(), "cp: {copied}");
    let mut h = Helper::start(&exe, true, "trap '' HUP; echo READY; sleep 1000", true);
    h.line("WAITING");
    std::fs::remove_file(&exe).unwrap();
    std::fs::write(&exe, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&exe, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    writeln!(h.stdin.as_mut().unwrap(), "go").unwrap();
    h.read_pids();
    let mut c = Cleanup::new(h, true);
    let w = c.watcher.as_ref().unwrap().pid;
    let image = std::fs::read_link(format!("/proc/{w}/exe")).unwrap();
    c.kill_helper();
    let gone = exited_within(c.leader(), DEADLINE);
    drop(c);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(image.to_string_lossy().ends_with("old-binary (deleted)"), "the watcher runs {image:?}");
    assert!(gone, "a child that ignores hangup outlived its parent");
}

#[test]
fn started_by_hand_the_watcher_does_nothing() {
    // Without the pipe and the pidfd it was meant to inherit: status 2, no output, at once.
    for args in [vec![PTYWATCH_ARG], vec![PTYWATCH_ARG, "1"], vec![PTYWATCH_ARG, "12345"]] {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let end = Instant::now() + DEADLINE;
        let status = loop {
            if let Some(s) = child.try_wait().unwrap() {
                break Some(s);
            }
            if Instant::now() > end {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let (mut out, mut err) = (String::new(), String::new());
        child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
        child.stderr.take().unwrap().read_to_string(&mut err).unwrap();
        assert_eq!(status.and_then(|s| s.code()), Some(2), "{args:?}: {out}{err}");
        assert_eq!((out.as_str(), err.as_str()), ("", ""), "{args:?}");
    }
}

/// `TerminalConfig::env_remove`'s step before the program (this binary run with
/// `ENV_EXEC_ARG`, entered through the same hook): every inherited name that matches a
/// pattern (a trailing `*` a prefix, ASCII case ignored) is gone, a kept name and every other
/// name stay, and the program runs in its place; a malformed call exits with status 2.
#[test]
fn the_env_exec_step_removes_inherited_names_and_keeps_the_rest() {
    let out = Command::new(std::env::current_exe().unwrap())
        .args([ENV_EXEC_ARG, "2", "ferrum_*", "home", "1", "FERRUM_KEEP", "/usr/bin/env"])
        .env("FERRUM_VAULT_URL", "http://127.0.0.1:9/zq7canary-vault")
        .env("ferrum_vault_url", "zq7canary-vault")
        .env("Ferrum_Other", "zq7canary-other")
        .env("FERRUM_KEEP", "kept")
        .env("HOME", "/nowhere")
        .env("OTHER_NAME", "stays")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    let names: Vec<&str> = text.lines().filter_map(|l| l.split_once('=').map(|(k, _)| k)).collect();
    assert!(names.contains(&"FERRUM_KEEP") && names.contains(&"OTHER_NAME") && names.contains(&"PATH"), "{names:?}");
    assert!(!names.iter().any(|n| n.eq_ignore_ascii_case("home") || (n.to_ascii_uppercase().starts_with("FERRUM_") && *n != "FERRUM_KEEP")), "{names:?}");
    assert!(!text.contains("zq7canary"));
    for args in [vec![ENV_EXEC_ARG], vec![ENV_EXEC_ARG, "x"], vec![ENV_EXEC_ARG, "1", "FERRUM_*"], vec![ENV_EXEC_ARG, "0", "0"]] {
        let s = Command::new(std::env::current_exe().unwrap()).args(&args).stdin(Stdio::null()).output().unwrap();
        assert_eq!(s.status.code(), Some(2), "{args:?}");
    }
}

/// SIGKILL through `fd` on drop (a no-op when that process exited).
struct KillOnDrop(OwnedFd);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        send(&self.0, libc::SIGKILL, 0);
    }
}

/// A `die_with_parent` terminal (a terminal agent's) whose child exits
/// on the hangup while a member of its process group ignores it (a tool started under `nohup`):
/// closing the terminal (`close`) still ends the member once the grace is over, through the
/// child's pidfd (the group named by the kernel's pid object, never by a number).
fn a_member_that_ignores_hangup_is_ended_by(close: impl FnOnce(Terminal)) {
    let t = Terminal::spawn(
        TerminalConfig {
            shell: Some("/bin/sh".into()),
            args: vec!["-c".into(), "(trap '' HUP; exec sleep 1000) & echo READY $!; while :; do sleep 1; done".into()],
            die_with_parent: true,
            ..Default::default()
        },
        Arc::new(|| {}),
    )
    .unwrap();
    let leader = t.pid() as i32;
    let _w = watcher(leader);
    let mut buf = RenderBuf::new();
    let end = Instant::now() + DEADLINE;
    let member_pid = loop {
        t.snapshot(&mut buf);
        if let Some(p) = (0..buf.rows).find_map(|r| buf.row_text(r).trim_end().strip_prefix("READY ").and_then(|p| p.trim().parse::<i32>().ok())) {
            break p;
        }
        assert!(Instant::now() < end, "the script never printed READY");
        std::thread::sleep(Duration::from_millis(5));
    };
    let member = KillOnDrop(pidfd(member_pid, leader));
    let leader_fd = KillOnDrop(pidfd(leader, std::process::id() as i32));
    // The kernel is asked whether it signals a group through a
    // pidfd (Linux 6.9); before that the stated limit holds instead: once the child is reaped
    // nothing is signalled, so the member survives (and is killed by its guard)
    let group_signals = group_signals_through_a_pidfd(&leader_fd.0);
    close(t);
    assert!(exited_within(&leader_fd.0, DEADLINE), "the child itself ended on the hangup");
    if group_signals {
        assert!(exited_within(&member.0, DEADLINE), "a member of the group that ignores hangup outlived the closed terminal");
    } else {
        eprintln!("this kernel ({}) cannot signal a process group through a pidfd (Linux 6.9): checking the stated limit", kernel_release());
        assert!(!exited_within(&member.0, Duration::from_millis(1500)), "before Linux 6.9 nothing is signalled once the child is reaped: the member survives the grace");
    }
}

/// Does this kernel signal a process group through a pidfd (`PIDFD_SIGNAL_PROCESS_GROUP`,
/// Linux 6.9)? Asked with signal 0 through `leader`, a live group leader: an older kernel
/// answers `EINVAL` for the unknown flag (m1).
fn group_signals_through_a_pidfd(leader: &OwnedFd) -> bool {
    if send(leader, 0, PIDFD_SIGNAL_PROCESS_GROUP) {
        return true;
    }
    let err = std::io::Error::last_os_error();
    assert_eq!(err.raw_os_error(), Some(libc::EINVAL), "the probe of PIDFD_SIGNAL_PROCESS_GROUP failed otherwise: {err}");
    false
}

/// The running kernel's release (`uname -r`), for the message of an older kernel.
fn kernel_release() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease").map(|s| s.trim().to_string()).unwrap_or_else(|_| "unknown".into())
}

#[test]
fn a_stop_ends_a_group_member_that_ignores_hangup_after_the_child_exited() {
    a_member_that_ignores_hangup_is_ended_by(drop);
}

#[test]
fn a_quit_ends_a_group_member_that_ignores_hangup_after_the_child_exited() {
    a_member_that_ignores_hangup_is_ended_by(|t| {
        t.shutdown_blocking(Duration::from_secs(5));
    });
}

/// After a Stop (`Terminal::end`) the reaper thread stands the watcher down
/// and reaps it, never the thread that later drops the ended terminal (in Ferrum the UI thread).
/// The watcher is stopped (SIGSTOP, as a hostile program could), so its stand-down takes the
/// one-second wait and the kill: the reaper has done all of that before the terminal is dropped,
/// and the drop returns at once.
#[test]
fn after_a_stop_the_watcher_stands_down_on_the_reaper_thread() {
    let mut t = Terminal::spawn(
        TerminalConfig { shell: Some("/bin/sh".into()), args: vec!["-c".into(), "sleep 1000".into()], die_with_parent: true, ..Default::default() },
        Arc::new(|| {}),
    )
    .unwrap();
    let leader = t.pid() as i32;
    let leader_fd = KillOnDrop(pidfd(leader, std::process::id() as i32));
    let w = watcher(leader);
    assert!(send(&w.fd, libc::SIGSTOP, 0), "the watcher stopped");
    t.end();
    assert!(exited_within(&leader_fd.0, DEADLINE), "the child ended on the hangup");
    // the reaper: the child reaped, then the stand-down (a stopped watcher: a second, then SIGKILL)
    assert!(exited_within(&w.fd, Duration::from_secs(10)), "the watcher was not stood down before the terminal was dropped");
    let at = Instant::now();
    drop(t);
    let took = at.elapsed();
    assert!(took < Duration::from_millis(300), "dropping the ended terminal waited {took:?}");
    // reaped, never left a zombie of this process
    let end = Instant::now() + DEADLINE;
    while Path::new(&format!("/proc/{}", w.pid)).exists() && ppid_or_none(w.pid) == Some(std::process::id() as i32) {
        assert!(Instant::now() < end, "the watcher {} was never reaped", w.pid);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The parent of `pid`, if it still exists.
fn ppid_or_none(pid: i32) -> Option<i32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat[stat.rfind(')')? + 2..].split_whitespace().nth(1)?.parse().ok()
}

/// (m-1) A Stop (`Terminal::end`, the drop path) after the child exited on its
/// own does not search the child's session: once the child is reaped its session id may name
/// another session. The job a job-control shell left behind (its own group, the shell's
/// session) stays alive (the documented limit); the test kills it through its pidfd.
#[test]
fn after_the_child_exited_a_stop_does_not_scan_its_session() {
    let mut t = Terminal::spawn(
        TerminalConfig {
            shell: Some("/bin/sh".into()),
            args: vec!["-c".into(), "set -m; sleep 1000 & echo READY $!; read x".into()],
            die_with_parent: true,
            ..Default::default()
        },
        Arc::new(|| {}),
    )
    .unwrap();
    let leader = t.pid() as i32;
    let w = watcher(leader);
    let mut buf = RenderBuf::new();
    let end = Instant::now() + DEADLINE;
    let job_pid = loop {
        t.snapshot(&mut buf);
        if let Some(p) = (0..buf.rows).find_map(|r| buf.row_text(r).trim_end().strip_prefix("READY ").and_then(|p| p.trim().parse::<i32>().ok())) {
            break p;
        }
        assert!(Instant::now() < end, "the script never printed READY");
        std::thread::sleep(Duration::from_millis(5));
    };
    let job = KillOnDrop(pidfd(job_pid, leader));
    let stat = std::fs::read_to_string(format!("/proc/{job_pid}/stat")).unwrap();
    let f: Vec<&str> = stat[stat.rfind(')').unwrap() + 2..].split_whitespace().collect();
    assert_eq!((f[2], f[3]), (job_pid.to_string().as_str(), leader.to_string().as_str()), "the job leads its own group in the shell's session");
    t.write(b"\n");
    let end = Instant::now() + DEADLINE;
    while !t.is_exited() {
        assert!(Instant::now() < end, "the shell did not exit");
        std::thread::sleep(Duration::from_millis(5));
    }
    t.end();
    // the Stop is over once the reaper stood the watcher down (after the session step)
    assert!(exited_within(&w.fd, DEADLINE), "the watcher was not stood down");
    assert!(!exited_within(&job.0, Duration::from_millis(300)), "the Stop searched the session of a child that had exited");
    drop(t);
}
