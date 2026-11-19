//! Unix pty tests (`/bin/sh`, `/proc`); the Windows ConPTY equivalents are in `conpty.rs`.
#![cfg(unix)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrum_term::*;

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
