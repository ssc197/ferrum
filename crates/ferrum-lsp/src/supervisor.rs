//! One shared sampler thread for all language servers.
//!
//! * No servers registered: the thread does not exist (it is started with the first
//!   registration) or sleeps on a condvar without a timeout.
//! * Servers registered: the thread sleeps until the earliest due sample or idle deadline.
//!   Each server has its own interval: [`SamplerConfig::min_interval`] while it is busy
//!   (messages moved, CPU time advanced, memory jumped, memory close to a limit) and
//!   doubling per quiet sample up to [`SamplerConfig::max_interval`].
//! * **Parked when quiet**: after [`PARK_AFTER`] consecutive quiet samples (no message
//!   moved, CPU idle, memory steady and not near a limit, no child processes such as build
//!   tools) a server is not sampled at all
//!   until it shows activity again: every message it sends or receives calls
//!   [`Supervisor::touch`] (the client's activity hook), which puts it back on the
//!   `min_interval` schedule. An idle editor with an idle server therefore has no periodic
//!   wakeup. Residual: a server that starts spinning or growing WITHOUT exchanging any
//!   message is noticed only at its next message.
//! * The UI [`Waker`] is called only after a pass that produced a [`Decision`] (a threshold
//!   was crossed, the idle deadline elapsed): never per sample.
//!
//! * Probes run WITHOUT the state lock: the sampler snapshots the servers that are due
//!   under the lock, releases it, probes (a few `/proc` reads, milliseconds for big trees),
//!   and re-locks to apply the results (a server unregistered meanwhile is skipped).
//!   `register`, `unregister`, `set_limits`, `set_idle_deadline` and `usage` called from
//!   the UI thread never wait for a probe.
//! * A probe is asked to read the expensive PSS figure only when the cheap RSS reading is
//!   at least [`PSS_START_FRACTION`] of the lowest configured limit ([`ProbeRequest`]).
//!
//! Time comes from an injectable [`Clock`] so tests can simulate hours in microseconds
//! ([`ManualClock`]).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::resource::{Activity, Finding, PolicyState, ResourceLimits, ResourceUsage};
use crate::Waker;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Time source of the supervisor.
pub trait Clock: Send + Sync + 'static {
    /// Monotonic time since an arbitrary origin.
    fn now(&self) -> Duration;
    /// How long the sampler thread may really sleep to wait `d` of clock time; `None`
    /// means "until notified" (a simulated clock that only moves when told to).
    fn real_timeout(&self, d: Duration) -> Option<Duration>;
    /// True for a clock that only moves when told to (the sampler then re-checks for time
    /// that moved while it worked).
    fn is_simulated(&self) -> bool {
        false
    }
    /// The sampler gives the clock a function that wakes it (simulated clocks call it
    /// whenever time moves).
    fn attach(&self, _wake: Arc<dyn Fn() + Send + Sync>) {}
    /// The sampler finished a pass at clock time `observed` (`Duration::MAX` when it ends).
    fn ack(&self, _observed: Duration) {}
}

/// The real monotonic clock.
pub struct SystemClock {
    origin: Instant,
}

impl SystemClock {
    pub fn new() -> Self {
        Self { origin: Instant::now() }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.origin.elapsed()
    }
    fn real_timeout(&self, d: Duration) -> Option<Duration> {
        Some(d)
    }
}

/// A clock that moves only on [`ManualClock::advance`], for tests. `advance` returns when
/// the sampler has processed the new time, so tests need no sleeps.
pub struct ManualClock {
    now: Mutex<Duration>,
    acked: Mutex<Duration>,
    acked_cv: Condvar,
    wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl ManualClock {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            now: Mutex::new(Duration::ZERO),
            acked: Mutex::new(Duration::ZERO),
            acked_cv: Condvar::new(),
            wake: Mutex::new(None),
        })
    }

    /// Move time forward and wait (up to 30 s real time) until the sampler has acted on it.
    pub fn advance(&self, d: Duration) {
        let target = {
            let mut n = lock(&self.now);
            *n += d;
            *n
        };
        let wake = lock(&self.wake).clone();
        let Some(wake) = wake else { return };
        wake();
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut a = lock(&self.acked);
        while *a < target {
            let rem = deadline.saturating_duration_since(Instant::now());
            assert!(!rem.is_zero(), "sampler did not acknowledge simulated time {target:?}");
            a = self.acked_cv.wait_timeout(a, rem).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Duration {
        *lock(&self.now)
    }
    fn real_timeout(&self, _d: Duration) -> Option<Duration> {
        None
    }
    fn is_simulated(&self) -> bool {
        true
    }
    fn attach(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        *lock(&self.wake) = Some(wake);
        // a late-starting sampler has nothing outstanding
        let n = *lock(&self.now);
        self.ack(n);
    }
    fn ack(&self, observed: Duration) {
        let mut a = lock(&self.acked);
        if observed > *a {
            *a = observed;
        }
        self.acked_cv.notify_all();
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SamplerConfig {
    /// Interval while a server is busy.
    pub min_interval: Duration,
    /// Ceiling of the exponential back-off while all is quiet.
    pub max_interval: Duration,
}

impl Default for SamplerConfig {
    fn default() -> Self {
        Self { min_interval: Duration::from_secs(1), max_interval: Duration::from_secs(60) }
    }
}

/// Measures one server; `None` when it cannot be measured (gone).
pub type Probe = Arc<dyn Fn() -> Option<(ResourceUsage, Activity)> + Send + Sync>;

type ProbeResult = Option<(ResourceUsage, Activity)>;

/// What the sampler asks of a probe this time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProbeRequest {
    /// Also measure PSS when the server group's RSS is at least this many bytes (`None`:
    /// RSS only).
    pub pss_if_server_rss_at_least: Option<u64>,
}

/// A [`Probe`] that takes the sampler's [`ProbeRequest`].
pub type ProbeFn = Arc<dyn Fn(ProbeRequest) -> Option<(ResourceUsage, Activity)> + Send + Sync>;

/// A probe that took `c` is not repeated within `c * DUTY_CYCLE_DIVISOR` (sampler duty <= 1%).
pub const DUTY_CYCLE_DIVISOR: u32 = 100;

/// PSS is read once the cheap RSS figure reaches this fraction of the lowest limit.
pub const PSS_START_FRACTION: f64 = 0.8;

fn pss_threshold(l: &ResourceLimits) -> Option<u64> {
    let lowest = match (l.soft_rss, l.hard_rss) {
        (Some(s), Some(h)) => Some(s.min(h)),
        (s, h) => s.or(h),
    };
    lowest.map(|v| (v as f64 * PSS_START_FRACTION) as u64)
}

/// Something the manager should act on or tell the user.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub id: u64,
    pub kind: DecisionKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DecisionKind {
    Soft(ResourceUsage),
    Hard(ResourceUsage),
    /// Usage fell back below the soft-limit re-arm level.
    SoftRearmed,
    CpuRecovered,
    CpuRunaway { usage: ResourceUsage, percent: u32 },
    Idle,
}

/// Counters for tests and diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SamplerStats {
    /// Probes run.
    pub samples: u64,
    /// Times the UI waker was called by the sampler.
    pub wakes: u64,
    /// Times the sampler thread woke up and did work or re-evaluated.
    pub passes: u64,
    /// Servers currently registered.
    pub registered: usize,
    /// Is the sampler thread alive?
    pub thread_running: bool,
}

struct Entry {
    probe: ProbeFn,
    limits: ResourceLimits,
    policy: PolicyState,
    interval: Duration,
    next_due: Duration,
    last_messages: Option<u64>,
    last_rss: u64,
    idle_deadline: Option<Duration>,
    idle_fired: bool,
    /// Consecutive quiet samples, and whether sampling is parked (see the module docs).
    quiet: u32,
    parked: bool,
}

/// Quiet samples after which a server is parked.
pub const PARK_AFTER: u32 = 3;

struct State {
    entries: HashMap<u64, Entry>,
    shutdown: bool,
}

struct Shared {
    state: Mutex<State>,
    cv: Condvar,
    clock: Arc<dyn Clock>,
    cfg: SamplerConfig,
    waker: Waker,
    decisions: Mutex<Vec<Decision>>,
    usages: Mutex<HashMap<u64, ResourceUsage>>,
    samples: AtomicU64,
    wakes: AtomicU64,
    passes: AtomicU64,
}

pub struct Supervisor {
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
    next_id: AtomicU64,
}

impl Supervisor {
    pub fn new(clock: Arc<dyn Clock>, waker: Waker, cfg: SamplerConfig) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State { entries: HashMap::new(), shutdown: false }),
                cv: Condvar::new(),
                clock,
                cfg,
                waker,
                decisions: Mutex::new(Vec::new()),
                usages: Mutex::new(HashMap::new()),
                samples: AtomicU64::new(0),
                wakes: AtomicU64::new(0),
                passes: AtomicU64::new(0),
            }),
            thread: Mutex::new(None),
            next_id: AtomicU64::new(1),
        }
    }

    pub fn now(&self) -> Duration {
        self.shared.clock.now()
    }

    /// Start supervising a server. Starts the sampler thread if it is not running.
    pub fn register(&self, probe: Probe, limits: ResourceLimits) -> u64 {
        self.register_with(Arc::new(move |_| probe()), limits)
    }

    /// [`register`](Self::register) with a probe that receives the sampler's request.
    pub fn register_with(&self, probe: ProbeFn, limits: ResourceLimits) -> u64 {
        self.ensure_thread();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let now = self.shared.clock.now();
        let mut st = lock(&self.shared.state);
        st.entries.insert(
            id,
            Entry {
                probe,
                limits,
                policy: PolicyState::new(),
                interval: self.shared.cfg.min_interval,
                next_due: now + self.shared.cfg.min_interval,
                last_messages: None,
                last_rss: 0,
                idle_deadline: None,
                idle_fired: false,
                quiet: 0,
                parked: false,
            },
        );
        self.shared.cv.notify_all();
        id
    }

    /// The server showed activity (a message moved): a parked server is sampled again.
    pub fn touch(&self, id: u64) {
        touch(&self.shared, id);
    }

    /// A `Fn` calling [`Supervisor::touch`] for `id` (the client's activity hook).
    pub fn toucher(&self, id: u64) -> Arc<dyn Fn() + Send + Sync> {
        let sh = Arc::downgrade(&self.shared);
        Arc::new(move || {
            if let Some(sh) = sh.upgrade() {
                touch(&sh, id);
            }
        })
    }

    pub fn unregister(&self, id: u64) {
        lock(&self.shared.state).entries.remove(&id);
        lock(&self.shared.usages).remove(&id);
        lock(&self.shared.decisions).retain(|d| d.id != id);
        self.shared.cv.notify_all();
    }

    pub fn set_limits(&self, id: u64, limits: ResourceLimits) {
        if let Some(e) = lock(&self.shared.state).entries.get_mut(&id) {
            e.limits = limits;
        }
        self.shared.cv.notify_all();
    }

    /// Arm (`Some(clock time)`) or disarm the idle-shutdown deadline of a server.
    pub fn set_idle_deadline(&self, id: u64, deadline: Option<Duration>) {
        if let Some(e) = lock(&self.shared.state).entries.get_mut(&id) {
            e.idle_deadline = deadline;
            e.idle_fired = false;
        }
        self.shared.cv.notify_all();
    }

    pub fn usage(&self, id: u64) -> Option<ResourceUsage> {
        lock(&self.shared.usages).get(&id).copied()
    }

    /// Decisions made since the last call.
    pub fn drain(&self) -> Vec<Decision> {
        std::mem::take(&mut *lock(&self.shared.decisions))
    }

    pub fn stats(&self) -> SamplerStats {
        let running = lock(&self.thread).as_ref().is_some_and(|h| !h.is_finished());
        SamplerStats {
            samples: self.shared.samples.load(Ordering::Relaxed),
            wakes: self.shared.wakes.load(Ordering::Relaxed),
            passes: self.shared.passes.load(Ordering::Relaxed),
            registered: lock(&self.shared.state).entries.len(),
            thread_running: running,
        }
    }

    fn ensure_thread(&self) {
        let mut t = lock(&self.thread);
        if t.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        let shared = self.shared.clone();
        let wake_shared = self.shared.clone();
        // let a simulated clock wake us when it moves (lock first: no lost wakeup)
        shared.clock.attach(Arc::new(move || {
            let _g = lock(&wake_shared.state);
            wake_shared.cv.notify_all();
        }));
        *t = std::thread::Builder::new().name("lsp-supervisor".into()).spawn(move || run(shared)).ok();
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        {
            let mut st = lock(&self.shared.state);
            st.shutdown = true;
            self.shared.cv.notify_all();
        }
        if let Some(h) = lock(&self.thread).take() {
            let _ = h.join();
        }
    }
}

fn touch(sh: &Shared, id: u64) {
    let mut st = lock(&sh.state);
    if let Some(e) = st.entries.get_mut(&id)
        && e.parked
    {
        e.parked = false;
        e.quiet = 0;
        e.interval = sh.cfg.min_interval;
        e.next_due = sh.clock.now() + sh.cfg.min_interval;
        sh.cv.notify_all();
    }
}

fn run(sh: Arc<Shared>) {
    let mut st = lock(&sh.state);
    loop {
        if st.shutdown {
            break;
        }
        let now = sh.clock.now();
        sh.passes.fetch_add(1, Ordering::Relaxed);
        let mut made = Vec::new();
        let mut due: Vec<(u64, ProbeFn, ProbeRequest)> = Vec::new();
        for (&id, e) in st.entries.iter_mut() {
            if !e.parked && e.next_due <= now {
                due.push((id, e.probe.clone(), ProbeRequest { pss_if_server_rss_at_least: pss_threshold(&e.limits) }));
            }
            if let Some(d) = e.idle_deadline
                && d <= now
                && !e.idle_fired
            {
                e.idle_fired = true;
                made.push(Decision { id, kind: DecisionKind::Idle });
            }
        }
        if !due.is_empty() {
            // probe without the lock: UI-thread calls must never wait for /proc reads
            drop(st);
            let results: Vec<(u64, ProbeResult, Duration)> = due
                .into_iter()
                .map(|(id, probe, req)| {
                    sh.samples.fetch_add(1, Ordering::Relaxed);
                    let t = Instant::now();
                    let r = probe(req);
                    (id, r, t.elapsed())
                })
                .collect();
            st = lock(&sh.state);
            if st.shutdown {
                break;
            }
            for (id, result, cost) in results {
                if let Some(e) = st.entries.get_mut(&id) {
                    apply_sample(&sh, id, e, now, result, cost, &mut made);
                } // else: unregistered while it was being measured
            }
        }
        if !made.is_empty() {
            lock(&sh.decisions).extend(made);
            sh.wakes.fetch_add(1, Ordering::Relaxed);
            drop(st); // the waker may call back into the manager
            (sh.waker)();
            st = lock(&sh.state);
            if st.shutdown {
                break;
            }
        }
        sh.clock.ack(now);
        if sh.clock.is_simulated() && sh.clock.now() != now {
            continue; // simulated time moved while we worked
        }
        let next = st
            .entries
            .values()
            .flat_map(|e| [Some(e.next_due).filter(|_| !e.parked), e.idle_deadline.filter(|_| !e.idle_fired)])
            .flatten()
            .min();
        st = match next {
            None => sh.cv.wait(st).unwrap_or_else(|e| e.into_inner()),
            Some(t) => match sh.clock.real_timeout(t.saturating_sub(sh.clock.now())) {
                Some(d) => sh.cv.wait_timeout(st, d).unwrap_or_else(|e| e.into_inner()).0,
                None => sh.cv.wait(st).unwrap_or_else(|e| e.into_inner()),
            },
        };
    }
    drop(st);
    sh.clock.ack(Duration::MAX);
}

fn apply_sample(
    sh: &Shared,
    id: u64,
    e: &mut Entry,
    now: Duration,
    result: ProbeResult,
    cost: Duration,
    made: &mut Vec<Decision>,
) {
    let cfg = sh.cfg;
    let Some((mut usage, activity)) = result else {
        e.interval = (e.interval * 2).min(cfg.max_interval);
        e.next_due = now + e.interval;
        return;
    };
    usage.sampled_at = now;
    let pct = e.policy.cpu_percent(now, usage.cpu_time_ms);
    let total = usage.limit_bytes();
    let grew = total > e.last_rss + e.last_rss / 4 && total - e.last_rss >= 32 << 20;
    let near_limit = e.limits.soft_rss.is_some_and(|s| total as f64 >= s as f64 * PSS_START_FRACTION);
    let busy = e.last_messages != Some(activity.messages)
        || pct.is_none_or(|p| p >= 2)
        || grew
        || near_limit
        || activity.outstanding_requests > 0
        || activity.active_progress > 0;
    e.last_messages = Some(activity.messages);
    e.last_rss = total;
    e.quiet = if busy { 0 } else { e.quiet + 1 };
    // Never parked while the server has child processes (build tools such as cargo / rustc
    // may be working without any message to the client).
    e.parked = e.quiet >= PARK_AFTER && usage.processes <= 1 && usage.tools_bytes == 0;
    e.interval = if busy { cfg.min_interval } else { (e.interval * 2).min(cfg.max_interval) };
    // duty-cycle cap: a probe that took `cost` (PSS of a multi-GiB tree: ~5 ms per GiB
    // resident) is repeated no more often than 1% of a core allows
    e.interval = e.interval.max((cost * DUTY_CYCLE_DIVISOR).min(cfg.max_interval));
    e.next_due = now + e.interval;
    lock(&sh.usages).insert(id, usage);
    for f in e.policy.evaluate(&e.limits, &usage, &activity) {
        made.push(Decision {
            id,
            kind: match f {
                Finding::SoftCrossed => DecisionKind::Soft(usage),
                Finding::HardCrossed => DecisionKind::Hard(usage),
                Finding::SoftRearmed => DecisionKind::SoftRearmed,
                Finding::CpuRecovered => DecisionKind::CpuRecovered,
                Finding::CpuRunaway { percent } => DecisionKind::CpuRunaway { usage, percent },
            },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn probe(mib: u64, cpu: Arc<AtomicU64>, msgs: Arc<AtomicU64>) -> Probe {
        Arc::new(move || {
            Some((
                ResourceUsage { rss_bytes: mib << 20, cpu_time_ms: cpu.load(Ordering::Relaxed), processes: 1, ..Default::default() },
                Activity { messages: msgs.load(Ordering::Relaxed), ..Default::default() },
            ))
        })
    }

    fn counting_waker() -> (Waker, Arc<AtomicUsize>) {
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        (Arc::new(move || {
            n2.fetch_add(1, Ordering::SeqCst);
        }), n)
    }

    #[test]
    fn no_servers_means_no_thread_and_no_samples() {
        let clock = ManualClock::new();
        let (w, wakes) = counting_waker();
        let s = Supervisor::new(clock.clone(), w, SamplerConfig::default());
        clock.advance(Duration::from_secs(3600));
        assert_eq!(s.stats(), SamplerStats::default());
        assert_eq!(wakes.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn quiet_server_backs_off_and_never_wakes_the_ui() {
        let clock = ManualClock::new();
        let (w, wakes) = counting_waker();
        let s = Supervisor::new(clock.clone(), w, SamplerConfig::default());
        let id = s.register(probe(50, Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0))), ResourceLimits::disabled());
        for _ in 0..3600 {
            clock.advance(Duration::from_secs(1));
        }
        let st = s.stats();
        // 1 first sample + PARK_AFTER quiet ones, then parked: nothing for the rest of the hour
        assert!(st.samples <= 1 + PARK_AFTER as u64, "{st:?}");
        assert!(st.samples >= PARK_AFTER as u64, "{st:?}");
        assert_eq!(st.wakes, 0);
        assert_eq!(wakes.load(Ordering::SeqCst), 0);
        assert!(s.usage(id).is_some());
        assert!(s.drain().is_empty());
        // parked: a day costs nothing
        let before = s.stats().samples;
        clock.advance(Duration::from_secs(86_400));
        assert_eq!(s.stats().samples, before);
        // activity (a message) unparks it: sampled again on the short interval
        s.touch(id);
        clock.advance(Duration::from_secs(1));
        assert_eq!(s.stats().samples, before + 1);
    }

    #[test]
    fn activity_brings_the_interval_back_down() {
        let clock = ManualClock::new();
        let (w, _) = counting_waker();
        let s = Supervisor::new(clock.clone(), w, SamplerConfig::default());
        let msgs = Arc::new(AtomicU64::new(0));
        s.register(probe(50, Arc::new(AtomicU64::new(0)), msgs.clone()), ResourceLimits::disabled());
        for _ in 0..600 {
            clock.advance(Duration::from_secs(1));
        }
        let quiet = s.stats().samples;
        // busy for 60 s: a sample per second (every message touches the supervisor, as the
        // client's activity hook does)
        for _ in 0..70 {
            msgs.fetch_add(1, Ordering::Relaxed);
            s.touch(1);
            clock.advance(Duration::from_secs(1));
        }
        let busy = s.stats().samples - quiet;
        assert!(busy >= 55, "{busy}");
    }

    #[test]
    fn crossings_wake_once_each_and_idle_deadline_fires() {
        let clock = ManualClock::new();
        let (w, wakes) = counting_waker();
        let s = Supervisor::new(clock.clone(), w, SamplerConfig::default());
        let limits = ResourceLimits::disabled().with_hard_rss(Some(100 << 20)); // soft 75
        let id = s.register(probe(90, Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0))), limits);
        clock.advance(Duration::from_secs(1));
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        let d = s.drain();
        assert!(matches!(d.as_slice(), [Decision { kind: DecisionKind::Soft(_), .. }]));
        for _ in 0..200 {
            clock.advance(Duration::from_secs(1));
        }
        assert_eq!(wakes.load(Ordering::SeqCst), 1, "no repeat wakes while it stays above");
        s.set_idle_deadline(id, Some(clock.now() + Duration::from_secs(300)));
        clock.advance(Duration::from_secs(299));
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        clock.advance(Duration::from_secs(1));
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
        assert_eq!(s.drain(), vec![Decision { id, kind: DecisionKind::Idle }]);
    }

    #[test]
    fn drop_joins_the_thread() {
        let clock = ManualClock::new();
        let (w, _) = counting_waker();
        let s = Supervisor::new(clock, w, SamplerConfig::default());
        s.register(probe(1, Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0))), ResourceLimits::disabled());
        assert!(s.stats().thread_running);
        drop(s);
    }

    /// A probe that blocks until released, to prove nothing else waits behind it.
    struct SlowProbe {
        entered: crossbeam_channel::Receiver<()>,
        release: crossbeam_channel::Sender<()>,
        probe: ProbeFn,
    }

    fn slow_probe() -> SlowProbe {
        let (entered_tx, entered) = crossbeam_channel::unbounded();
        let (release, release_rx) = crossbeam_channel::unbounded::<()>();
        let probe: ProbeFn = Arc::new(move |_| {
            let _ = entered_tx.send(());
            // bounded so a failure cannot hang the suite
            let _ = release_rx.recv_timeout(Duration::from_secs(20));
            Some((ResourceUsage { rss_bytes: 1 << 20, processes: 1, ..Default::default() }, Activity::default()))
        });
        SlowProbe { entered, release, probe }
    }

    fn real_sampler() -> SamplerConfig {
        SamplerConfig { min_interval: Duration::from_millis(1), max_interval: Duration::from_millis(5) }
    }

    #[test]
    fn ui_thread_calls_never_wait_for_a_probe() {
        let (w, _) = counting_waker();
        let s = Arc::new(Supervisor::new(Arc::new(SystemClock::new()), w, real_sampler()));
        let slow = slow_probe();
        let id = s.register_with(slow.probe.clone(), ResourceLimits::disabled());
        // the sampler is now inside the probe (and stays there until released)
        slow.entered.recv_timeout(Duration::from_secs(10)).expect("probe entered");
        let (done_tx, done_rx) = crossbeam_channel::unbounded();
        let s2 = s.clone();
        std::thread::spawn(move || {
            let t = Instant::now();
            let other = s2.register(probe(1, Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0))), ResourceLimits::disabled());
            s2.set_limits(other, ResourceLimits::disabled().with_hard_rss(Some(1 << 30)));
            s2.set_idle_deadline(other, Some(Duration::from_secs(1000)));
            let _ = s2.usage(id);
            let _ = s2.stats();
            let _ = s2.drain();
            s2.unregister(other);
            let _ = done_tx.send(t.elapsed());
        });
        // completes while the probe is still blocked: a lock held across it would
        // deadlock here until the probe's own 20 s timeout
        let took = done_rx.recv_timeout(Duration::from_secs(5)).expect("UI-thread calls waited for the probe");
        assert!(took < Duration::from_secs(2), "{took:?}");
        let _ = slow.release.send(());
    }

    #[test]
    fn a_server_unregistered_during_its_probe_is_dropped_cleanly() {
        let (w, wakes) = counting_waker();
        let s = Supervisor::new(Arc::new(SystemClock::new()), w, real_sampler());
        let slow = slow_probe();
        let limits = ResourceLimits::disabled().with_hard_rss(Some(1 << 10)).with_hard_confirmation(1, Duration::ZERO);
        let id = s.register_with(slow.probe.clone(), limits); // 1 MiB reading is over a 1 KiB limit
        slow.entered.recv_timeout(Duration::from_secs(10)).expect("probe entered");
        s.unregister(id);
        let _ = slow.release.send(());
        // the sampler applies nothing for it: no usage, no decision, no wake
        let other = s.register(probe(1, Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0))), ResourceLimits::disabled());
        let deadline = Instant::now() + Duration::from_secs(10);
        while s.usage(other).is_none() {
            assert!(Instant::now() < deadline, "sampler stuck");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(s.usage(id).is_none());
        assert!(s.drain().is_empty());
        assert_eq!(wakes.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn pss_is_requested_only_near_the_lowest_limit() {
        let seen = Arc::new(Mutex::new(Vec::<ProbeRequest>::new()));
        let s2 = seen.clone();
        let clock = ManualClock::new();
        let (w, _) = counting_waker();
        let s = Supervisor::new(clock.clone(), w, SamplerConfig::default());
        let p: ProbeFn = Arc::new(move |r| {
            s2.lock().unwrap().push(r);
            Some((ResourceUsage::default(), Activity::default()))
        });
        s.register_with(p.clone(), ResourceLimits::disabled().with_hard_rss(Some(2000 << 20)).with_soft_rss(Some(1000 << 20)));
        s.register_with(p.clone(), ResourceLimits::disabled());
        clock.advance(Duration::from_secs(1));
        let v = seen.lock().unwrap().clone();
        assert!(v.contains(&ProbeRequest { pss_if_server_rss_at_least: Some(800 << 20) }), "80% of the lowest limit: {v:?}");
        assert!(v.contains(&ProbeRequest { pss_if_server_rss_at_least: None }), "{v:?}");
    }
}
