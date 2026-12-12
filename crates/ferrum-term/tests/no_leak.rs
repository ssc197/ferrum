//! Unix pty tests (`/bin/sh`, `/proc`); the Windows ConPTY equivalents are in `conpty.rs`.
#![cfg(unix)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrum_term::*;

/// A `die_with_parent` terminal's watcher is this binary run again with `PTYWATCH_ARG`:
/// enter it before the test harness parses the arguments.
#[cfg(target_os = "linux")]
#[used]
#[unsafe(link_section = ".init_array")]
static PTYWATCH_HOOK: extern "C" fn() = {
    extern "C" fn hook() {
        ferrum_term::ptywatch_main_if_requested();
    }
    hook
};

// fd counting is process-wide: keep the two tests from overlapping.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn fd_count() -> usize {
    std::fs::read_dir("/proc/self/fd").unwrap().count()
}

#[test]
fn drop_reaps_child_and_closes_fds() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let waker: Waker = Arc::new(|| {});
    let cfg = || TerminalConfig { shell: Some("/bin/sh".into()), ..Default::default() };
    // Warm up one-time allocations (signal-hook registry etc.).
    assert!(Terminal::spawn(cfg(), waker.clone()).unwrap().shutdown_blocking(Duration::from_secs(10)));
    let before = fd_count();
    let mut pids = vec![];
    for _ in 0..5 {
        let t = Terminal::spawn(cfg(), waker.clone()).unwrap();
        pids.push(t.pid());
        t.write(b"sleep 100 &\n");
        drop(t);
    }
    // Teardown runs on a detached reaper thread; wait for it with a deadline.
    let end = Instant::now() + Duration::from_secs(10);
    for pid in pids {
        // A zombie would still have a /proc entry; a reaped child has none.
        while std::path::Path::new(&format!("/proc/{pid}")).exists() {
            assert!(Instant::now() < end, "pid {pid} not reaped");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let end = Instant::now() + Duration::from_secs(10);
    while fd_count() > before && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(fd_count(), before, "fd leak");
}


/// The process exists and is not a zombie (so it was neither killed nor reaped yet).
fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z") && !s.contains(") X"))
}

#[test]
fn drop_kills_sighup_ignoring_child() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let waker: Waker = Arc::new(|| {});
    let t = Terminal::spawn(
        TerminalConfig {
            shell: Some("/bin/sh".into()),
            args: vec!["-c".into(), "trap '' HUP; while :; do sleep 1; done".into()],
            ..Default::default()
        },
        waker,
    )
    .unwrap();
    let pid = t.pid();
    std::thread::sleep(Duration::from_millis(200)); // let the trap install
    drop(t);
    // A drop that waited for the child would only return once it was killed and reaped: the
    // SIGHUP-ignoring child is still running when a non-blocking drop returns (no timing
    // threshold, so machine load cannot fail this).
    assert!(alive(pid), "drop must not block until the child is gone");
    // The reaper escalates SIGHUP -> SIGKILL (~500 ms) and reaps.
    let end = Instant::now() + Duration::from_secs(10);
    while std::path::Path::new(&format!("/proc/{pid}")).exists() {
        assert!(Instant::now() < end, "pid {pid} not reaped");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "linux")]
fn thread_count() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().count()
}

/// The watcher process a `die_with_parent` terminal starts (Linux): named `ferrum-ptywatch`,
/// holding a pidfd for the terminal's child (`Pid: <leader>` in its fdinfo).
#[cfg(target_os = "linux")]
fn watcher_of(leader: u32) -> Option<i32> {
    std::fs::read_dir("/proc").ok()?.flatten().filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok()).find(|pid| {
        std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim_end() == "ferrum-ptywatch")
            && std::fs::read_dir(format!("/proc/{pid}/fdinfo")).is_ok_and(|d| {
                d.flatten().any(|f| std::fs::read_to_string(f.path()).is_ok_and(|s| s.lines().any(|l| l.split_whitespace().eq(["Pid:".to_string(), leader.to_string()]))))
            })
    })
}

/// A watcher found by a test: SIGKILLed through its pidfd on drop (a no-op once it exited),
/// so a broken watcher cannot outlive the test.
#[cfg(target_os = "linux")]
struct WatcherGuard(std::os::fd::OwnedFd);

#[cfg(target_os = "linux")]
impl Drop for WatcherGuard {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // SAFETY: plain syscall on a pidfd we own.
        unsafe {
            libc::syscall(libc::SYS_pidfd_send_signal, self.0.as_raw_fd(), libc::SIGKILL, std::ptr::null::<libc::siginfo_t>(), 0 as libc::c_uint);
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn die_with_parent_leaves_no_process_thread_or_fd() {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let waker: Waker = Arc::new(|| {});
    let cfg = || TerminalConfig { shell: Some("/bin/sh".into()), die_with_parent: true, ..Default::default() };
    assert!(Terminal::spawn(cfg(), waker.clone()).unwrap().shutdown_blocking(Duration::from_secs(10)));
    let end = Instant::now() + Duration::from_secs(10);
    let (fds, threads) = loop {
        // the warm-up's detached teardown is over once the counts are stable
        let (f, t) = (fd_count(), thread_count());
        std::thread::sleep(Duration::from_millis(50));
        if (f, t) == (fd_count(), thread_count()) || Instant::now() > end {
            break (f, t);
        }
    };
    let mut pids = vec![];
    let mut watchers = vec![];
    for _ in 0..5 {
        let t = Terminal::spawn(cfg(), waker.clone()).unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        let w = loop {
            if let Some(w) = watcher_of(t.pid()) {
                break w;
            }
            assert!(Instant::now() < end, "no watcher for {}", t.pid());
            std::thread::sleep(Duration::from_millis(5));
        };
        // SAFETY: plain syscall; owned below.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, w, 0) };
        assert!(fd >= 0);
        // SAFETY: a fresh fd from the kernel.
        let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        let guard = WatcherGuard(fd);
        assert_eq!(watcher_of(t.pid()), Some(w), "the pidfd names the watcher");
        pids.push(t.pid());
        watchers.push(guard);
        t.write(b"sleep 100 &\n");
        drop(t);
    }
    let end = Instant::now() + Duration::from_secs(10);
    for pid in pids {
        while std::path::Path::new(&format!("/proc/{pid}")).exists() {
            assert!(Instant::now() < end, "pid {pid} not reaped");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    for w in &watchers {
        let mut p = libc::pollfd { fd: w.0.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        assert_eq!(unsafe { libc::poll(&mut p, 1, 10_000) }, 1, "a watcher outlived its terminal");
    }
    drop(watchers);
    let end = Instant::now() + Duration::from_secs(10);
    while (fd_count() > fds || thread_count() > threads) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(fd_count(), fds, "fd leak");
    assert_eq!(thread_count(), threads, "thread leak");
}
