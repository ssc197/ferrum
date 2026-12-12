//! Resource bounds of the transport and the pre-authentication
//! gate that enforces them at `accept`. Time is read from a [`Clock`] only when something
//! happens (a connection, a failure, a resume token presented): there is no timer.

use ferrum_remote_proto::LinkOptions;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Limits {
    /// Connections accepted and not yet admitted (handshaking or waiting for the host).
    pub max_unadmitted: usize,
    /// The same, per peer address.
    pub max_unadmitted_per_addr: usize,
    /// Socket read / write timeout until the guest's `JoinRequest` has arrived.
    pub handshake_timeout: Duration,
    /// Failed handshakes per address within [`Limits::failure_window`]; at this count the
    /// address is refused at accept for the rest of the window.
    pub max_failures_per_window: u32,
    pub failure_window: Duration,
    /// Join requests shown to the host at a time; more wait in their admit threads.
    pub max_shown: usize,
    /// Participants, the host included.
    pub max_participants: usize,
    /// How long after a participant left its resume token admits it without approval.
    pub resume_window: Duration,
    /// Rejections of one address after which its requests are dropped unseen.
    pub max_rejections_per_addr: u32,
    /// Channels a guest may open on its link.
    pub max_channels_per_guest: usize,
    /// Addresses remembered by the gate (failures, rejections); beyond it new addresses
    /// are refused at accept until an entry can be forgotten.
    pub max_tracked_addrs: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_unadmitted: 8,
            max_unadmitted_per_addr: 2,
            handshake_timeout: Duration::from_secs(5),
            max_failures_per_window: 5,
            failure_window: Duration::from_secs(60),
            max_shown: 4,
            max_participants: 8,
            resume_window: Duration::from_secs(10 * 60),
            max_rejections_per_addr: 3,
            max_channels_per_guest: 16,
            max_tracked_addrs: 4096,
        }
    }
}

impl Limits {
    /// The options a host starts a guest's `Link` with.
    pub fn link_options(&self) -> LinkOptions {
        LinkOptions { preamble_scan: 0, max_channels: self.max_channels_per_guest }
    }
}

/// Monotonic time since an arbitrary origin.
pub trait Clock: Send + Sync {
    fn now(&self) -> Duration;
}

/// The real clock.
pub struct SystemClock(Instant);

impl SystemClock {
    pub fn new() -> SystemClock {
        SystemClock(Instant::now())
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        SystemClock::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

/// A clock that moves only when told (tests).
#[derive(Default)]
pub struct ManualClock(AtomicU64);

impl ManualClock {
    pub fn advance(&self, d: Duration) {
        self.0.fetch_add(d.as_millis() as u64, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Duration {
        Duration::from_millis(self.0.load(Ordering::SeqCst))
    }
}

/// Counters for tests, logs and `dump-state`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub accepted: u64,
    pub refused_at_accept: u64,
    pub handshake_failures: u64,
    pub admitted: u64,
    /// Connections not yet admitted right now.
    pub unadmitted: usize,
    pub max_unadmitted_seen: usize,
    pub max_unadmitted_per_addr_seen: usize,
}

#[derive(Default)]
struct AddrState {
    unadmitted: usize,
    window_start: Duration,
    failures: u32,
    rejections: u32,
    withdrawals: u32,
}

/// Why a connection was refused at accept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    TooManyUnadmitted,
    TooManyFromAddr,
    TooManyFailures,
    TooManyAddrs,
}

/// Pre-authentication bookkeeping, behind the listener's mutex.
pub(crate) struct Gate {
    limits: Limits,
    addrs: HashMap<IpAddr, AddrState>,
    unadmitted: usize,
    pub(crate) stats: Stats,
}

impl Gate {
    pub(crate) fn new(limits: Limits) -> Gate {
        Gate { limits, addrs: HashMap::new(), unadmitted: 0, stats: Stats::default() }
    }

    fn window_open(&self, a: &AddrState, now: Duration) -> bool {
        now.saturating_sub(a.window_start) < self.limits.failure_window
    }

    /// A new connection from `ip`: take a slot, or say why not.
    pub(crate) fn open(&mut self, ip: IpAddr, now: Duration) -> Result<(), Refusal> {
        let r = self.try_open(ip, now);
        match r {
            Ok(()) => self.stats.accepted += 1,
            Err(_) => self.stats.refused_at_accept += 1,
        }
        r
    }

    fn try_open(&mut self, ip: IpAddr, now: Duration) -> Result<(), Refusal> {
        if self.unadmitted >= self.limits.max_unadmitted {
            return Err(Refusal::TooManyUnadmitted);
        }
        if let Some(k) = key(ip) {
            if !self.addrs.contains_key(&k) && self.addrs.len() >= self.limits.max_tracked_addrs {
                self.forget_idle(now);
                if self.addrs.len() >= self.limits.max_tracked_addrs {
                    return Err(Refusal::TooManyAddrs);
                }
            }
            let window = self.limits.failure_window;
            let a = self.addrs.entry(k).or_default();
            if a.failures >= self.limits.max_failures_per_window && now.saturating_sub(a.window_start) < window {
                return Err(Refusal::TooManyFailures);
            }
            if a.unadmitted >= self.limits.max_unadmitted_per_addr {
                return Err(Refusal::TooManyFromAddr);
            }
            a.unadmitted += 1;
            let per = a.unadmitted;
            self.stats.max_unadmitted_per_addr_seen = self.stats.max_unadmitted_per_addr_seen.max(per);
        }
        self.unadmitted += 1;
        self.stats.unadmitted = self.unadmitted;
        self.stats.max_unadmitted_seen = self.stats.max_unadmitted_seen.max(self.unadmitted);
        Ok(())
    }

    /// Drop entries that hold nothing worth remembering.
    fn forget_idle(&mut self, now: Duration) {
        let window = self.limits.failure_window;
        self.addrs.retain(|_, a| a.unadmitted > 0 || a.rejections > 0 || a.withdrawals > 0 || (a.failures > 0 && now.saturating_sub(a.window_start) < window));
    }

    /// The connection from `ip` was admitted or closed: give its slot back.
    pub(crate) fn close(&mut self, ip: IpAddr) {
        if let Some(a) = key(ip).and_then(|k| self.addrs.get_mut(&k)) {
            a.unadmitted = a.unadmitted.saturating_sub(1);
        }
        self.unadmitted = self.unadmitted.saturating_sub(1);
        self.stats.unadmitted = self.unadmitted;
    }

    pub(crate) fn failed(&mut self, ip: IpAddr, now: Duration) {
        self.stats.handshake_failures += 1;
        let Some(k) = key(ip) else { return };
        let open = self.addrs.get(&k).is_some_and(|a| self.window_open(a, now));
        let a = self.addrs.entry(k).or_default();
        if open {
            a.failures += 1;
        } else {
            a.window_start = now;
            a.failures = 1;
        }
    }

    pub(crate) fn rejected(&mut self, ip: IpAddr) {
        if let Some(k) = key(ip) {
            self.addrs.entry(k).or_default().rejections += 1;
        }
    }

    /// A request the host was shown was withdrawn by the guest.
    pub(crate) fn withdrawn(&mut self, ip: IpAddr) {
        if let Some(k) = key(ip) {
            self.addrs.entry(k).or_default().withdrawals += 1;
        }
    }

    /// The host rejected this address often enough, or it withdrew too many requests the
    /// host was shown: drop its requests unseen.
    pub(crate) fn silenced(&self, ip: IpAddr) -> bool {
        key(ip).and_then(|k| self.addrs.get(&k)).is_some_and(|a| a.rejections >= self.limits.max_rejections_per_addr || a.withdrawals >= MAX_WITHDRAWALS_PER_ADDR)
    }
}

/// Requests the host was shown and the guest withdrew, per address, before the address is
/// silenced like one the host rejected 3 times (a link holder flashing join cards).
pub const MAX_WITHDRAWALS_PER_ADDR: u32 = 5;

/// What the per-address bounds count a peer as: an IPv6 address by
/// its /64 (one host usually owns a whole /64), the loopback address not at all: every
/// guest that arrives through ssh (`-W` from the host's sshd, the `-R` meeting point) or a
/// local proxy comes from 127.0.0.1 / ::1, so it is not one peer; the total bounds still
/// hold for it.
fn key(ip: IpAddr) -> Option<IpAddr> {
    match ip {
        IpAddr::V4(v4) if v4 == std::net::Ipv4Addr::LOCALHOST => None,
        IpAddr::V4(v4) => Some(IpAddr::V4(v4)),
        IpAddr::V6(v6) if v6.is_loopback() => None,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => key(IpAddr::V4(v4)),
            None => {
                let s = v6.segments();
                Some(IpAddr::V6(std::net::Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0)))
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(n: u8) -> IpAddr {
        IpAddr::from([10, 0, 0, n])
    }

    #[test]
    fn slots_total_and_per_address() {
        let mut g = Gate::new(Limits::default());
        let t = Duration::ZERO;
        assert!(g.open(ip(1), t).is_ok());
        assert!(g.open(ip(1), t).is_ok());
        assert_eq!(g.open(ip(1), t), Err(Refusal::TooManyFromAddr));
        for n in 2..=7 {
            assert!(g.open(ip(n), t).is_ok());
        }
        assert_eq!(g.open(ip(9), t), Err(Refusal::TooManyUnadmitted));
        g.close(ip(1));
        assert!(g.open(ip(9), t).is_ok());
        assert_eq!(g.stats.max_unadmitted_seen, 8);
        assert_eq!(g.stats.max_unadmitted_per_addr_seen, 2);
    }

    #[test]
    fn failures_close_an_address_for_the_rest_of_the_minute() {
        let mut g = Gate::new(Limits::default());
        let s = Duration::from_secs;
        for k in 0..5 {
            assert!(g.open(ip(1), s(k)).is_ok());
            g.failed(ip(1), s(k));
            g.close(ip(1));
        }
        assert_eq!(g.open(ip(1), s(30)), Err(Refusal::TooManyFailures));
        assert_eq!(g.open(ip(1), s(59)), Err(Refusal::TooManyFailures));
        assert!(g.open(ip(2), s(30)).is_ok());
        assert!(g.open(ip(1), s(60)).is_ok());
        // A failure after the window starts a new one.
        g.failed(ip(1), s(61));
        g.close(ip(1));
        assert!(g.open(ip(1), s(62)).is_ok());
    }

    #[test]
    fn the_address_table_is_bounded() {
        let mut g = Gate::new(Limits { max_tracked_addrs: 3, ..Limits::default() });
        let t = Duration::ZERO;
        for n in 1..=3 {
            assert!(g.open(ip(n), t).is_ok());
            g.close(ip(n));
            g.rejected(ip(n));
        }
        assert_eq!(g.open(ip(4), t), Err(Refusal::TooManyAddrs));
        let mut g = Gate::new(Limits { max_tracked_addrs: 3, ..Limits::default() });
        for n in 1..=3 {
            assert!(g.open(ip(n), t).is_ok());
            g.close(ip(n));
        }
        assert!(g.open(ip(4), t).is_ok(), "idle entries are forgotten");
    }

    /// An IPv6 /64 is one address for the gate (rotating the low 64 bits
    /// gets around nothing).
    #[test]
    fn an_ipv6_slash_64_is_one_address() {
        let mut g = Gate::new(Limits::default());
        let v6 = |n: u16| IpAddr::from([0x2001, 0xdb8, 1, 2, 0, 0, 0, n]);
        let t = Duration::ZERO;
        assert!(g.open(v6(1), t).is_ok());
        assert!(g.open(v6(2), t).is_ok());
        assert_eq!(g.open(v6(3), t), Err(Refusal::TooManyFromAddr));
        g.close(v6(1));
        g.close(v6(2));
        for n in 10..15 {
            assert!(g.open(v6(n), t).is_ok());
            g.failed(v6(n), t);
            g.close(v6(n));
        }
        assert_eq!(g.open(v6(99), t), Err(Refusal::TooManyFailures));
        for n in 20..23 {
            g.rejected(v6(n));
        }
        assert!(g.silenced(v6(100)));
        assert!(!g.silenced(IpAddr::from([0x2001, 0xdb8, 1, 3, 0, 0, 0, 1])), "another /64");
    }

    /// Requests the guest withdrew after the host saw them count, so a link
    /// holder cannot flash join cards without end.
    #[test]
    fn withdrawn_requests_silence_too() {
        let mut g = Gate::new(Limits::default());
        for _ in 0..4 {
            g.withdrawn(ip(1));
        }
        assert!(!g.silenced(ip(1)));
        g.withdrawn(ip(1));
        assert!(g.silenced(ip(1)));
    }

    /// Every guest that comes through ssh (`-W` from the host's sshd, or the
    /// `-R` meeting point) arrives from 127.0.0.1: the loopback address is not one peer, so
    /// the per-address limits do not apply to it (the total ones do).
    #[test]
    fn loopback_is_not_one_peer() {
        let mut g = Gate::new(Limits::default());
        let t = Duration::ZERO;
        for lo in [IpAddr::from([127, 0, 0, 1]), IpAddr::from(std::net::Ipv6Addr::LOCALHOST)] {
            for _ in 0..6 {
                assert!(g.open(lo, t).is_ok());
                g.failed(lo, t);
                g.close(lo);
                g.rejected(lo);
                g.withdrawn(lo);
            }
            assert!(g.open(lo, t).is_ok());
            assert!(g.open(lo, t).is_ok());
            assert!(g.open(lo, t).is_ok(), "more than 2 at once");
            assert!(!g.silenced(lo));
            for _ in 0..3 {
                g.close(lo);
            }
        }
        for _ in 0..8 {
            assert!(g.open(IpAddr::from([127, 0, 0, 1]), t).is_ok());
        }
        assert_eq!(g.open(IpAddr::from([127, 0, 0, 1]), t), Err(Refusal::TooManyUnadmitted), "the total still holds");
    }

    #[test]
    fn rejections_silence() {
        let mut g = Gate::new(Limits::default());
        for _ in 0..2 {
            g.rejected(ip(1));
        }
        assert!(!g.silenced(ip(1)));
        g.rejected(ip(1));
        assert!(g.silenced(ip(1)));
        assert!(!g.silenced(ip(2)));
    }
}
