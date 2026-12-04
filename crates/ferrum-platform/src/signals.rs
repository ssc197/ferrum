//! Linux: SIGTERM, SIGINT and SIGHUP end Ferrum through its own quit path (unsaved work stays in
//! the recovery journal, the session is saved), not by the default action.
//!
//! The handler does the one thing a signal handler may: `write` a byte to a pipe. A thread of
//! ours blocks in `read` on the pipe (no timer, no polling: it costs nothing while idle), and
//! on a byte sets a flag and calls the event loop's waker; the workbench then takes the flag
//! ([`take`]) on its wake and quits. A signal that was ignored when Ferrum started (`nohup`,
//! a background job of a non-interactive shell) stays ignored. Only a repeated SIGINT (Ctrl-C twice)
//! ends the process at once (`_exit`), so a stuck quit can be cut short from the terminal; a SIGTERM
//! or SIGHUP arriving while the quit is under way (systemd sends both on shutdown) changes nothing.
//!
//! Nothing is installed unless the program asked for it ([`request`], called by `main`): test
//! processes that build a workbench in-process keep the default dispositions.

use std::sync::Arc;

#[cfg(target_os = "linux")]
mod imp {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};

    static REQUESTED: AtomicBool = AtomicBool::new(false);
    static PENDING: AtomicBool = AtomicBool::new(false);
    static WRITE_FD: AtomicI32 = AtomicI32::new(-1);
    static SIGINTS: AtomicU32 = AtomicU32::new(0);
    static WOKEN: AtomicBool = AtomicBool::new(false);
    static INSTALLED: std::sync::Once = std::sync::Once::new();

    extern "C" fn handler(sig: libc::c_int) {
        // async-signal-safe only: atomics, write, _exit; errno is kept for the interrupted code
        // SAFETY: __errno_location is the thread's errno, valid in a handler.
        let saved = unsafe { *libc::__errno_location() };
        if sig == libc::SIGINT && SIGINTS.fetch_add(1, Ordering::SeqCst) >= 1 {
            // Ctrl-C twice: the person at the terminal wants out now
            // SAFETY: _exit is async-signal-safe.
            unsafe { libc::_exit(128 + sig) };
        }
        // One wake byte for the whole quit: later signals (systemd sends TERM and at once HUP) are
        // already being answered, and the pipe never holds more than one byte (the write cannot block).
        if !WOKEN.swap(true, Ordering::SeqCst) {
            let fd = WRITE_FD.load(Ordering::SeqCst);
            if fd >= 0 {
                let b = 1u8;
                // SAFETY: write(2) on a pipe fd with a one-byte buffer.
                unsafe { libc::write(fd, &b as *const u8 as *const libc::c_void, 1) };
            }
        }
        // SAFETY: as above.
        unsafe { *libc::__errno_location() = saved };
    }

    pub fn request() {
        REQUESTED.store(true, Ordering::SeqCst);
    }

    pub fn requested() -> bool {
        REQUESTED.load(Ordering::SeqCst)
    }

    pub fn install(waker: Arc<dyn Fn() + Send + Sync>) {
        if !requested() {
            return;
        }
        INSTALLED.call_once(|| {
            let mut fds = [0 as libc::c_int; 2];
            // SAFETY: pipe2 fills the two-element array; both ends are close-on-exec.
            if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
                log::warn!("signals: no pipe: {}", std::io::Error::last_os_error());
                return;
            }
            let (rd, wr) = (fds[0], fds[1]);
            WRITE_FD.store(wr, Ordering::SeqCst);
            let spawned = std::thread::Builder::new().name("ferrum-signals".into()).spawn(move || {
                let mut b = [0u8; 1];
                loop {
                    // SAFETY: read(2) into a one-byte buffer on the pipe's read end.
                    let n = unsafe { libc::read(rd, b.as_mut_ptr() as *mut libc::c_void, 1) };
                    if n > 0 {
                        PENDING.store(true, Ordering::SeqCst);
                        waker();
                    } else if n == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                        break;
                    }
                }
            });
            if spawned.is_err() {
                WRITE_FD.store(-1, Ordering::SeqCst);
                return;
            }
            for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
                // A signal that was ignored when Ferrum started (`nohup`, a background job of a
                // non-interactive shell) stays ignored: that is the parent's decision.
                // SAFETY: reading the current disposition into a zeroed sigaction.
                let ignored = unsafe {
                    let mut old: libc::sigaction = std::mem::zeroed();
                    libc::sigaction(sig, std::ptr::null(), &mut old) == 0 && old.sa_sigaction == libc::SIG_IGN
                };
                if ignored {
                    continue;
                }
                // SAFETY: a zeroed sigaction with our handler, restart flag and an empty mask.
                unsafe {
                    let mut sa: libc::sigaction = std::mem::zeroed();
                    sa.sa_sigaction = handler as *const () as usize;
                    sa.sa_flags = libc::SA_RESTART;
                    libc::sigemptyset(&mut sa.sa_mask);
                    libc::sigaction(sig, &sa, std::ptr::null_mut());
                }
            }
        });
    }

    pub fn take() -> bool {
        PENDING.swap(false, Ordering::SeqCst)
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use std::sync::Arc;
    pub fn request() {}
    pub fn requested() -> bool {
        false
    }
    pub fn install(_waker: Arc<dyn Fn() + Send + Sync>) {}
    pub fn take() -> bool {
        false
    }
}

/// The program wants SIGTERM / SIGINT / SIGHUP handled ([`install`] then does it).
pub fn request() {
    imp::request()
}

/// Install the handlers (once), when [`request`]ed; `waker` wakes the event loop.
pub fn install(waker: Arc<dyn Fn() + Send + Sync>) {
    imp::install(waker)
}

/// Did a termination signal arrive since the last call? (Clears it.)
pub fn take() -> bool {
    imp::take()
}
