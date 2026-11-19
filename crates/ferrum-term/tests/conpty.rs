//! Windows ConPTY tests (the Unix pty tests are `pty.rs`, `robustness.rs`, `no_leak.rs`).
//! Written before a Windows toolchain was available: for the first run.
#![cfg(windows)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrum_term::*;

const DEADLINE: Duration = Duration::from_secs(20);

fn system32(exe: &str) -> String {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    format!(r"{root}\System32\{exe}")
}

fn spawn(shell: String, args: &[&str]) -> Terminal {
    let waker: Waker = Arc::new(|| {});
    Terminal::spawn(
        TerminalConfig { shell: Some(shell), args: args.iter().map(|s| s.to_string()).collect(), cols: 100, rows: 30, ..Default::default() },
        waker,
    )
    .expect("spawn")
}

fn screen(t: &Terminal, buf: &mut RenderBuf) -> String {
    t.snapshot(buf);
    (0..buf.rows).map(|r| buf.row_text(r)).collect::<Vec<_>>().join("\n")
}

fn wait_for(t: &Terminal, what: &str) -> String {
    let mut buf = RenderBuf::new();
    let end = Instant::now() + DEADLINE;
    loop {
        let s = screen(t, &mut buf);
        if s.contains(what) {
            return s;
        }
        assert!(Instant::now() < end, "timeout waiting for {what:?}:\n{s}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_exit(t: &Terminal) -> Option<i32> {
    let end = Instant::now() + DEADLINE;
    loop {
        for e in t.poll() {
            if let TermEvent::Exit(c) = e {
                return c;
            }
        }
        assert!(Instant::now() < end, "no exit event");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn cmd_output_and_exit_code() {
    let t = spawn(system32("cmd.exe"), &["/d", "/c", "echo FERRUM-OK & exit 7"]);
    wait_for(&t, "FERRUM-OK");
    assert_eq!(wait_exit(&t), Some(7));
}

#[test]
fn default_shell_starts_and_echoes() {
    let waker: Waker = Arc::new(|| {});
    let t = Terminal::spawn(TerminalConfig::default(), waker).expect("default shell (pwsh / powershell / cmd)");
    t.write(b"echo FERRUM-DEFAULT\r");
    wait_for(&t, "FERRUM-DEFAULT");
    assert!(t.shutdown_blocking(Duration::from_secs(10)));
}

#[test]
fn program_paths_with_spaces_are_quoted() {
    // A copy of cmd.exe under a folder with a space: unquoted it would start "C:\...\a.exe".
    let d = tempfile_dir();
    let dir = d.join("with space");
    std::fs::create_dir_all(&dir).unwrap();
    let exe = dir.join("my cmd.exe");
    std::fs::copy(system32("cmd.exe"), &exe).unwrap();
    let t = spawn(exe.to_string_lossy().into_owned(), &["/d", "/c", "echo QUOTED-OK"]);
    wait_for(&t, "QUOTED-OK");
    let _ = wait_exit(&t);
}

#[test]
fn resize_reaches_the_console() {
    let t = spawn(system32("cmd.exe"), &["/d", "/k"]);
    t.resize(120, 40);
    std::thread::sleep(Duration::from_millis(200));
    t.write(b"mode con\r");
    let s = wait_for(&t, "Columns:");
    assert!(s.contains("120"), "{s}");
    assert!(t.shutdown_blocking(Duration::from_secs(10)));
}

/// Drop returns immediately; the whole process tree (a grandchild started by the shell)
/// is gone shortly after (Job Object).
#[test]
fn drop_is_non_blocking_and_kills_the_tree() {
    let ps = system32(r"WindowsPowerShell\v1.0\powershell.exe");
    let script = "$p = Start-Process -FilePath ping.exe -ArgumentList '-n','600','127.0.0.1' -NoNewWindow -PassThru; \
                  Write-Output (\"GRANDCHILD=\" + $p.Id); Start-Sleep 600";
    let t = spawn(ps, &["-NoProfile", "-NonInteractive", "-Command", script]);
    let s = wait_for(&t, "GRANDCHILD=");
    let pid: u32 = s
        .split("GRANDCHILD=")
        .nth(1)
        .and_then(|r| r.split_whitespace().next())
        .and_then(|n| n.parse().ok())
        .expect("grandchild pid");
    let started = Instant::now();
    drop(t);
    assert!(started.elapsed() < Duration::from_millis(200), "drop blocked for {:?}", started.elapsed());
    let end = Instant::now() + DEADLINE;
    while process_exists(pid) {
        assert!(Instant::now() < end, "grandchild {pid} survived the terminal");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn process_exists(pid: u32) -> bool {
    let out = std::process::Command::new(system32("tasklist.exe"))
        .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
        .output()
        .expect("tasklist");
    String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
}

fn tempfile_dir() -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("ferrum-conpty-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}
