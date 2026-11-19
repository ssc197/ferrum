//! The workbench's monotonic clock (`Workbench::clock`): real time in a window, a virtual
//! clock in scripted headless mode that only moves when the script says so (`advance <ms>`),
//! so time-dependent UI rules (the dialog input guard) are deterministic in tests.

use std::cell::Cell;
use std::time::{Duration, Instant};

pub enum Clock {
    Real(Instant),
    Virtual(Cell<Duration>),
}

impl Clock {
    pub fn real() -> Clock {
        Clock::Real(Instant::now())
    }

    pub fn virtual_clock() -> Clock {
        Clock::Virtual(Cell::new(Duration::ZERO))
    }

    /// Time since the clock started.
    pub fn now(&self) -> Duration {
        match self {
            Clock::Real(t0) => t0.elapsed(),
            Clock::Virtual(t) => t.get(),
        }
    }

    /// Move a virtual clock forward (no effect on the real clock).
    pub fn advance(&self, by: Duration) {
        if let Clock::Virtual(t) = self {
            t.set(t.get() + by);
        }
    }

    pub fn is_virtual(&self) -> bool {
        matches!(self, Clock::Virtual(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_clock_moves_only_when_advanced() {
        let c = Clock::virtual_clock();
        assert_eq!(c.now(), Duration::ZERO);
        c.advance(Duration::from_millis(450));
        assert_eq!(c.now(), Duration::from_millis(450));
        let r = Clock::real();
        r.advance(Duration::from_secs(100));
        assert!(r.now() < Duration::from_secs(100));
    }
}
