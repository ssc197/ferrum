//! Resource measurement and limit policy for supervised language servers.
//!
//! The pure parts live here (usage numbers, limits, the soft/hard/CPU state machine); the
//! shared sampler thread that feeds them is in [`crate::supervisor`] and the actions taken
//! (graceful stop, kill of the whole tree, restart) in [`crate::manager`].
//!
//! # Kernel-enforced caps (defence in depth)
//!
//! * **Windows**: with [`ResourceLimits::os_cap`] the server's Job Object gets
//!   `JOB_OBJECT_LIMIT_JOB_MEMORY` at [`OS_CAP_FACTOR`] times the hard cap. The job limit
//!   counts *committed* memory, which is normally well above the resident set, so it is a
//!   backstop that stops a runaway even when the editor is busy, not the primary policy.
//! * **Linux**: deliberately no `RLIMIT_AS` (address-space limits break runtimes that
//!   reserve huge virtual ranges: node, the JVM, Go). Feasibility of a cgroup v2 scope
//!   (`memory.high` for throttling, `memory.max` for an OOM kill of the group): it needs a
//!   delegated cgroup, i.e. a directory the editor may create sub-groups in with the
//!   `memory` controller enabled in its `cgroup.subtree_control`. Under systemd that is
//!   `systemd-run --user --scope -p MemoryHigh=.. -p MemoryMax=.. <server>` (works when the
//!   user manager has the memory controller delegated, the default on current distros),
//!   or `Delegate=yes` on the editor's own unit. On the development machine (WSL2,
//!   cgroup v2 mounted read-only at `/sys/fs/cgroup`, session in `/init.scope`, no user
//!   systemd delegation) it is not available, so nothing is implemented; a later change
//!   could probe `/proc/self/cgroup` + writability and fall back to polling, which stays
//!   the primary mechanism either way.

use std::time::Duration;

pub use ferrum_platform::process::MemMetric as MemoryMetric;

/// A server's resource use at one instant, summed over its whole process tree.
///
/// Two groups: the *server* (the root process and its long-lived helpers: `tsserver`,
/// `rust-analyzer-proc-macro-srv`, ...) and the *tools* it launches (`cargo`, `rustc`,
/// `clang`, ... see [`ferrum_platform::process::DEFAULT_TOOL_NAMES`]). The limits apply to
/// the server group only ([`ResourceUsage::limit_bytes`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResourceUsage {
    /// Resident set of the server process itself.
    pub rss_bytes: u64,
    /// Resident set of all its descendants, helpers and tools (cargo, rustc, ...).
    pub children_rss_bytes: u64,
    /// Cumulative CPU time of the whole tree, milliseconds.
    pub cpu_time_ms: u64,
    /// Threads of the whole tree (0 where the platform does not report it).
    pub threads: u32,
    /// Processes in the tree, the server included.
    pub processes: u32,
    /// Supervisor clock time of the sample (time since the manager started).
    pub sampled_at: Duration,
    /// The server group's memory: PSS when [`ResourceUsage::pss_bytes`] is set, else its RSS
    /// (see [`ResourceUsage::metric`]). 0 together with `tools_bytes == 0` means the usage
    /// was not classified (built by hand): [`ResourceUsage::limit_bytes`] then falls back to
    /// the whole tree's RSS.
    pub server_bytes: u64,
    /// RSS of the build tools the server launched (informational, never limited).
    pub tools_bytes: u64,
    /// PSS of the server group, read only when its RSS was near a threshold (Linux).
    pub pss_bytes: Option<u64>,
    /// Which figure `server_bytes` is.
    pub metric: MemoryMetric,
}

impl ResourceUsage {
    /// Server plus all descendants, RSS: shared pages count once per process and compile
    /// jobs are included, so this is an upper bound that the policy does NOT use. Kept for
    /// display of the whole tree.
    pub fn total_rss_bytes(&self) -> u64 {
        self.rss_bytes.saturating_add(self.children_rss_bytes)
    }

    /// What the limits compare against: the server group's PSS (RSS where PSS is not
    /// available), without build tools.
    pub fn limit_bytes(&self) -> u64 {
        if self.server_bytes == 0 && self.tools_bytes == 0 { self.total_rss_bytes() } else { self.server_bytes }
    }
}

/// What the supervisor saw a server do besides use memory.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Activity {
    /// Messages sent plus received so far (monotonic).
    pub messages: u64,
    /// Requests sent and not yet answered.
    pub outstanding_requests: usize,
    /// `$/progress` work currently reported by the server.
    pub active_progress: usize,
}

/// Sustained CPU use with nothing to show for it (no request outstanding, no progress
/// reported). Reported as a warning only; the server is never killed for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuRunaway {
    /// Percent of one core (so 200 means two cores busy).
    pub percent: u32,
    pub for_duration: Duration,
}

/// Per-server limits and supervision policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceLimits {
    /// [`ResourceUsage::limit_bytes`] (server PSS, tools excluded) at which a warning is
    /// emitted (once per crossing, with hysteresis).
    pub soft_rss: Option<u64>,
    /// [`ResourceUsage::limit_bytes`] at which the server is stopped (graceful, then
    /// killed) and restarted. `None` (the default) never kills.
    pub hard_rss: Option<u64>,
    /// Memory-triggered restarts allowed within `memory_restart_window` before the server
    /// is left stopped until [`LspManager::restart`](crate::LspManager::restart). Applies
    /// only to an explicit user limit ([`ResourceLimits::hard_explicit`]).
    pub max_restarts_for_memory: u32,
    pub memory_restart_window: Duration,
    pub cpu_runaway: Option<CpuRunaway>,
    /// Shut the server down when no document has been open for this long; it starts
    /// again on the next open. `None` keeps it alive.
    pub idle_shutdown: Option<Duration>,
    /// Windows only: also set a Job Object memory limit (see the module docs).
    pub os_cap: bool,
    /// The hard limit must be exceeded on this many consecutive samples ...
    pub hard_samples: u32,
    /// ... spanning at least this much supervisor-clock time, before anything is killed.
    pub hard_span: Duration,
    /// The hard limit was set by the user ([`ResourceLimits::with_hard_rss`]). Only then
    /// can repeated kills leave the server stopped.
    pub hard_explicit: bool,
}

/// Consecutive samples over the hard limit required by default.
pub const HARD_SAMPLES: u32 = 3;
/// Time the over-limit samples must span by default.
pub const HARD_SPAN: Duration = Duration::from_secs(10);

/// Job Object limit relative to the hard cap (committed memory exceeds resident memory).
pub const OS_CAP_FACTOR: u64 = 2;

/// The warning re-arms once usage falls below this fraction of the soft limit.
pub const SOFT_REARM_FRACTION: f64 = 0.9;

const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;

impl ResourceLimits {
    /// Every field as JSON (bytes and milliseconds): the form a remote host's manager
    /// receives them in (`ferrum-remote-proto` `LspSetLimits`).
    pub fn to_json(&self) -> serde_json::Value {
        let ms = |d: Duration| d.as_millis() as u64;
        serde_json::json!({
            "soft": self.soft_rss,
            "hard": self.hard_rss,
            "maxRestarts": self.max_restarts_for_memory,
            "restartWindowMs": ms(self.memory_restart_window),
            "cpu": self.cpu_runaway.map(|c| serde_json::json!({"percent": c.percent, "forMs": ms(c.for_duration)})),
            "idleMs": self.idle_shutdown.map(ms),
            "osCap": self.os_cap,
            "hardSamples": self.hard_samples,
            "hardSpanMs": ms(self.hard_span),
            "hardExplicit": self.hard_explicit,
        })
    }

    /// Inverse of [`ResourceLimits::to_json`] (`None` for anything that is not an object;
    /// missing fields take the [`Default`] values).
    pub fn from_json(v: &serde_json::Value) -> Option<Self> {
        let o = v.as_object()?;
        let d = Self::default();
        let u = |k: &str| o.get(k).and_then(serde_json::Value::as_u64);
        let dur = |k: &str| u(k).map(Duration::from_millis);
        let b = |k: &str, def: bool| o.get(k).and_then(serde_json::Value::as_bool).unwrap_or(def);
        Some(Self {
            soft_rss: if o.contains_key("soft") { u("soft") } else { d.soft_rss },
            hard_rss: if o.contains_key("hard") { u("hard") } else { d.hard_rss },
            max_restarts_for_memory: u("maxRestarts").map_or(d.max_restarts_for_memory, |x| x.min(u32::MAX as u64) as u32),
            memory_restart_window: dur("restartWindowMs").unwrap_or(d.memory_restart_window),
            cpu_runaway: match o.get("cpu") {
                Some(c) if c.is_object() => Some(CpuRunaway {
                    percent: c.get("percent").and_then(serde_json::Value::as_u64).unwrap_or(90).min(100_000) as u32,
                    for_duration: Duration::from_millis(c.get("forMs").and_then(serde_json::Value::as_u64).unwrap_or(120_000)),
                }),
                Some(_) => None,
                None => d.cpu_runaway,
            },
            idle_shutdown: if o.contains_key("idleMs") { dur("idleMs") } else { d.idle_shutdown },
            os_cap: b("osCap", d.os_cap),
            hard_samples: u("hardSamples").map_or(d.hard_samples, |x| x.clamp(1, 1000) as u32),
            hard_span: dur("hardSpanMs").unwrap_or(d.hard_span),
            hard_explicit: b("hardExplicit", d.hard_explicit),
        })
    }

    /// No limit, no idle shutdown: pure measurement.
    pub fn disabled() -> Self {
        Self {
            soft_rss: None,
            hard_rss: None,
            max_restarts_for_memory: 3,
            memory_restart_window: Duration::from_secs(600),
            cpu_runaway: None,
            idle_shutdown: None,
            os_cap: false,
            hard_samples: HARD_SAMPLES,
            hard_span: HARD_SPAN,
            hard_explicit: false,
        }
    }

    /// Defaults for a machine with `physical` bytes of RAM: WARN ONLY, nothing is ever
    /// killed for memory unless the user sets a limit. The warning level is `max(50% of
    /// RAM, 4 GiB)` of the server's PSS, capped at 75% of RAM (matters below ~5 GiB) and
    /// never below 512 MiB: 8 GiB machine 4 GiB, 16 GiB 8 GiB, 32 GiB 16 GiB, 64 GiB 32 GiB.
    /// A server that alone holds half the machine is worth telling the user about; a
    /// large rust-analyzer workspace (several GiB) is normal and must not be. Unknown RAM
    /// counts as 16 GiB.
    pub fn defaults_for(physical: Option<u64>) -> Self {
        let ram = physical.unwrap_or(16 * GIB);
        let soft = (ram / 2).max(4 * GIB).min(ram / 4 * 3).max(512 * MIB);
        Self::disabled()
            .with_soft_rss(Some(soft))
            .with_cpu_runaway(Some(CpuRunaway { percent: 90, for_duration: Duration::from_secs(120) }))
            .with_idle_shutdown(Some(Duration::from_secs(300)))
    }

    /// Set an explicit hard cap and derive the soft cap as 75% of it (`None` disables
    /// both). A `Some` cap enables the kill path (with the consecutive-sample rule, see
    /// [`ResourceLimits::with_hard_confirmation`]) and the "stays stopped after N kills"
    /// rule.
    pub fn with_hard_rss(mut self, hard: Option<u64>) -> Self {
        self.hard_rss = hard;
        self.soft_rss = hard.map(|h| h / 4 * 3);
        self.hard_explicit = hard.is_some();
        self
    }
    /// Require `samples` consecutive samples over the hard cap, spanning at least `span`
    /// of supervisor time, before the server is killed (`1, ZERO` = immediately).
    pub fn with_hard_confirmation(mut self, samples: u32, span: Duration) -> Self {
        self.hard_samples = samples.max(1);
        self.hard_span = span;
        self
    }
    pub fn with_soft_rss(mut self, soft: Option<u64>) -> Self {
        self.soft_rss = soft;
        self
    }
    pub fn with_cpu_runaway(mut self, c: Option<CpuRunaway>) -> Self {
        self.cpu_runaway = c;
        self
    }
    pub fn with_idle_shutdown(mut self, d: Option<Duration>) -> Self {
        self.idle_shutdown = d;
        self
    }
    pub fn with_max_restarts_for_memory(mut self, n: u32, window: Duration) -> Self {
        self.max_restarts_for_memory = n;
        self.memory_restart_window = window;
        self
    }
    pub fn with_os_cap(mut self, on: bool) -> Self {
        self.os_cap = on;
        self
    }
}

impl Default for ResourceLimits {
    /// [`ResourceLimits::defaults_for`] this machine (physical RAM or cgroup limit).
    fn default() -> Self {
        static RAM: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        Self::defaults_for(*RAM.get_or_init(ferrum_platform::process::total_physical_memory))
    }
}

/// What the policy found in one sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Finding {
    SoftCrossed,
    /// Usage fell back below the re-arm level after a [`Finding::SoftCrossed`].
    SoftRearmed,
    HardCrossed,
    CpuRunaway { percent: u32 },
    /// A reported runaway ended (CPU fell below the threshold, or work is pending again).
    CpuRecovered,
}

/// Per-server policy state: hysteresis latches and the CPU runaway episode.
#[derive(Debug, Clone)]
pub(crate) struct PolicyState {
    soft_armed: bool,
    hard_fired: bool,
    /// Start time and length of the current run of samples over the hard cap.
    hard_run: Option<(Duration, u32)>,
    prev: Option<(Duration, u64)>,
    runaway_since: Option<Duration>,
    runaway_warned: bool,
}

impl PolicyState {
    pub fn new() -> Self {
        Self { soft_armed: true, hard_fired: false, hard_run: None, prev: None, runaway_since: None, runaway_warned: false }
    }

    /// CPU percent of one core since the previous sample, if there was one.
    pub fn cpu_percent(&self, now: Duration, cpu_ms: u64) -> Option<u32> {
        let (t, c) = self.prev?;
        let dt = now.checked_sub(t)?.as_millis() as u64;
        if dt == 0 {
            return None;
        }
        Some((cpu_ms.saturating_sub(c) * 100 / dt) as u32)
    }

    pub fn evaluate(&mut self, limits: &ResourceLimits, u: &ResourceUsage, a: &Activity) -> Vec<Finding> {
        let mut out = Vec::new();
        let total = u.limit_bytes();
        match limits.soft_rss {
            Some(soft) => {
                if self.soft_armed && total >= soft {
                    self.soft_armed = false;
                    out.push(Finding::SoftCrossed);
                } else if !self.soft_armed && (total as f64) < soft as f64 * SOFT_REARM_FRACTION {
                    self.soft_armed = true;
                    out.push(Finding::SoftRearmed);
                }
            }
            None => self.soft_armed = true,
        }
        match limits.hard_rss {
            Some(hard) if total >= hard => {
                let (first, n) = self.hard_run.unwrap_or((u.sampled_at, 0));
                let n = n + 1;
                self.hard_run = Some((first, n));
                if !self.hard_fired && n >= limits.hard_samples.max(1) && u.sampled_at.saturating_sub(first) >= limits.hard_span {
                    self.hard_fired = true;
                    out.push(Finding::HardCrossed);
                }
            }
            _ => self.hard_run = None, // a single spike never accumulates
        }
        let pct = self.cpu_percent(u.sampled_at, u.cpu_time_ms);
        match (limits.cpu_runaway, pct) {
            (Some(c), Some(p)) if p >= c.percent && a.outstanding_requests == 0 && a.active_progress == 0 => {
                let since = *self.runaway_since.get_or_insert(u.sampled_at);
                if !self.runaway_warned && u.sampled_at.saturating_sub(since) >= c.for_duration {
                    self.runaway_warned = true;
                    out.push(Finding::CpuRunaway { percent: p });
                }
            }
            (None, _) | (Some(_), Some(_)) => {
                if self.runaway_warned {
                    out.push(Finding::CpuRecovered);
                }
                self.runaway_since = None;
                self.runaway_warned = false;
            }
            (Some(_), None) => {}
        }
        self.prev = Some((u.sampled_at, u.cpu_time_ms));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(t: u64, rss_mib: u64, cpu_ms: u64) -> ResourceUsage {
        ResourceUsage { rss_bytes: rss_mib * MIB, cpu_time_ms: cpu_ms, sampled_at: Duration::from_secs(t), ..Default::default() }
    }

    #[test]
    fn defaults_warn_only_and_follow_ram() {
        for (ram, soft) in [(8, 4), (16, 8), (32, 16), (64, 32)] {
            let l = ResourceLimits::defaults_for(Some(ram * GIB));
            assert_eq!((l.hard_rss, l.soft_rss), (None, Some(soft * GIB)), "{ram} GiB");
            assert!(!l.hard_explicit);
        }
        // small machines: capped at 75% of RAM, never below 512 MiB
        assert_eq!(ResourceLimits::defaults_for(Some(4 * GIB)).soft_rss, Some(3 * GIB));
        assert_eq!(ResourceLimits::defaults_for(Some(GIB / 2)).soft_rss, Some(512 * MIB));
        assert_eq!(ResourceLimits::disabled().hard_rss, None);
        // an explicit limit turns the kill path on
        let l = ResourceLimits::defaults_for(Some(16 * GIB)).with_hard_rss(Some(GIB));
        assert_eq!((l.hard_rss, l.soft_rss, l.hard_explicit), (Some(GIB), Some(GIB / 4 * 3), true));
        assert_eq!((l.hard_samples, l.hard_span), (3, Duration::from_secs(10)));
    }

    #[test]
    fn soft_warning_has_hysteresis() {
        let lim = ResourceLimits::disabled().with_hard_rss(Some(1000 * MIB)); // soft 750
        let a = Activity::default();
        let mut p = PolicyState::new();
        assert!(p.evaluate(&lim, &usage(0, 700, 0), &a).is_empty());
        assert_eq!(p.evaluate(&lim, &usage(1, 760, 0), &a), [Finding::SoftCrossed]);
        // flapping around the limit does not warn again
        assert!(p.evaluate(&lim, &usage(2, 740, 0), &a).is_empty());
        assert!(p.evaluate(&lim, &usage(3, 780, 0), &a).is_empty());
        assert!(p.evaluate(&lim, &usage(4, 690, 0), &a).is_empty()); // not below 90% (675) yet
        assert!(p.evaluate(&lim, &usage(5, 770, 0), &a).is_empty());
        // well below: re-armed, so the next crossing warns again
        assert_eq!(p.evaluate(&lim, &usage(6, 500, 0), &a), [Finding::SoftRearmed]);
        assert_eq!(p.evaluate(&lim, &usage(7, 800, 0), &a), [Finding::SoftCrossed]);
    }

    #[test]
    fn hard_fires_once_with_soft() {
        let lim = ResourceLimits::disabled().with_hard_rss(Some(100 * MIB)).with_hard_confirmation(1, Duration::ZERO);
        let mut p = PolicyState::new();
        let f = p.evaluate(&lim, &usage(0, 150, 0), &Activity::default());
        assert_eq!(f, [Finding::SoftCrossed, Finding::HardCrossed]);
        assert!(p.evaluate(&lim, &usage(1, 150, 0), &Activity::default()).is_empty());
    }

    #[test]
    fn a_spike_never_kills_and_a_sustained_excess_does() {
        let lim = ResourceLimits::disabled().with_hard_rss(Some(100 * MIB)); // 3 samples, 10 s
        let a = Activity::default();
        let mut p = PolicyState::new();
        let hard = |f: &[Finding]| f.contains(&Finding::HardCrossed);
        // two samples over, one under: the run restarts
        assert!(!hard(&p.evaluate(&lim, &usage(0, 150, 0), &a)));
        assert!(!hard(&p.evaluate(&lim, &usage(5, 150, 0), &a)));
        assert!(!hard(&p.evaluate(&lim, &usage(6, 50, 0), &a)));
        // three samples over but spanning only 4 s: no
        assert!(!hard(&p.evaluate(&lim, &usage(10, 150, 0), &a)));
        assert!(!hard(&p.evaluate(&lim, &usage(12, 150, 0), &a)));
        assert!(!hard(&p.evaluate(&lim, &usage(14, 150, 0), &a)));
        // the third sample at 10 s after the first of the run: yes, once
        assert!(hard(&p.evaluate(&lim, &usage(20, 150, 0), &a)));
        assert!(!hard(&p.evaluate(&lim, &usage(21, 150, 0), &a)));
        // few samples over a long time are not enough either
        let mut p = PolicyState::new();
        assert!(!hard(&p.evaluate(&lim, &usage(0, 150, 0), &a)));
        assert!(!hard(&p.evaluate(&lim, &usage(60, 150, 0), &a)));
        assert!(hard(&p.evaluate(&lim, &usage(120, 150, 0), &a)));
    }

    #[test]
    fn limits_apply_to_the_server_group_and_prefer_pss() {
        let lim = ResourceLimits::disabled().with_hard_rss(Some(100 * MIB)).with_hard_confirmation(1, Duration::ZERO);
        let a = Activity::default();
        // 50 MiB server, 900 MiB of rustc: nothing happens
        let u = ResourceUsage {
            rss_bytes: 50 * MIB,
            children_rss_bytes: 900 * MIB,
            server_bytes: 50 * MIB,
            tools_bytes: 900 * MIB,
            processes: 3,
            ..Default::default()
        };
        assert_eq!(u.total_rss_bytes(), 950 * MIB);
        assert!(PolicyState::new().evaluate(&lim, &u, &a).is_empty());
        // RSS 300 MiB but PSS 60 MiB (shared pages): below the limit
        let u = ResourceUsage { rss_bytes: 300 * MIB, server_bytes: 60 * MIB, pss_bytes: Some(60 * MIB), metric: MemoryMetric::Pss, ..Default::default() };
        assert!(PolicyState::new().evaluate(&lim, &u, &a).is_empty());
        let u = ResourceUsage { server_bytes: 120 * MIB, pss_bytes: Some(120 * MIB), metric: MemoryMetric::Pss, ..u };
        assert!(PolicyState::new().evaluate(&lim, &u, &a).contains(&Finding::HardCrossed));
    }

    #[test]
    fn runaway_needs_sustained_cpu_without_work() {
        let lim = ResourceLimits::disabled()
            .with_cpu_runaway(Some(CpuRunaway { percent: 90, for_duration: Duration::from_secs(10) }));
        let idle = Activity::default();
        let mut p = PolicyState::new();
        let mut cpu = 0;
        let mut fired = vec![];
        for t in 0..=20u64 {
            cpu += 1000; // one full core
            if !p.evaluate(&lim, &usage(t, 10, cpu), &idle).is_empty() {
                fired.push(t);
            }
        }
        assert_eq!(fired, [11]); // first sample has no delta, then 10 s sustained, once
        // the episode ends when the CPU use drops: reported once
        assert_eq!(p.evaluate(&lim, &usage(21, 10, cpu), &idle), [Finding::CpuRecovered]);
        assert!(p.evaluate(&lim, &usage(22, 10, cpu), &idle).is_empty());
        // outstanding request or progress: not a runaway
        let busy = Activity { outstanding_requests: 1, ..Default::default() };
        let mut p = PolicyState::new();
        let mut cpu = 0;
        for t in 0..=30u64 {
            cpu += 1000;
            assert!(p.evaluate(&lim, &usage(t, 10, cpu), &busy).is_empty());
        }
    }
}
