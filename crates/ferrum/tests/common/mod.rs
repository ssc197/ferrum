//! Shared by the integration tests that run the `ferrum` binary: a wall-clock cap around
//! the child process, so a hang fails the test with the captured output instead of
//! leaving an orphan process spinning.
#![allow(dead_code)]

use std::io::Read;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// `FERRUM_TEST_CHILD_TIMEOUT` seconds, default 900 (the script runner's own per-step
/// watchdog, 120 s by default, normally fires first and prints the hanging step).
pub fn child_timeout() -> Duration {
    std::env::var("FERRUM_TEST_CHILD_TIMEOUT")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map_or(Duration::from_secs(900), Duration::from_secs)
}

fn drain(mut r: impl Read + Send + 'static) -> (Arc<Mutex<Vec<u8>>>, std::thread::JoinHandle<()>) {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let b = buf.clone();
    let h = std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        while let Ok(n) = r.read(&mut chunk) {
            if n == 0 {
                break;
            }
            b.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(&chunk[..n]);
        }
    });
    (buf, h)
}

fn kill(pid: u32) {
    if cfg!(windows) {
        let _ = Command::new("taskkill").args(["/F", "/T", "/PID", &pid.to_string()]).status();
    } else {
        let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
    }
}

/// `cmd.output()` with [`child_timeout`]: past it the child is killed and the test fails
/// with everything it printed so far.
pub fn output(cmd: &mut Command) -> Output {
    output_within(cmd, child_timeout())
}

/// Keeps the child off the real OS scheduler: unless the test named them itself (set or removed),
/// `FERRUM_ROUTINES_OS_LOG` (the scheduler commands go to that log instead of `systemctl` /
/// `crontab`) and `XDG_CONFIG_HOME` (where systemd unit files would be written) are put next to the
/// `HOME` the test gave the child (in the folder that holds it, so `HOME` itself stays as the test
/// made it). With no `HOME` given they name a folder that does not exist, so a registration fails
/// instead of reaching the scheduler.
pub fn confine(cmd: &mut Command) {
    if cfg!(windows) && !cmd.get_envs().any(|(n, _)| n == "USERPROFILE") {
        // Windows finds the user's folder by this name: the test's `HOME`, else an empty folder,
        // never the folder of whoever runs the tests (its agent settings, commands, skills)
        let home = cmd.get_envs().find(|(n, _)| *n == "HOME").and_then(|(_, v)| v.map(std::path::PathBuf::from)).filter(|h| h.is_absolute());
        let home = home.unwrap_or_else(|| std::env::temp_dir().join(format!("ferrum-test-home-{}", std::process::id())));
        let _ = std::fs::create_dir_all(&home);
        cmd.env("USERPROFILE", home);
    }
    let named = |k: &str| cmd.get_envs().any(|(n, _)| n == k);
    let (log, xdg) = (named("FERRUM_ROUTINES_OS_LOG"), named("XDG_CONFIG_HOME"));
    if log && xdg {
        return;
    }
    let home = cmd.get_envs().find(|(n, _)| *n == "HOME").and_then(|(_, v)| v.map(std::path::PathBuf::from));
    let home = home.and_then(|h| if h.is_absolute() { Some(h) } else { cmd.get_current_dir().filter(|d| d.is_absolute()).map(|d| d.join(h)) });
    let base = match home.as_deref().and_then(std::path::Path::parent).filter(|p| p.parent().is_some()) {
        Some(p) => p.to_path_buf(),
        None => std::env::temp_dir().join(format!("ferrum-test-no-scheduler-{}", std::process::id())).join("absent"),
    };
    if !log {
        cmd.env("FERRUM_ROUTINES_OS_LOG", base.join("ferrum-test-os.log"));
    }
    if !xdg {
        cmd.env("XDG_CONFIG_HOME", base.join("ferrum-test-xdg"));
    }
}

/// [`output`] with an explicit cap.
pub fn output_within(cmd: &mut Command, cap: Duration) -> Output {
    confine(cmd);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn the child process");
    let pid = child.id();
    let (out, ho) = drain(child.stdout.take().expect("stdout"));
    let (err, he) = drain(child.stderr.take().expect("stderr"));
    let (tx, rx) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let st = child.wait();
        let _ = tx.send(());
        st
    });
    if rx.recv_timeout(cap).is_err() {
        kill(pid);
        let _ = rx.recv_timeout(Duration::from_secs(10));
        let text = |b: &Arc<Mutex<Vec<u8>>>| String::from_utf8_lossy(&b.lock().unwrap_or_else(|e| e.into_inner())).into_owned();
        panic!(
            "child process {pid} ran longer than {cap:?} and was killed\n--- stdout ---\n{}\n--- stderr ---\n{}",
            text(&out),
            text(&err)
        );
    }
    let status = waiter.join().expect("waiter thread").expect("wait for the child");
    // The pipes close when the child exits (unless a grandchild kept them: then give up
    // on the rest after a bound rather than hang).
    for h in [ho, he] {
        let (t, r) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = h.join();
            let _ = t.send(());
        });
        let _ = r.recv_timeout(Duration::from_secs(30));
    }
    let take = |b: Arc<Mutex<Vec<u8>>>| std::mem::take(&mut *b.lock().unwrap_or_else(|e| e.into_inner()));
    Output { status, stdout: take(out), stderr: take(err) }
}
