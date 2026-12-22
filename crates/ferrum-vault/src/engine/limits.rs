//! Limits: a rate limit and a concurrency cap per key (the
//! template, i.e. the service), and a cap over all keys.
//!
//! The rate limit has no burst: requests are admitted evenly spaced, `1 / per_second` apart,
//! from the first one (a service that allows 5 a second never sees more than 5 in any 1 s
//! window, `[t, t + 1 s)`, not even right after an idle period). It is computed when a request
//! is taken: no timer, no thread. A request that has
//! to wait sleeps on its own worker, inside a run the user started.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// Time for the limits and the retry waits; a fake in tests.
pub trait Clock: Send + Sync {
    /// Time since an arbitrary fixed point.
    fn now(&self) -> Duration;
    fn sleep(&self, d: Duration);
}

/// The real clock.
pub struct SystemClock {
    start: Instant,
}

impl SystemClock {
    pub fn new() -> SystemClock {
        SystemClock { start: Instant::now() }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        SystemClock::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }
    fn sleep(&self, d: Duration) {
        std::thread::sleep(d)
    }
}

/// A clock for tests: `sleep` records the wait and (unless frozen) moves time on at once.
pub struct FakeClock {
    nanos: AtomicU64,
    slept: Mutex<Vec<Duration>>,
    frozen: bool,
}

impl FakeClock {
    pub fn new() -> FakeClock {
        FakeClock { nanos: AtomicU64::new(0), slept: Mutex::new(Vec::new()), frozen: false }
    }
    /// A clock whose `sleep` does not move time.
    pub fn frozen() -> FakeClock {
        FakeClock { frozen: true, ..FakeClock::new() }
    }
    pub fn advance(&self, d: Duration) {
        self.nanos.fetch_add(d.as_nanos() as u64, Ordering::SeqCst);
    }
    /// Every `sleep` so far.
    pub fn slept(&self) -> Vec<Duration> {
        self.slept.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

impl Default for FakeClock {
    fn default() -> Self {
        FakeClock::new()
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Duration {
        Duration::from_nanos(self.nanos.load(Ordering::SeqCst))
    }
    fn sleep(&self, d: Duration) {
        if let Ok(mut s) = self.slept.lock() {
            s.push(d);
        }
        if !self.frozen {
            self.advance(d);
        }
    }
}

/// A key's limits: requests per second (evenly spaced, no burst) and requests at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RateSpec {
    pub per_second: u32,
    pub concurrent: u32,
}

impl Default for RateSpec {
    fn default() -> Self {
        RateSpec { per_second: 5, concurrent: 4 }
    }
}

/// The request had to wait longer than allowed for its rate token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RateLimited {
    pub wait: Duration,
}

/// The limits of every key.
pub struct Limits {
    global_max: usize,
    state: Mutex<State>,
    cv: Condvar,
}

/// Whose request a slot is for: Vault terminals have a total of their own, so neither side can
/// use up the other's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Class {
    #[default]
    Main,
    Terminal,
}

/// Holds one slot of the key's and of the global concurrency until dropped.
pub struct Permit<'a> {
    limits: &'a Limits,
    key: String,
    class: Class,
}

impl Limits {
    /// `global_max`: requests at once over all keys (8 in Ferrum).
    pub fn new(global_max: usize) -> Limits {
        Limits { global_max: global_max.max(1), state: Mutex::new(State::default()), cv: Condvar::new() }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Wait for a concurrency slot of `key` and of the whole, then take a rate token, sleeping
    /// on `clock` until it is there. With `max_wait`, a token that would need a longer wait is
    /// refused at once (and not taken).
    pub fn acquire(
        &self,
        key: &str,
        spec: RateSpec,
        max_wait: Option<Duration>,
        clock: &dyn Clock,
    ) -> Result<Permit<'_>, RateLimited> {
        self.acquire_as(Class::Main, key, spec, max_wait, clock)
    }

    /// [`Limits::acquire`] for `class`. The key's own limits hold over both classes together; a
    /// terminal's request leaves one of the key's slots free when it has two or more, so a
    /// busy program never keeps every other caller of the key waiting.
    pub fn acquire_as(&self, class: Class, key: &str, spec: RateSpec, max_wait: Option<Duration>, clock: &dyn Clock) -> Result<Permit<'_>, RateLimited> {
        let concurrent = match (class, spec.concurrent.clamp(1, 8) as usize) {
            (Class::Terminal, n) if n > 1 => n - 1,
            (_, n) => n,
        };
        // GCRA: the limiter is a "theoretical arrival time"; integer nanoseconds, so waits are
        // exact. Emission interval T = 1 s / rate, tolerance 0 (burst 1): a request is never
        // admitted before the previous one's slot + T, so admissions are >= T apart and any
        // half-open 1 s window holds at most `rate`. Any tolerance >= T would admit two at
        // once, and a burst of `rate` (tolerance (rate - 1) T) lets a window that straddles an
        // idle period hold up to 2 x rate - 1; so 0 is the only choice that keeps the bound.
        let rate = spec.per_second.clamp(1, 10_000) as u128;
        let interval = 1_000_000_000u128 / rate;
        let mut st = self.lock();
        loop {
            let busy = st.keys.get(key).map_or(0, |k| k.in_flight);
            if busy < concurrent && *st.total_of(class) < self.global_max {
                break;
            }
            st = self.cv.wait(st).unwrap_or_else(|p| p.into_inner());
        }
        let now = clock.now().as_nanos();
        let k = st.keys.entry(key.to_string()).or_default();
        let tat = k.tat.max(now);
        let wait = Duration::from_nanos(tat.saturating_sub(now) as u64);
        if max_wait.is_some_and(|m| wait > m) {
            return Err(RateLimited { wait });
        }
        k.tat = tat + interval;
        k.in_flight += 1;
        *st.total_of(class) += 1;
        drop(st);
        let permit = Permit { limits: self, key: key.to_string(), class };
        if !wait.is_zero() {
            clock.sleep(wait);
        }
        Ok(permit)
    }

    /// Requests of `key` in progress.
    pub fn in_flight(&self, key: &str) -> usize {
        self.lock().keys.get(key).map_or(0, |k| k.in_flight)
    }

    /// Requests in progress over all keys.
    pub fn total_in_flight(&self) -> usize {
        let st = self.lock();
        st.total + st.terminals
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut st = self.limits.lock();
        if let Some(k) = st.keys.get_mut(&self.key) {
            k.in_flight = k.in_flight.saturating_sub(1);
        }
        let n = st.total_of(self.class);
        *n = n.saturating_sub(1);
        drop(st);
        self.limits.cv.notify_all();
    }
}

#[derive(Default)]
struct State {
    keys: HashMap<String, KeyState>,
    total: usize,
    /// The requests of Vault terminals in progress.
    terminals: usize,
}

impl State {
    fn total_of(&mut self, class: Class) -> &mut usize {
        match class {
            Class::Main => &mut self.total,
            Class::Terminal => &mut self.terminals,
        }
    }
}

#[derive(Default)]
struct KeyState {
    /// The limiter's theoretical arrival time, in the clock's nanoseconds.
    tat: u128,
    in_flight: usize,
}
