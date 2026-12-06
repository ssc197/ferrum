//! `TerminalConfig::die_with_parent` (Linux): when the process that started the terminal dies
//! for any reason (here: SIGKILL, so no cleanup code of its runs), the terminal's child and
//! every process still in its process group are killed, also ones that ignore hangup.
//!
//! The "editor" is a helper process: this test binary run again with
//! `FERRUM_TERM_PD_HELPER` set (the `helper_process` test), which starts the terminal, waits
//! until the script printed `READY <pids>`, reports `PIDS <pids>` on its stdout and then
//! blocks reading stdin. The test kills it with SIGKILL and watches the pids through pidfds
//! (an exit is an event; the deadlines are failure timeouts only). Every process a test
//! signals is one it started (the helper, a bystander) or one in a process group its helper
//! created, signalled through a pidfd (no pid is reused under it).
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrum_term::*;

/// Failure timeout for an exit or a file to appear (the machine may be heavily loaded).
const DEADLINE: Duration = Duration::from_secs(20);
const HELPER: &str = "FERRUM_TERM_PD_HELPER";
const SCRIPT: &str = "FERRUM_TERM_PD_SCRIPT";
/// `pidfd_send_signal` flag: signal the process group of the pidfd's process (Linux 6.9).
const PIDFD_SIGNAL_PROCESS_GROUP: libc::c_uint = 1 << 2;

/// Not a test of its own: the helper process's body (a no-op when the variable is unset).
#[test]
fn helper_process() {
    let Ok(flag) = std::env::var(HELPER) else { return };
    let script = std::env::var(SCRIPT).expect("script");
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
    let _ = std::io::stdin().read_to_end(&mut Vec::new());
    t.shutdown_blocking(Duration::from_secs(5));
}

struct Helper {
    child: Child,
    /// The terminal's child first, then the pids the script printed after `READY`.
    pids: Vec<i32>,
}

fn helper(die_with_parent: bool, script: &str) -> Helper {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "helper_process", "--nocapture", "--test-threads=1", "--quiet"])
        .env(HELPER, if die_with_parent { "1" } else { "0" })
        .env(SCRIPT, script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    // The helper exits (closing stdout) if it fails, so this read ends either way.
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let pids = loop {
        let line = lines.next().expect("the helper exited before reporting").unwrap();
        if let Some(rest) = line.strip_prefix("PIDS ") {
            break rest.split_whitespace().map(|p| p.parse::<i32>().unwrap()).collect::<Vec<_>>();
        }
    };
    Helper { child, pids }
}

fn ppid(pid: i32) -> i32 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    stat[stat.rfind(')').unwrap() + 2..].split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// A pidfd for `pid`, checked to be the process we mean: `pid`'s parent is `parent`, read
/// AFTER the pidfd was opened (so the pidfd cannot name a recycled pid).
fn pidfd(pid: i32, parent: i32) -> OwnedFd {
    // SAFETY: plain syscall; the returned fd is owned below.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    assert!(fd >= 0, "pidfd_open({pid}): {}", std::io::Error::last_os_error());
    // SAFETY: a fresh fd returned by the kernel.
    let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    assert_eq!(ppid(pid), parent, "pid {pid} is not the child of {parent}");
    fd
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
/// created).
fn kill_group(fd: &OwnedFd) {
    // SAFETY: plain syscall on a pidfd we own.
    unsafe {
        libc::syscall(libc::SYS_pidfd_send_signal, fd.as_raw_fd(), libc::SIGKILL, std::ptr::null::<libc::siginfo_t>(), PIDFD_SIGNAL_PROCESS_GROUP);
    }
}

impl Helper {
    /// SIGKILL the helper (our own unreaped child) and reap it.
    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Leaves nothing behind whatever the outcome (also when an assertion fails or the code
/// under test is broken): on drop, kills the helper, the terminal child's process group
/// (through the LEADER's pidfd: the group flag names the group whose id is that process's
/// pid), every process it tracks (each through its own pidfd) and the watcher.
struct Cleanup {
    helper: Option<Helper>,
    leader: Option<OwnedFd>,
    others: Vec<OwnedFd>,
    watcher: Option<OwnedFd>,
}

impl Cleanup {
    fn new(helper: Helper) -> Cleanup {
        let leader = pidfd(helper.pids[0], helper.child.id() as i32);
        let watcher = watcher_of(helper.pids[0]).and_then(|w| {
            // SAFETY: plain syscall; owned below.
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, w, 0) };
            // SAFETY: a fresh fd from the kernel.
            (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as i32) }).filter(|_| watcher_of(helper.pids[0]) == Some(w))
        });
        Cleanup { helper: Some(helper), leader: Some(leader), others: Vec::new(), watcher }
    }
    fn leader(&self) -> &OwnedFd {
        self.leader.as_ref().unwrap()
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(mut h) = self.helper.take() {
            h.kill();
        }
        let kill = |fd: &OwnedFd, flags: libc::c_uint| {
            // SAFETY: plain syscall on a pidfd we own.
            unsafe {
                libc::syscall(libc::SYS_pidfd_send_signal, fd.as_raw_fd(), libc::SIGKILL, std::ptr::null::<libc::siginfo_t>(), flags);
            }
        };
        if let Some(l) = &self.leader {
            kill(l, PIDFD_SIGNAL_PROCESS_GROUP);
            kill(l, 0);
        }
        for fd in self.others.iter().chain(&self.watcher) {
            kill(fd, 0);
        }
    }
}

#[test]
fn a_cooperative_child_dies_when_its_parent_is_killed() {
    let mut c = Cleanup::new(helper(true, "echo READY; sleep 1000"));
    c.helper.as_mut().unwrap().kill();
    assert!(exited_within(c.leader(), DEADLINE), "the terminal's child outlived its parent");
}

#[test]
fn a_child_that_ignores_hangup_dies_when_its_parent_is_killed() {
    let mut bystander = Command::new("/bin/sleep").arg("1000").process_group(0).spawn().unwrap();
    let mut c = Cleanup::new(helper(true, "trap '' HUP; echo READY; sleep 1000"));
    c.helper.as_mut().unwrap().kill();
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
    let mut c = Cleanup::new(helper(true, "trap '' HUP; sleep 1000 & echo READY $!; wait"));
    let (leader, grandchild) = {
        let h = c.helper.as_ref().unwrap();
        (h.pids[0], h.pids[1])
    };
    c.others.push(pidfd(grandchild, leader));
    c.helper.as_mut().unwrap().kill();
    assert!(exited_within(&c.others[0], DEADLINE), "a grandchild in the terminal's process group outlived its parent");
    assert!(exited_within(c.leader(), DEADLINE), "the terminal's child outlived its parent");
}

#[test]
fn without_the_flag_nothing_changes() {
    // The existing behaviour: the parent's death hangs the pty up (the script records the
    // SIGHUP) and a program that handles it keeps running.
    let dir = std::env::temp_dir().join(format!("ferrum-term-parent-death-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mark = dir.join("hup");
    let _ = std::fs::remove_file(&mark);
    let script = format!("trap 'echo hup > \"{}\"' HUP; echo READY; while :; do sleep 1; done", mark.display());
    let mut c = Cleanup::new(helper(false, &script));
    c.helper.as_mut().unwrap().kill();
    let leader = c.leader.take().unwrap();
    let end = Instant::now() + DEADLINE;
    while !mark.exists() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    let hung_up = mark.exists();
    let alive = !exited_within(&leader, Duration::ZERO);
    kill_group(&leader);
    let cleaned = exited_within(&leader, DEADLINE);
    let _ = std::fs::remove_dir_all(&dir);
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

/// The watcher process `die_with_parent` starts for the terminal whose child is `leader`:
/// named `ferrum-ptywatch`, holding a pidfd for `leader` (its fdinfo says `Pid: <leader>`).
fn watcher_of(leader: i32) -> Option<i32> {
    std::fs::read_dir("/proc").ok()?.flatten().filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok()).find(|pid| {
        std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim_end() == "ferrum-ptywatch")
            && std::fs::read_dir(format!("/proc/{pid}/fdinfo")).is_ok_and(|d| {
                d.flatten().any(|f| std::fs::read_to_string(f.path()).is_ok_and(|s| s.lines().any(|l| l.split_whitespace().eq(["Pid:".to_string(), leader.to_string()]))))
            })
    })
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
    let leader = t.pid() as i32;
    let end = Instant::now() + DEADLINE;
    let w = loop {
        if let Some(w) = watcher_of(leader) {
            break w;
        }
        assert!(Instant::now() < end, "no watcher for {leader}");
        std::thread::sleep(Duration::from_millis(5));
    };
    // SAFETY: plain syscall; owned below.
    let wfd = unsafe { libc::syscall(libc::SYS_pidfd_open, w, 0) };
    assert!(wfd >= 0);
    // SAFETY: a fresh fd from the kernel.
    let wfd = unsafe { OwnedFd::from_raw_fd(wfd as i32) };
    assert_eq!(watcher_of(leader), Some(w), "the pidfd names the watcher");
    // Settle (the watcher has just started), then measure a quiet second.
    let mut before = switches(w);
    let end = Instant::now() + DEADLINE;
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let now = switches(w);
        if now == before {
            break;
        }
        assert!(Instant::now() < end, "the watcher never went quiet");
        before = now;
    }
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(switches(w), before, "the watcher woke while idle");
    assert!(!exited_within(&wfd, Duration::ZERO));
    // A normal close: the watcher leaves, and the closing is the plain one (hangup).
    assert!(t.shutdown_blocking(Duration::from_secs(10)));
    assert!(exited_within(&wfd, DEADLINE), "the watcher outlived its terminal");
}
