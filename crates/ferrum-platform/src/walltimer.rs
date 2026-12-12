//! A timer on the WALL clock, for things due at a date and time (routines): it fires at
//! that time also when the computer slept in between, and reports a change of the clock.
//! One thread blocks in [`WallTimer::wait`]; while disarmed it never wakes.
//!
//! * Linux: `timerfd` on `CLOCK_REALTIME`, absolute, `TFD_TIMER_CANCEL_ON_SET` (a clock
//!   change ends the wait with [`Woke::ClockChanged`]).
//! * Windows: an absolute waitable timer (its due time follows changes of the system time
//!   and it is signalled after a resume when due during the sleep). Not run here: no
//!   Windows build on this machine.
//! * Elsewhere: a condition variable with a timeout to the deadline (a monotonic wait:
//!   late by the length of a sleep).

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Woke {
    /// The deadline passed.
    Fired,
    /// The wall clock was set (the caller re-arms from the new time).
    ClockChanged,
    /// [`WallTimer::close`] was called.
    Closed,
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

pub struct WallTimer {
    closed: AtomicBool,
    imp: Imp,
}

impl WallTimer {
    pub fn new() -> io::Result<WallTimer> {
        Ok(WallTimer { closed: AtomicBool::new(false), imp: Imp::new()? })
    }

    /// Arm for `at_ms` (Unix milliseconds, wall clock) or disarm (`None`).
    pub fn set(&self, at_ms: Option<i64>) -> io::Result<()> {
        self.imp.set(at_ms)
    }

    /// Block until the deadline, a clock change or [`close`](Self::close).
    pub fn wait(&self) -> Woke {
        loop {
            if self.closed.load(Ordering::SeqCst) {
                return Woke::Closed;
            }
            let w = self.imp.wait();
            if self.closed.load(Ordering::SeqCst) {
                return Woke::Closed;
            }
            if let Some(w) = w {
                return w;
            }
        }
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let _ = self.imp.set(Some(now_ms()));
        self.imp.kick();
    }
}

#[cfg(target_os = "linux")]
struct Imp {
    fd: std::os::fd::OwnedFd,
}

#[cfg(target_os = "linux")]
impl Imp {
    fn new() -> io::Result<Imp> {
        use std::os::fd::FromRawFd;
        // SAFETY: plain syscall; the fd is owned from here on.
        let fd = unsafe { libc::timerfd_create(libc::CLOCK_REALTIME, libc::TFD_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Imp { fd: unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) } })
    }
    fn set(&self, at_ms: Option<i64>) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let mut spec: libc::itimerspec = unsafe { std::mem::zeroed() };
        if let Some(ms) = at_ms {
            // 0 would disarm: never earlier than 1 ns after the epoch
            let ms = ms.max(1);
            spec.it_value.tv_sec = (ms / 1000) as libc::time_t;
            spec.it_value.tv_nsec = ((ms % 1000) * 1_000_000) as _;
        }
        let flags = libc::TFD_TIMER_ABSTIME | libc::TFD_TIMER_CANCEL_ON_SET;
        // SAFETY: valid fd and spec.
        let r = unsafe { libc::timerfd_settime(self.fd.as_raw_fd(), flags, &spec, std::ptr::null_mut()) };
        if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }
    fn wait(&self) -> Option<Woke> {
        use std::os::fd::AsRawFd;
        let mut buf = [0u8; 8];
        // SAFETY: reading 8 bytes into an 8-byte buffer.
        let r = unsafe { libc::read(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), 8) };
        if r == 8 {
            return Some(Woke::Fired);
        }
        match io::Error::last_os_error().raw_os_error() {
            Some(libc::ECANCELED) => Some(Woke::ClockChanged),
            Some(libc::EINTR) => None,
            _ => {
                // unexpected: do not spin
                std::thread::sleep(std::time::Duration::from_secs(1));
                None
            }
        }
    }
    fn kick(&self) {}
}

#[cfg(windows)]
struct Imp {
    h: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
unsafe impl Send for Imp {}
#[cfg(windows)]
unsafe impl Sync for Imp {}

#[cfg(windows)]
impl Imp {
    fn new() -> io::Result<Imp> {
        use windows_sys::Win32::System::Threading::{CreateWaitableTimerExW, TIMER_ALL_ACCESS};
        // SAFETY: an unnamed auto-reset timer.
        let h = unsafe { CreateWaitableTimerExW(std::ptr::null(), std::ptr::null(), 0, TIMER_ALL_ACCESS) };
        if h.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Imp { h })
    }
    fn set(&self, at_ms: Option<i64>) -> io::Result<()> {
        use windows_sys::Win32::System::Threading::{CancelWaitableTimer, SetWaitableTimer};
        let ok = match at_ms {
            // FILETIME: 100 ns since 1601-01-01 (absolute = positive)
            Some(ms) => {
                let due: i64 = (ms.max(0) + 11_644_473_600_000) * 10_000;
                unsafe { SetWaitableTimer(self.h, &due, 0, None, std::ptr::null(), 0) }
            }
            None => unsafe { CancelWaitableTimer(self.h) },
        };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }
    fn wait(&self) -> Option<Woke> {
        use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};
        let r = unsafe { WaitForSingleObject(self.h, INFINITE) };
        if r == 0 { Some(Woke::Fired) } else { None }
    }
    fn kick(&self) {}
}

#[cfg(windows)]
impl Drop for Imp {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.h) };
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
struct Imp {
    at: std::sync::Mutex<(Option<i64>, u64)>,
    cv: std::sync::Condvar,
}

#[cfg(not(any(target_os = "linux", windows)))]
impl Imp {
    fn new() -> io::Result<Imp> {
        Ok(Imp { at: std::sync::Mutex::new((None, 0)), cv: std::sync::Condvar::new() })
    }
    fn set(&self, at_ms: Option<i64>) -> io::Result<()> {
        let mut g = self.at.lock().unwrap_or_else(|e| e.into_inner());
        g.0 = at_ms;
        g.1 += 1;
        self.cv.notify_all();
        Ok(())
    }
    fn wait(&self) -> Option<Woke> {
        let mut g = self.at.lock().unwrap_or_else(|e| e.into_inner());
        let gen0 = g.1;
        loop {
            match g.0 {
                None => g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner()),
                Some(at) => {
                    let left = at - now_ms();
                    if left <= 0 {
                        g.0 = None;
                        return Some(Woke::Fired);
                    }
                    g = self.cv.wait_timeout(g, std::time::Duration::from_millis(left as u64)).unwrap_or_else(|e| e.into_inner()).0;
                }
            }
            if g.1 != gen0 && g.0.is_none() {
                return None;
            }
        }
    }
    fn kick(&self) {
        self.cv.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[test]
    fn fires_at_the_wall_clock_time_and_rearms_and_closes() {
        let t = Arc::new(WallTimer::new().unwrap());
        t.set(Some(now_ms() + 150)).unwrap();
        let start = Instant::now();
        assert_eq!(t.wait(), Woke::Fired);
        assert!(start.elapsed() >= Duration::from_millis(100));
        // re-armed earlier from another thread while waiting
        t.set(Some(now_ms() + 60_000)).unwrap();
        let t2 = t.clone();
        let h = std::thread::spawn(move || t2.wait());
        std::thread::sleep(Duration::from_millis(50));
        t.set(Some(now_ms() + 50)).unwrap();
        assert_eq!(h.join().unwrap(), Woke::Fired);
        // disarmed + close ends the wait
        t.set(None).unwrap();
        let t3 = t.clone();
        let h = std::thread::spawn(move || t3.wait());
        std::thread::sleep(Duration::from_millis(50));
        t.close();
        assert_eq!(h.join().unwrap(), Woke::Closed);
    }
}
