//! Resource supervision: measurement, limits, restart policy, idle shutdown, sampler cost.
//! Allocation tests hold `HEAVY`, so at most ~100 MiB is resident at any time.
#![cfg(any(target_os = "linux", windows))]
mod common;

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use common::*;
use crossbeam_channel::Receiver;
use ferrum_lsp::manager::{ServerStatus, StopReason};
use ferrum_lsp::supervisor::{Clock, ManualClock, SamplerConfig, SystemClock};
use ferrum_lsp::{
    CpuRunaway, LimitAction, LspEvent, LspManager, ManagerEvent, ManagerOptions, ResourceLimits, ServerConfig, ServerKey,
    SupervisionEvent,
};
use serde_json::{json, Value};

const MIB: u64 = 1 << 20;

static HEAVY: Mutex<()> = Mutex::new(());

fn heavy() -> MutexGuard<'static, ()> {
    HEAVY.lock().unwrap_or_else(|e| e.into_inner())
}

fn fast() -> ManagerOptions {
    ManagerOptions {
        max_restarts: 3,
        backoff_base: Duration::from_millis(20),
        backoff_max: Duration::from_millis(200),
        shutdown_timeout: Duration::from_secs(10),
    }
}

fn quick_sampler() -> SamplerConfig {
    SamplerConfig { min_interval: Duration::from_millis(20), max_interval: Duration::from_millis(200) }
}

struct Sm {
    m: LspManager,
    rx: Receiver<()>,
    buf: Vec<ManagerEvent>,
    sup: Vec<SupervisionEvent>,
}

impl Sm {
    fn with(cfg: ServerConfig, limits: ResourceLimits, clock: Arc<dyn Clock>, sampler: SamplerConfig) -> Sm {
        let (w, rx) = waker();
        let waker: ferrum_lsp::Waker = Arc::new(move || w());
        let mut m = LspManager::with_clock(vec![cfg], waker, fast(), clock, sampler);
        m.set_default_limits(limits);
        Sm { m, rx, buf: vec![], sup: vec![] }
    }

    fn real(limits: ResourceLimits) -> Sm {
        Self::with(fake_config(&[]), limits, Arc::new(SystemClock::new()), quick_sampler())
    }

    fn pump(&mut self) {
        self.buf.extend(self.m.poll());
        self.sup.extend(self.m.poll_supervision());
    }

    fn wait_for<T>(&mut self, mut f: impl FnMut(&mut Sm) -> Option<T>) -> T {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            self.pump();
            if let Some(v) = f(self) {
                return v;
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            assert!(
                !rem.is_zero(),
                "timeout; events: {:?}; supervision: {:?}; stats {:?}",
                self.buf,
                self.sup,
                self.m.supervision_stats()
            );
            let _ = self.rx.recv_timeout(rem.min(Duration::from_millis(50)));
        }
    }

    fn wait_ev<T>(&mut self, mut f: impl FnMut(&ManagerEvent) -> Option<T>) -> T {
        self.wait_for(|s| {
            let i = s.buf.iter().position(|e| f(e).is_some())?;
            let e = s.buf.remove(i);
            f(&e)
        })
    }

    fn wait_sup<T>(&mut self, mut f: impl FnMut(&SupervisionEvent) -> Option<T>) -> T {
        self.wait_for(|s| {
            let i = s.sup.iter().position(|e| f(e).is_some())?;
            let e = s.sup.remove(i);
            f(&e)
        })
    }

    fn wait_init(&mut self) {
        self.wait_ev(|e| matches!(e, ManagerEvent::Lsp { event: LspEvent::Initialized { .. }, .. }).then_some(()));
    }

    fn open(&mut self, path: &str) -> ServerKey {
        self.m.did_open(&root(), &uri(path), "fake", 1, "text").unwrap()
    }

    /// Send a request without waiting: the answer may never come (the server gets stopped).
    fn fire(&mut self, key: &ServerKey, method: &str, params: Value) {
        self.m.client(key).expect("running").request_raw(method, params);
    }

    fn call(&mut self, key: &ServerKey, method: &str, params: Value) -> Result<Value, ferrum_lsp::ResponseError> {
        let id = self.m.client(key).expect("running").request_raw(method, params);
        self.wait_ev(|e| match e {
            ManagerEvent::Lsp { event: LspEvent::Response { id: i, result, .. }, .. } if *i == id => Some(result.clone()),
            _ => None,
        })
    }
}

#[cfg(target_os = "linux")]
fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z"))
}

#[cfg(target_os = "linux")]
fn wait_dead(pids: &[u32]) {
    let deadline = Instant::now() + TIMEOUT;
    while pids.iter().any(|p| alive(*p)) {
        assert!(Instant::now() < deadline, "still alive: {:?}", pids.iter().filter(|p| alive(**p)).collect::<Vec<_>>());
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn disabled() -> ResourceLimits {
    ResourceLimits::disabled()
}

#[test]
fn usage_covers_the_whole_process_tree_within_tolerance() {
    let _h = heavy();
    let mut sm = Sm::real(disabled());
    let key = sm.open("/tmp/a.fake");
    sm.wait_init();
    let sample = |sm: &Sm| sm.m.client(&key).unwrap().sample_usage().expect("measurable");
    let base = sample(&sm);
    assert_eq!(base.processes, 1);
    assert!(base.rss_bytes > MIB);
    sm.call(&key, "fake/alloc", json!({"mib": 50})).unwrap();
    let after = sample(&sm);
    let grew = (after.rss_bytes - base.rss_bytes) as f64 / MIB as f64;
    eprintln!("accuracy: allocated 50 MiB, own RSS grew {grew:.1} MiB");
    assert!((48.0..=54.0).contains(&grew), "grew {grew}");
    let child = sm.call(&key, "fake/spawn_child", json!({"mib": 40})).unwrap()["pid"].as_u64().unwrap();
    // the child needs a moment to allocate: wait on the measurement, not on a sleep
    let deadline = Instant::now() + TIMEOUT;
    let u = loop {
        let u = sample(&sm);
        if u.children_rss_bytes >= 40 * MIB {
            break u;
        }
        assert!(Instant::now() < deadline, "child never reached 40 MiB: {u:?}");
        std::thread::sleep(Duration::from_millis(10));
    };
    eprintln!(
        "accuracy: child 40 MiB, children RSS {:.1} MiB; tree total {:.1} MiB; processes {}",
        u.children_rss_bytes as f64 / MIB as f64,
        u.total_rss_bytes() as f64 / MIB as f64,
        u.processes
    );
    assert!(u.children_rss_bytes <= 40 * MIB + 8 * MIB, "{u:?}");
    assert_eq!(u.processes, 2);
    assert!(u.rss_bytes >= after.rss_bytes - 2 * MIB);
    assert_eq!(u.total_rss_bytes(), u.rss_bytes + u.children_rss_bytes);
    #[cfg(target_os = "linux")]
    {
        assert!(u.threads >= 2);
        assert!(alive(child as u32));
    }
    // the sampler publishes the same through the manager API
    let published = sm.wait_for(|s| s.m.usage(&key).filter(|u| u.children_rss_bytes >= 40 * MIB));
    assert!(published.cpu_time_ms < 60_000);
    assert_eq!(sm.m.usage_all().len(), 1);
    #[cfg(not(target_os = "linux"))]
    let _ = child;
    // a graceful stop of the server takes its descendants with it
    sm.m.shutdown_blocking(Duration::from_secs(10));
    #[cfg(target_os = "linux")]
    wait_dead(&[child as u32]);
}

#[test]
fn soft_warning_fires_once_per_crossing_with_hysteresis() {
    let _h = heavy();
    let mut sm = Sm::real(disabled().with_soft_rss(Some(40 * MIB)));
    let key = sm.open("/tmp/a.fake");
    sm.wait_init();
    sm.call(&key, "fake/alloc", json!({"mib": 50})).unwrap();
    let (limit, usage) = sm.wait_sup(|e| match e {
        SupervisionEvent::ServerMemoryWarning { limit, usage, .. } => Some((*limit, *usage)),
        _ => None,
    });
    assert_eq!(limit, 40 * MIB);
    // The warning carries the figure the policy compared (PSS of the server group where
    // available); `total_rss_bytes` is a differently-read, display-only number that can lag it
    // while the allocation is still being sampled.
    assert!(usage.limit_bytes() >= 40 * MIB);
    // stays above for many more samples: no second warning
    let at = sm.m.supervision_stats().samples;
    sm.wait_for(|s| (s.m.supervision_stats().samples >= at + 8).then_some(()));
    assert!(!sm.sup.iter().any(|e| matches!(e, SupervisionEvent::ServerMemoryWarning { .. })));
    // dropping to 85% of the limit is not enough to re-arm (needs < 90%... which 50-?)
    sm.call(&key, "fake/free", Value::Null).unwrap();
    sm.wait_for(|s| s.m.usage(&key).filter(|u| u.total_rss_bytes() < 36 * MIB));
    sm.call(&key, "fake/alloc", json!({"mib": 50})).unwrap();
    sm.wait_sup(|e| matches!(e, SupervisionEvent::ServerMemoryWarning { .. }).then_some(()));
    assert_eq!(sm.m.status(&key), Some(ServerStatus::Running), "a warning never stops the server");
}

#[cfg(target_os = "linux")]
#[test]
fn hard_limit_stops_the_whole_tree_gracefully_and_restarts() {
    let _h = heavy();
    let exit_file = std::env::temp_dir().join(format!("ferrum-lsp-sup-exit-{}", std::process::id()));
    let _ = std::fs::remove_file(&exit_file);
    let cfg = fake_config(&[("FAKE_LSP_EXIT_FILE", exit_file.to_str().unwrap())]);
    let limits = disabled().with_hard_rss(Some(80 * MIB)).with_hard_confirmation(3, Duration::from_millis(60)).with_max_restarts_for_memory(5, Duration::from_secs(600));
    let mut sm = Sm::with(cfg, limits, Arc::new(SystemClock::new()), quick_sampler());
    let u = uri("/tmp/a.fake");
    let key = sm.open("/tmp/a.fake");
    sm.wait_init();
    let server_pid = sm.m.client(&key).unwrap().process_id();
    let c1 = sm.call(&key, "fake/spawn_child", json!({"mib": 25})).unwrap()["pid"].as_u64().unwrap() as u32;
    let c2 = sm.call(&key, "fake/spawn_child", json!({"mib": 25, "detach": true})).unwrap()["pid"].as_u64().unwrap() as u32;
    // wait until the sampler has seen both children (so the detached one is in the snapshot)
    sm.wait_for(|s| s.m.usage(&key).filter(|u| u.processes == 3 && u.children_rss_bytes >= 40 * MIB));
    sm.fire(&key, "fake/alloc", json!({"mib": 40}));
    let (usage, limit, action) = sm.wait_sup(|e| match e {
        SupervisionEvent::ServerMemoryLimitExceeded { usage, limit, action, os_enforced: false, .. } => Some((*usage, *limit, *action)),
        _ => None,
    });
    assert_eq!(limit, 80 * MIB);
    assert!(usage.total_rss_bytes() >= 80 * MIB);
    assert!(matches!(action, LimitAction::Restarting { .. }));
    // nothing of the old tree survives, including the child that left the process group
    wait_dead(&[server_pid, c1, c2]);
    // graceful first: the server saw shutdown then exit
    assert_eq!(std::fs::read_to_string(&exit_file).unwrap_or_default(), "clean");
    // restarted through the existing contract
    let docs = sm.wait_ev(|e| match e {
        ManagerEvent::ServerStarted { restart: true, documents, .. } => Some(documents.clone()),
        _ => None,
    });
    assert_eq!(docs, vec![u]);
    assert_eq!(sm.m.status(&key), Some(ServerStatus::Running));
    assert_ne!(sm.m.client(&key).unwrap().process_id(), server_pid);
    assert_eq!(sm.call(&key, "fake/echo", json!("again")).unwrap(), json!("again"));
    let _ = std::fs::remove_file(&exit_file);
}

#[test]
fn repeated_memory_kills_leave_the_server_stopped_until_explicit_restart() {
    let _h = heavy();
    let limits = disabled().with_hard_rss(Some(60 * MIB)).with_hard_confirmation(3, Duration::from_millis(60)).with_max_restarts_for_memory(2, Duration::from_secs(600));
    let mut sm = Sm::real(limits);
    let key = sm.open("/tmp/a.fake");
    let mut actions = vec![];
    for n in 1..=3 {
        sm.wait_init();
        sm.fire(&key, "fake/alloc", json!({"mib": 70}));
        let a = sm.wait_sup(|e| match e {
            SupervisionEvent::ServerMemoryLimitExceeded { action, .. } => Some(*action),
            _ => None,
        });
        actions.push(a);
        if n < 3 {
            sm.wait_ev(|e| matches!(e, ManagerEvent::ServerStarted { restart: true, .. }).then_some(()));
        }
    }
    assert!(matches!(actions[0], LimitAction::Restarting { delay } if delay == Duration::from_millis(20)));
    assert!(matches!(actions[1], LimitAction::Restarting { delay } if delay == Duration::from_millis(40)));
    assert_eq!(actions[2], LimitAction::Stopped);
    sm.wait_sup(|e| matches!(e, SupervisionEvent::ServerStopped { reason: StopReason::MemoryLimit, .. }).then_some(()));
    assert_eq!(sm.m.status(&key), Some(ServerStatus::Stopped(StopReason::MemoryLimit)));
    // no restart storm: nothing starts again on its own (a negative needs a real wait)
    sm.buf.clear();
    let until = Instant::now() + Duration::from_millis(600);
    while Instant::now() < until {
        sm.pump();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!sm.buf.iter().any(|e| matches!(e, ManagerEvent::ServerStarted { .. })), "{:?}", sm.buf);
    assert!(sm.m.client(&key).is_none());
    // opening another document does not revive it either, but is remembered
    sm.m.did_open(&root(), &uri("/tmp/b.fake"), "fake", 1, "");
    assert!(sm.m.client(&key).is_none());
    // explicit restart clears the state, re-opens both documents
    assert!(sm.m.restart(&key));
    let docs = sm.wait_ev(|e| match e {
        ManagerEvent::ServerStarted { restart: true, documents, .. } => Some(documents.len()),
        _ => None,
    });
    assert_eq!(docs, 2);
    sm.wait_init();
    assert_eq!(sm.m.status(&key), Some(ServerStatus::Running));
    // the memory-kill count was cleared: the next kill restarts again instead of stopping
    sm.fire(&key, "fake/alloc", json!({"mib": 70}));
    let a = sm.wait_sup(|e| match e {
        SupervisionEvent::ServerMemoryLimitExceeded { action, .. } => Some(*action),
        _ => None,
    });
    assert!(matches!(a, LimitAction::Restarting { .. }));
    assert!(!sm.m.restart(&ServerKey { language_id: "nope".into(), root: root() }));
}

#[test]
fn idle_server_shuts_down_and_lazy_restart_reopens_documents() {
    let clock = ManualClock::new();
    let limits = disabled().with_idle_shutdown(Some(Duration::from_secs(300)));
    let mut sm = Sm::with(fake_config(&[]), limits, clock.clone(), SamplerConfig::default());
    let (a, b) = (uri("/tmp/a.fake"), uri("/tmp/b.fake"));
    let key = sm.open("/tmp/a.fake");
    sm.wait_init();
    #[cfg(target_os = "linux")]
    let pid1 = sm.m.client(&key).unwrap().process_id();
    // an open document keeps it alive however long
    clock.advance(Duration::from_secs(3600));
    sm.pump();
    assert!(sm.sup.is_empty());
    sm.m.did_close(&a);
    clock.advance(Duration::from_secs(299));
    sm.pump();
    assert!(sm.sup.is_empty() && sm.m.client(&key).is_some());
    // reopening resets the countdown
    sm.m.did_open(&root(), &a, "fake", 2, "text");
    clock.advance(Duration::from_secs(1000));
    sm.pump();
    assert!(sm.sup.is_empty());
    sm.m.did_close(&a);
    clock.advance(Duration::from_secs(300));
    let reason = sm.wait_sup(|e| match e {
        SupervisionEvent::ServerStopped { reason, .. } => Some(*reason),
        _ => None,
    });
    assert_eq!(reason, StopReason::Idle);
    assert_eq!(sm.m.status(&key), Some(ServerStatus::Stopped(StopReason::Idle)));
    assert!(sm.m.client(&key).is_none());
    assert!(sm.m.usage(&key).is_none());
    #[cfg(target_os = "linux")]
    wait_dead(&[pid1]);
    // no more events while stopped, however much time passes
    clock.advance(Duration::from_secs(86_400));
    sm.pump();
    assert!(sm.sup.is_empty());
    // next open starts it again; the document goes out exactly once
    sm.buf.clear();
    sm.m.did_open(&root(), &b, "fake", 1, "bee");
    let docs = sm.wait_ev(|e| match e {
        ManagerEvent::ServerStarted { restart: true, documents, .. } => Some(documents.clone()),
        _ => None,
    });
    assert!(docs.is_empty(), "the opened document is sent by did_open itself: {docs:?}");
    sm.wait_init();
    let got = sm.call(&key, "fake/received", Value::Null).unwrap();
    let opens: Vec<&Value> = got.as_array().unwrap().iter().filter(|m| m["method"] == "textDocument/didOpen").collect();
    assert_eq!(opens.len(), 1, "{got}");
    assert_eq!(opens[0]["params"]["textDocument"]["text"], "bee");
    assert_eq!(sm.m.status(&key), Some(ServerStatus::Running));
    // and it goes idle again later
    sm.m.did_close(&b);
    clock.advance(Duration::from_secs(300));
    sm.wait_sup(|e| matches!(e, SupervisionEvent::ServerStopped { reason: StopReason::Idle, .. }).then_some(()));
}

#[test]
fn no_idle_shutdown_when_disabled() {
    let clock = ManualClock::new();
    let mut sm = Sm::with(fake_config(&[]), disabled(), clock.clone(), SamplerConfig::default());
    let a = uri("/tmp/a.fake");
    let key = sm.open("/tmp/a.fake");
    sm.wait_init();
    sm.m.did_close(&a);
    clock.advance(Duration::from_secs(10 * 86_400));
    sm.pump();
    assert!(sm.sup.is_empty());
    assert_eq!(sm.m.status(&key), Some(ServerStatus::Running));
}

#[test]
fn idle_server_costs_a_bounded_number_of_samples_and_no_ui_wakes() {
    let clock = ManualClock::new();
    // the shipped defaults (limits on, idle shutdown on); a document stays open
    let mut sm = Sm::with(fake_config(&[]), ResourceLimits::default(), clock.clone(), SamplerConfig::default());
    sm.open("/tmp/a.fake");
    sm.wait_init();
    sm.pump();
    let wakes_before = sm.m.supervision_stats().wakes;
    let samples_before = sm.m.supervision_stats().samples;
    for _ in 0..3600 {
        clock.advance(Duration::from_secs(1));
    }
    let st = sm.m.supervision_stats();
    let samples = st.samples - samples_before;
    eprintln!("idle server, 1 simulated hour: {samples} samples, {} sampler wakes, passes {}", st.wakes - wakes_before, st.passes);
    // Parked after a few quiet samples: an idle server costs no periodic sampling at all.
    assert!(samples <= 1 + ferrum_lsp::supervisor::PARK_AFTER as u64, "{samples} samples in an hour");
    assert_eq!(st.wakes, wakes_before, "the sampler never wakes the UI for an idle server");
    sm.pump();
    assert!(sm.sup.is_empty());
    #[cfg(target_os = "linux")]
    assert!(sm.m.usage_all().iter().all(|(_, u)| u.rss_bytes > 0));
    // no sampler wakes at all when nothing runs: a manager without servers
    let (w, _rx) = waker();
    let idle = LspManager::with_clock(vec![fake_config(&[])], w, fast(), ManualClock::new(), SamplerConfig::default());
    assert_eq!(idle.supervision_stats().samples, 0);
    assert!(!idle.supervision_stats().thread_running);
}

#[test]
fn cpu_runaway_is_a_warning_only_and_needs_no_outstanding_request() {
    // A real spinning process: how much of a core it gets, and how evenly, depends on how many
    // other processes want one (on a busy machine it can sit descheduled for 100s of ms), so
    // neither "50%" nor "400 ms in a row" is reachable under load. Detection of a spinner on the
    // real measurement path is still proved by a deliberately tiny rate and window; the spin lasts
    // far longer than anything the test waits for, so the episode never ends before it is seen.
    const THRESHOLD: u32 = 1;
    let limits = disabled().with_cpu_runaway(Some(CpuRunaway { percent: THRESHOLD, for_duration: Duration::from_millis(100) }));
    let mut sm = Sm::real(limits);
    let key = sm.open("/tmp/a.fake");
    sm.wait_init();
    sm.call(&key, "fake/spin", json!({"ms": 60_000})).unwrap();
    let (percent, dur) = sm.wait_sup(|e| match e {
        SupervisionEvent::ServerCpuRunaway { percent, for_duration, .. } => Some((*percent, *for_duration)),
        _ => None,
    });
    assert!(percent >= THRESHOLD);
    assert_eq!(dur, Duration::from_millis(100));
    // report only: still the same running server, and only one warning for the episode
    assert_eq!(sm.m.status(&key), Some(ServerStatus::Running));
    let n = sm.m.supervision_stats().samples;
    sm.wait_for(|s| (s.m.supervision_stats().samples >= n + 10).then_some(()));
    // One warning per episode: a further warning is only allowed after the episode ended (a
    // starved spinner can fall below even 1% for a window: a recovery, then a new episode).
    let warned = sm.sup.iter().filter(|e| matches!(e, SupervisionEvent::ServerCpuRunaway { .. })).count();
    let recovered = sm.sup.iter().filter(|e| matches!(e, SupervisionEvent::ServerCpuRecovered { .. })).count();
    assert!(warned <= recovered, "{warned} further warnings, {recovered} recoveries: {:?}", sm.sup);
}

#[test]
fn limits_can_be_set_per_language_and_changed_while_running() {
    let _h = heavy();
    let mut sm = Sm::real(disabled());
    let key = sm.open("/tmp/a.fake");
    sm.wait_init();
    assert_eq!(sm.m.limits_for_server(&key), disabled());
    let l = disabled().with_soft_rss(Some(30 * MIB));
    sm.m.set_limits("fake", Some(l));
    assert_eq!(sm.m.limits_for_server(&key), l);
    sm.call(&key, "fake/alloc", json!({"mib": 40})).unwrap();
    sm.wait_sup(|e| matches!(e, SupervisionEvent::ServerMemoryWarning { limit, .. } if *limit == 30 * MIB).then_some(()));
    sm.m.set_limits("fake", None);
    assert_eq!(sm.m.limits_for_server(&key), disabled());
}

#[cfg(windows)]
#[test]
fn windows_job_object_is_measured_and_can_be_capped() {
    let _h = heavy();
    let limits = disabled().with_hard_rss(Some(2048 * MIB)).with_os_cap(true);
    let mut sm = Sm::real(limits);
    let key = sm.open("/tmp/a.fake");
    sm.wait_init();
    let c = sm.m.client(&key).unwrap();
    let base = c.sample_usage().expect("job measurable");
    assert!(base.rss_bytes > 0 && base.processes >= 1);
    sm.call(&key, "fake/alloc", json!({"mib": 50})).unwrap();
    sm.call(&key, "fake/spawn_child", json!({"mib": 30})).unwrap();
    let u = sm.wait_for(|s| s.m.usage(&key).filter(|u| u.children_rss_bytes >= 28 * MIB));
    assert!(u.rss_bytes >= base.rss_bytes + 45 * MIB);
    assert!(u.cpu_time_ms < 60_000);
    assert!(sm.m.client(&key).unwrap().set_os_memory_limit(4096 * MIB));
    assert!(!sm.m.client(&key).unwrap().os_memory_limit_hit());
}

// ---------------------------------------------------------------- tool classification

/// A copy of the fake server named like a build tool, so a child started from it is
/// classified as a tool.
#[cfg(target_os = "linux")]
fn tool_copy(dir: &std::path::Path, name: &str) -> String {
    let p = dir.join(name);
    std::fs::copy(fake_bin(), &p).unwrap();
    p.to_str().unwrap().to_string()
}

/// 19b: 120 MiB held by a `rustc` the server launched is the compile job's memory: reported
/// separately and never counted against (or killed by) the limit; the same 120 MiB in a
/// helper that is not a build tool is the server's.
#[cfg(target_os = "linux")]
#[test]
fn build_tools_are_reported_separately_and_never_hit_the_limit() {
    let _h = heavy();
    let dir = tempfile::tempdir().unwrap();
    let rustc = tool_copy(dir.path(), "rustc");
    let cfg = fake_config(&[("FAKE_LSP_CHILD_EXE", &rustc)]);
    let limits = disabled().with_hard_rss(Some(80 * MIB)).with_hard_confirmation(3, Duration::from_millis(60));
    let mut sm = Sm::with(cfg, limits, Arc::new(SystemClock::new()), quick_sampler());
    let key = sm.open("/tmp/a.fake");
    sm.wait_init();
    let tool_pid = sm.call(&key, "fake/spawn_child", json!({"mib": 120})).unwrap()["pid"].as_u64().unwrap() as u32;
    let u = sm.wait_for(|s| s.m.usage(&key).filter(|u| u.tools_bytes >= 110 * MIB));
    assert!(u.server_bytes < 40 * MIB, "{u:?}");
    assert!(u.total_rss_bytes() >= 110 * MIB, "the tree total still includes the tool: {u:?}");
    assert_eq!(u.limit_bytes(), u.server_bytes);
    // many samples over the (tree-wise) limit: nothing happens
    let at = sm.m.supervision_stats().samples;
    sm.wait_for(|s| (s.m.supervision_stats().samples >= at + 15).then_some(()));
    sm.pump();
    assert!(!sm.sup.iter().any(|e| matches!(e, SupervisionEvent::ServerMemoryLimitExceeded { .. })), "{:?}", sm.sup);
    assert_eq!(sm.m.status(&key), Some(ServerStatus::Running));
    // the server's own memory over the limit still counts
    sm.fire(&key, "fake/alloc", json!({"mib": 90}));
    sm.wait_sup(|e| matches!(e, SupervisionEvent::ServerMemoryLimitExceeded { .. }).then_some(()));
    wait_dead(&[tool_pid]);
}

/// 19a: PSS is read only near a limit, and decisions use it; far from any limit the cheap RSS
/// figure is reported.
#[cfg(target_os = "linux")]
#[test]
fn pss_is_read_only_near_a_limit() {
    let _h = heavy();
    let mut sm = Sm::real(disabled().with_soft_rss(Some(60 * MIB)));
    let key = sm.open("/tmp/a.fake");
    sm.wait_init();
    let u = sm.wait_for(|s| s.m.usage(&key));
    assert_eq!((u.metric, u.pss_bytes), (ferrum_lsp::MemoryMetric::Rss, None), "far below 80% of the limit: {u:?}");
    assert_eq!(u.server_bytes, u.rss_bytes);
    sm.call(&key, "fake/alloc", json!({"mib": 65})).unwrap();
    let u = sm.wait_for(|s| s.m.usage(&key).filter(|u| u.pss_bytes.is_some() && u.rss_bytes >= 65 * MIB));
    assert_eq!(u.metric, ferrum_lsp::MemoryMetric::Pss);
    assert_eq!(Some(u.server_bytes), u.pss_bytes);
    assert!(u.server_bytes >= 65 * MIB && u.server_bytes <= u.rss_bytes + MIB, "{u:?}");
    sm.wait_sup(|e| matches!(e, SupervisionEvent::ServerMemoryWarning { .. }).then_some(()));
}

/// 19e: a hard limit that is not an explicit user limit may kill, but never leaves the
/// server stopped.
#[cfg(target_os = "linux")]
#[test]
fn only_an_explicit_limit_can_leave_the_server_stopped() {
    let _h = heavy();
    let mut limits = disabled().with_hard_confirmation(2, Duration::ZERO).with_max_restarts_for_memory(1, Duration::from_secs(600));
    limits.hard_rss = Some(60 * MIB);
    assert!(!limits.hard_explicit);
    let mut sm = Sm::real(limits);
    let key = sm.open("/tmp/a.fake");
    for n in 1..=3 {
        sm.wait_init();
        sm.fire(&key, "fake/alloc", json!({"mib": 70}));
        let a = sm.wait_sup(|e| match e {
            SupervisionEvent::ServerMemoryLimitExceeded { action, .. } => Some(*action),
            _ => None,
        });
        assert!(matches!(a, LimitAction::Restarting { .. }), "kill {n}: {a:?}");
        sm.wait_ev(|e| matches!(e, ManagerEvent::ServerStarted { restart: true, .. }).then_some(()));
    }
}

/// 20: the server dies abruptly leaving a child in its process group (never sampled, so no
/// member list knows it): the group is killed while the dead server is still an unreaped
/// zombie pinning its pid, and only THEN reaped.
#[cfg(target_os = "linux")]
#[test]
fn group_kill_happens_before_the_reap() {
    let mut tc = Tc::start(&[]);
    tc.wait_init();
    let child = tc.call("fake/spawn_child", json!({"mib": 1}))["pid"].as_u64().unwrap() as u32;
    assert!(alive(child));
    // the server exits in the middle of the request: no answer, no shutdown handshake
    tc.client.request_raw("fake/script", json!({"actions": [{"exit": 0}]}));
    tc.wait(|e| matches!(e, LspEvent::ServerExited { .. }).then_some(()));
    wait_dead(&[child]);
    assert_eq!(tc.client.exit_trace(), ["group-kill", "reaped"]);
}

/// 22 (library level, see also the supervisor unit tests): usage reads from the UI thread
/// do not depend on the sampler at all.
#[test]
fn usage_read_does_not_probe() {
    let clock = ManualClock::new();
    let mut sm = Sm::with(fake_config(&[]), disabled(), clock.clone(), SamplerConfig::default());
    let key = sm.open("/tmp/a.fake");
    sm.wait_init();
    let before = sm.m.supervision_stats().samples;
    for _ in 0..100 {
        let _ = sm.m.usage(&key);
    }
    assert_eq!(sm.m.supervision_stats().samples, before);
}
