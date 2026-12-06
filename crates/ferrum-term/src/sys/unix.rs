//! Unix pty specifics (see `sys/mod.rs`).

use std::os::fd::AsFd;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::sync::Arc;

use alacritty_terminal::tty;
use polling::Poller;

use crate::pty_loop::LoopSender;

/// Poller keys used by the unix backend (private upstream constants; the backend
/// registers its fds under these keys).
pub(crate) const PTY_READ_WRITE_TOKEN: usize = 0;
pub(crate) const PTY_CHILD_EVENT_TOKEN: usize = 1;

/// A non-blocking read of 0 bytes means the slave side hung up.
pub(crate) const READ_ZERO_IS_EOF: bool = true;

/// Was this read error the Linux "slave side is gone" EIO?
pub(crate) fn is_hangup_error(err: &std::io::Error) -> bool {
    cfg!(target_os = "linux") && err.raw_os_error() == Some(libc::EIO)
}

/// Stop polling the master for reads (a hung-up pty is level-triggered readable
/// forever); the child-exit notification stays registered.
pub(crate) fn stop_reading(pty: &mut tty::Pty, poll: &Arc<Poller>) {
    use alacritty_terminal::tty::EventedReadWrite;
    let _ = poll.delete(pty.reader().as_fd());
}

pub(crate) fn exit_code(status: ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    status.code().or_else(|| status.signal().map(|n| 128 + n))
}

/// The shell when none is configured: `$SHELL`, then `/bin/bash`.
pub(crate) fn default_shell() -> anyhow::Result<(String, Vec<String>)> {
    Ok((std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/bash".to_string()), Vec::new()))
}

pub(crate) fn pty_options(
    shell: String,
    args: Vec<String>,
    cwd: Option<PathBuf>,
    env: std::collections::HashMap<String, String>,
) -> anyhow::Result<tty::Options> {
    Ok(tty::Options { shell: Some(tty::Shell::new(shell, args)), working_directory: cwd, drain_on_exit: true, env })
}

/// What the pty thread's owner needs to stop the shell.
pub(crate) struct ChildControl {
    pid: u32,
    /// `die_with_parent`: the watcher that kills the group when this process dies. Dropped
    _watch: Option<ParentWatch>,
}

impl ChildControl {
    /// `die_with_parent`: see [`crate::TerminalConfig::die_with_parent`]. When the watcher
    /// cannot be started the child is killed and the spawn fails (the caller asked for a
    /// guarantee that would otherwise silently not hold).
    pub(crate) fn new(pty: &tty::Pty, die_with_parent: bool) -> anyhow::Result<ChildControl> {
        let pid = pty.child().id();
        let watch = if die_with_parent {
            match ParentWatch::start(pid) {
                Ok(w) => w,
                Err(e) => {
                    // SAFETY: plain signal syscall; the child is ours and not yet reaped (the
                    // pty thread that reaps it has not started), so its group id is its own.
                    unsafe {
                        libc::killpg(pid as libc::pid_t, libc::SIGKILL);
                    }
                    return Err(e);
                }
            }
        } else {
            None
        };
        Ok(ChildControl { pid, _watch: watch })
    }
    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }
    /// SIGHUP to the shell's process group (the shell is a session leader, so its pid is
    /// also the group id).
    pub(crate) fn hangup(&self, _sender: &LoopSender) {
        self.signal(libc::SIGHUP);
    }
    /// SIGKILL to the process group.
    pub(crate) fn kill(&self) {
        self.signal(libc::SIGKILL);
    }
    fn signal(&self, sig: libc::c_int) {
        // SAFETY: plain signal syscall on a pid we own and have not yet reaped.
        unsafe {
            libc::killpg(self.pid as libc::pid_t, sig);
        }
    }
}

/// `die_with_parent` (Linux): a watcher process, forked without exec (`ferrum-ptywatch`),
/// that kills the terminal child's process group when this process dies.
///
/// `alacritty_terminal::tty` builds the child's `Command` itself (no `pre_exec` hook), so
/// nothing can run in the child before it execs; and a parent-death signal on the child
/// alone would not reach its group (a hangup-ignoring grandchild survives). Instead:
/// * a pidfd of the child is opened while the child is ours and unreaped (the pty thread
///   that reaps it has not started), so it names exactly this child;
/// * a pipe: this process keeps the write end (close-on-exec, so programs started later do
///   not hold it); the watcher blocks reading the other end: no timer, no wakeup;
/// * the watcher is started by a double fork (an intermediate process, reaped here at once,
///   calls `setsid` and forks it), so it is nobody's zombie, not in our process group (a
///   signal to the editor's group or a hangup of its terminal does not reach it), and it
///   closes every inherited fd but the two it needs and blocks every signal;
/// * end of file on the pipe means every write end is closed: this process died (also by
///   SIGKILL); the watcher then sends SIGKILL to the child's process group through the
///   pidfd (`PIDFD_SIGNAL_PROCESS_GROUP`, Linux 6.9: the group is named by the kernel's pid
///   object, never by a number that could be reused; it also reaches members left after the
///   child itself exited) and exits. A byte on the pipe ([`Drop`]: a normal close) makes
///   it exit without signalling anything.
///
/// Kernels before 6.9 (no group flag): the group is signalled by number only while the
/// child is still unreaped (checked through the pidfd just before): its number is then
/// still in use and cannot name another group, except if the child is reaped, its whole
/// group empties and the pid space wraps around within the microseconds between the
/// check and the signal. Kernels before 5.3 (no pidfd): the spawn fails.
#[cfg(target_os = "linux")]
struct ParentWatch {
    stand_down: std::os::fd::OwnedFd,
}

#[cfg(target_os = "linux")]
const PIDFD_SIGNAL_PROCESS_GROUP: libc::c_uint = 1 << 2;

#[cfg(target_os = "linux")]
impl ParentWatch {
    fn start(child: u32) -> anyhow::Result<Option<ParentWatch>> {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let last = || std::io::Error::last_os_error();
        // SAFETY: plain syscall; the fd is owned right below.
        let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, child as libc::pid_t, 0) };
        if pidfd < 0 {
            anyhow::bail!("die_with_parent: pidfd_open: {}", last());
        }
        // SAFETY: a fresh fd from the kernel, owned by nothing else.
        let pidfd = unsafe { OwnedFd::from_raw_fd(pidfd as libc::c_int) };
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: plain syscall writing two fds into `fds`.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            anyhow::bail!("die_with_parent: pipe: {}", last());
        }
        // SAFETY: fresh fds from the kernel, each owned once.
        let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        let (r, p) = (read.as_raw_fd(), pidfd.as_raw_fd());
        // SAFETY: the forked child only runs `watcher`, which makes async-signal-safe
        // syscalls and never returns (no allocation, no lock, no Rust runtime).
        let mid = unsafe { libc::fork() };
        if mid < 0 {
            anyhow::bail!("die_with_parent: fork: {}", last());
        }
        if mid == 0 {
            // SAFETY: see the fork above.
            unsafe { watcher(r, p, child as libc::pid_t) }
        }
        drop(read);
        drop(pidfd);
        // The intermediate process exits as soon as it forked the watcher.
        let mut st = 0;
        loop {
            // SAFETY: plain waitpid on our own child.
            let got = unsafe { libc::waitpid(mid, &mut st, 0) };
            if got == mid {
                break;
            }
            if got < 0 && last().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            anyhow::bail!("die_with_parent: waitpid: {}", last());
        }
        if !(libc::WIFEXITED(st) && libc::WEXITSTATUS(st) == 0) {
            anyhow::bail!("die_with_parent: the watcher could not be started");
        }
        Ok(Some(ParentWatch { stand_down: write }))
    }
}

#[cfg(target_os = "linux")]
impl Drop for ParentWatch {
    /// A normal close (after the child was reaped or killed): the watcher exits quietly.
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // SAFETY: a one-byte write to a pipe we own (cannot block: the pipe is empty).
        unsafe {
            libc::write(self.stand_down.as_raw_fd(), b"q".as_ptr().cast(), 1);
        }
    }
}

/// The intermediate process, then the watcher (see [`ParentWatch`]). Runs in a child forked
/// from a multi-threaded process: async-signal-safe syscalls only. Never returns.
#[cfg(target_os = "linux")]
unsafe fn watcher(read: libc::c_int, pidfd: libc::c_int, child: libc::pid_t) -> ! {
    // SAFETY (whole body): sigfillset / sigprocmask / setsid / close_range / close / fork /
    // prctl / read / syscall / kill / _exit are async-signal-safe; the pointers are to
    // locals; errno is read through its thread-local location, which fork preserved.
    unsafe {
        let errno = || *libc::__errno_location();
        // No inherited handler may run here (all signals stay pending; SIGKILL still works).
        let mut all: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        libc::sigprocmask(libc::SIG_SETMASK, &all, std::ptr::null_mut());
        libc::setsid();
        // Keep only the pipe and the pidfd (also no copy of the pipe's write end, whose
        // closing is the signal).
        let (lo, hi) = if read < pidfd { (read, pidfd) } else { (pidfd, read) };
        let ranges = [(0, lo - 1), (lo + 1, hi - 1), (hi + 1, libc::c_int::MAX)];
        for (a, b) in ranges {
            if a > b {
                continue;
            }
            if libc::syscall(libc::SYS_close_range, a as libc::c_uint, b as libc::c_uint, 0 as libc::c_uint) != 0 {
                // before Linux 5.9: one by one, up to the fd limit
                let mut lim: libc::rlimit = std::mem::zeroed();
                let max = if libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) == 0 { lim.rlim_cur.min(1 << 20) as libc::c_int } else { 1 << 16 };
                let mut fd = a;
                while fd <= b && fd < max {
                    libc::close(fd);
                    fd += 1;
                }
            }
        }
        match libc::fork() {
            0 => {}
            n if n > 0 => libc::_exit(0),
            _ => libc::_exit(1),
        }
        libc::prctl(libc::PR_SET_NAME, c"ferrum-ptywatch".as_ptr() as libc::c_ulong, 0, 0, 0);
        let mut byte = 0u8;
        loop {
            let n = libc::read(read, (&mut byte as *mut u8).cast(), 1);
            if n == 1 {
                libc::_exit(0); // stand down
            }
            if n < 0 && errno() == libc::EINTR {
                continue;
            }
            break; // end of file: the spawning process is gone
        }
        let none = std::ptr::null::<libc::siginfo_t>();
        if libc::syscall(libc::SYS_pidfd_send_signal, pidfd, libc::SIGKILL, none, PIDFD_SIGNAL_PROCESS_GROUP) != 0
            && errno() == libc::EINVAL
            && libc::syscall(libc::SYS_pidfd_send_signal, pidfd, 0, none, 0 as libc::c_uint) == 0
        {
            // before Linux 6.9: the child is unreaped, so its number still names its group
            libc::kill(-child, libc::SIGKILL);
        }
        libc::_exit(0)
    }
}

/// Other Unix systems: no parent-death mechanism (see `TerminalConfig::die_with_parent`).
#[cfg(not(target_os = "linux"))]
struct ParentWatch;

#[cfg(not(target_os = "linux"))]
impl ParentWatch {
    fn start(_child: u32) -> anyhow::Result<Option<ParentWatch>> {
        log::warn!("die_with_parent has no effect on this system: only the hangup reaches the terminal's program when Ferrum dies");
        Ok(None)
    }
}

/// OSC 7 path bytes (percent-decoded) -> path.
pub(crate) fn path_from_url_path(bytes: Vec<u8>) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}
