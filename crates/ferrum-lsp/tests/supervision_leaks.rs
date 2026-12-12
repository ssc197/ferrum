//! Nothing leaks after a supervised manager is dropped. Alone in its binary and a single
//! test, so the process-wide thread and child counts are meaningful.
#![cfg(target_os = "linux")]
mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use ferrum_lsp::supervisor::{SamplerConfig, SystemClock};
use ferrum_lsp::{LspEvent, LspManager, ManagerEvent, ManagerOptions, ResourceLimits};
use serde_json::json;

fn threads() -> usize {
    std::fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("Threads:"))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

/// Children of this process, zombies included (they stay listed until waited for).
fn children() -> Vec<u32> {
    let mut v = vec![];
    for t in std::fs::read_dir("/proc/self/task").unwrap().flatten() {
        if let Ok(s) = std::fs::read_to_string(t.path().join("children")) {
            v.extend(s.split_whitespace().filter_map(|x| x.parse::<u32>().ok()));
        }
    }
    v
}

#[test]
fn drop_leaves_no_threads_and_no_processes_behind() {
    let (base_threads, base_children) = (threads(), children());
    {
        let (w, rx) = waker();
        let opts = ManagerOptions {
            max_restarts: 3,
            backoff_base: Duration::from_millis(20),
            backoff_max: Duration::from_millis(200),
            shutdown_timeout: Duration::from_secs(10),
        };
        let sampler = SamplerConfig { min_interval: Duration::from_millis(20), max_interval: Duration::from_millis(100) };
        let mut m = LspManager::with_clock(vec![fake_config(&[])], w, opts, Arc::new(SystemClock::new()), sampler);
        // exercise the memory-kill path once as well: 40 MiB over a 30 MiB cap
        m.set_default_limits(ResourceLimits::disabled().with_hard_rss(Some(30 << 20)));
        let key = m.did_open(&root(), &uri("/tmp/a.fake"), "fake", 1, "").unwrap();
        let deadline = Instant::now() + TIMEOUT;
        let mut inited = false;
        let mut restarted = false;
        let mut sent = false;
        while !(inited && restarted) {
            assert!(Instant::now() < deadline, "scenario timed out");
            for e in m.poll() {
                match e {
                    ManagerEvent::Lsp { event: LspEvent::Initialized { .. }, .. } => inited = true,
                    ManagerEvent::ServerStarted { restart: true, .. } => restarted = true,
                    _ => {}
                }
            }
            if inited && !sent {
                let c = m.client(&key).unwrap();
                c.request_raw("fake/spawn_child", json!({"mib": 5}));
                c.request_raw("fake/alloc", json!({"mib": 40}));
                sent = true;
            }
            m.poll_supervision();
            let _ = rx.recv_timeout(Duration::from_millis(50));
        }
        // a live server with a child, then drop
    }
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let (t, c) = (threads(), children());
        if t <= base_threads && c.len() <= base_children.len() {
            eprintln!("threads {base_threads} -> {t}, children {} -> {}", base_children.len(), c.len());
            return;
        }
        assert!(Instant::now() < deadline, "leak: threads {base_threads} -> {t}, children {base_children:?} -> {c:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}
