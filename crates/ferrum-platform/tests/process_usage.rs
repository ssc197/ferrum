//! Memory accounting of process trees (Linux): shared pages, PSS cost, pid identity.
#![cfg(target_os = "linux")]

use ferrum_platform::process::{MemMetric, ProcId, SampleOptions, process_start_time, sample_tree_with, signal_if_same};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const MIB: u64 = 1 << 20;

/// The tests fork and spawn; keep them from seeing each other's children.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn me() -> u32 {
    std::process::id()
}

fn with_pss() -> SampleOptions<'static> {
    SampleOptions { pss_if_server_rss_at_least: Some(0), ..Default::default() }
}

struct Forked(Vec<libc::pid_t>);

impl Drop for Forked {
    fn drop(&mut self) {
        for &p in &self.0 {
            // SAFETY: killing and reaping our own children.
            unsafe {
                libc::kill(p, libc::SIGKILL);
                libc::waitpid(p, std::ptr::null_mut(), 0);
            }
        }
    }
}

fn fork_sleepers(n: usize) -> Forked {
    let mut kids = Vec::new();
    for _ in 0..n {
        // SAFETY: the child only calls async-signal-safe functions (pause, _exit).
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            unsafe {
                libc::pause();
                libc::_exit(0);
            }
        }
        assert!(pid > 0);
        kids.push(pid);
    }
    Forked(kids)
}

fn per_call(mut f: impl FnMut()) -> Duration {
    f(); // warm
    let n = 50;
    let t = Instant::now();
    for _ in 0..n {
        f();
    }
    t.elapsed() / n
}

/// A parent and forked children sharing one large mapping were
/// reported 6 times over (1843 MiB of RSS against 309 MiB of PSS). The RSS sum is still
/// available (and large), the figure the limit uses is the PSS.
#[test]
fn forked_children_sharing_a_mapping_are_not_counted_several_times() {
    let _g = serial();
    let me = me();
    let start = process_start_time(me).unwrap();
    let opts = SampleOptions { expect_start: Some(start), ..with_pss() };

    // small tree: just this process
    let small_rss = per_call(|| {
        sample_tree_with(me, &SampleOptions::default()).unwrap();
    });
    let small_pss = per_call(|| {
        sample_tree_with(me, &opts).unwrap();
    });
    let before = sample_tree_with(me, &opts).unwrap().usage;

    // 200 MiB touched once, then three forks that keep the pages shared (copy on write)
    let mapping = vec![0xA5u8; (200 * MIB) as usize];
    std::hint::black_box(&mapping);
    let _kids = fork_sleepers(3);

    let s = sample_tree_with(me, &opts).unwrap();
    let u = s.usage;
    let rss_sum = u.server_rss_bytes;
    let pss = u.server_pss_bytes.expect("smaps_rollup readable");
    println!(
        "processes {}: RSS sum {} MiB, PSS {} MiB (before the mapping: PSS {} MiB), ratio {:.1}x",
        u.processes,
        rss_sum / MIB,
        pss / MIB,
        before.server_bytes() / MIB,
        rss_sum as f64 / pss as f64
    );
    assert_eq!(u.processes, 4);
    assert_eq!(u.metric(), MemMetric::Pss);
    assert_eq!(u.server_bytes(), pss);
    assert!(rss_sum >= 3 * 200 * MIB, "every process maps the whole region: {} MiB", rss_sum / MIB);
    assert!(pss <= 200 * MIB + before.server_bytes() + 30 * MIB, "the mapping is counted once: {} MiB", pss / MIB);
    assert!(pss >= 200 * MIB, "{} MiB", pss / MIB);
    assert_eq!(u.tools_rss_bytes, 0);

    // sampling cost on the larger tree
    let big_rss = per_call(|| {
        sample_tree_with(me, &SampleOptions::default()).unwrap();
    });
    let big_pss = per_call(|| {
        sample_tree_with(me, &opts).unwrap();
    });
    println!("cost per sample: 1 process: RSS {small_rss:?}, +PSS {small_pss:?}; 4 processes x 200 MiB: RSS {big_rss:?}, +PSS {big_pss:?}");
    drop(mapping);
}

/// A pid that is not the registered process is "exited", never a reading, and
/// never a signal target.
#[test]
fn a_recycled_pid_is_neither_measured_nor_signalled() {
    let _g = serial();
    let mut c = Command::new("sleep").arg("30").spawn().unwrap();
    let pid = c.id();
    let start = process_start_time(pid).unwrap();
    let id = ProcId { pid, start };
    let opts = |s| SampleOptions { expect_start: Some(s), ..Default::default() };

    assert!(sample_tree_with(pid, &opts(start)).is_some());
    // simulated recycling: the pid now belongs to a process that started at another time
    assert!(sample_tree_with(pid, &opts(start + 1)).is_none());
    assert!(!signal_if_same(ProcId { pid, start: start + 1 }, libc::SIGKILL));
    assert!(process_start_time(pid).is_some(), "the stranger was not touched");
    assert!(!std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap().contains(") Z"));

    assert!(signal_if_same(id, libc::SIGKILL));
    c.wait().unwrap();
    // reaped: the identity is gone, so it can neither be measured nor signalled
    assert!(sample_tree_with(pid, &opts(start)).is_none());
    assert!(!signal_if_same(id, libc::SIGKILL));
}

/// Build tools are reported apart from the server and its helpers; descendants of a tool
/// are tools.
#[test]
fn descendants_named_like_build_tools_are_the_tools_group() {
    let _g = serial();
    let dir = std::env::temp_dir().join(format!("ferrum-usage-tools-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let rustc = dir.join("rustc");
    std::fs::copy("/bin/sleep", &rustc).unwrap();
    let mut tool = Command::new(&rustc).arg("30").spawn().unwrap();
    let mut helper = Command::new("sleep").arg("30").spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let u = loop {
        let u = sample_tree_with(me(), &SampleOptions::default()).unwrap().usage;
        if u.tool_processes == 1 && u.processes >= 3 {
            break u;
        }
        assert!(Instant::now() < deadline, "{u:?}");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(u.tools_rss_bytes > 0 && u.server_rss_bytes > 0);
    assert_eq!(u.tools_rss_bytes + u.server_rss_bytes, u.rss_bytes + u.children_rss_bytes);
    for c in [&mut tool, &mut helper] {
        c.kill().unwrap();
        c.wait().unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}
