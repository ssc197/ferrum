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
    /// `die_with_parent`: the watcher that kills the group when this process dies, and the
    /// child's own pidfd ([`ChildControl::group_left`]). Taken and dropped by the reaper thread
    /// right after it reaped the child ([`ChildControl::stand_down_watch`];
    /// the stand-down's wait never runs on the thread that drops the terminal), otherwise
    /// dropped with the last owner. (Read only on Linux; elsewhere it is `None`.)
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    watch: std::sync::Mutex<Option<ParentWatch>>,
    /// [`ChildControl::note_reaped`] wrote its byte (once is enough).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    reap_noted: std::sync::atomic::AtomicBool,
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
        Ok(ChildControl { pid, watch: std::sync::Mutex::new(watch), reap_noted: std::sync::atomic::AtomicBool::new(false) })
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
    /// `die_with_parent` on Linux 6.9 and later: is anything left in the child's process group,
    /// also after the child itself exited and was reaped (`Some(true)`: yes, `Some(false)`:
    /// the group is empty)? `None`: no such route (no `die_with_parent`, another system, a
    /// kernel before 6.9), so nothing may be signalled once the child is reaped.
    pub(crate) fn group_left(&self) -> Option<bool> {
        #[cfg(target_os = "linux")]
        return self.watch().as_ref().and_then(|w| w.group_signal(0));
        #[cfg(not(target_os = "linux"))]
        None
    }
    /// SIGKILL to what is left of the child's process group through the child's pidfd
    /// ([`ChildControl::group_left`]; a no-op without that route or with an empty group).
    /// Safe after the child was reaped: the kernel names the group by the pid object the
    /// pidfd holds, never by its number, so a recycled pid or group id is never signalled.
    pub(crate) fn kill_group_left(&self) {
        #[cfg(target_os = "linux")]
        if let Some(w) = self.watch().as_ref() {
            w.group_signal(libc::SIGKILL);
        }
    }
    /// `die_with_parent` (Linux): `sig` to every process of the child's SESSION (the child is
    /// a session leader: its pid is the session id), found in `/proc` ([`signal_session`]):
    /// also the jobs a job-control shell put in groups of their own (`cmd &`), which the
    /// group's signals never reach. The number of processes signalled; 0 without a watcher
    /// (the plain terminal panel: unchanged) and on other systems. The caller makes sure the
    /// session id still names the child's session: the child was running, or reaped moments
    /// before, when the close began ([`crate::Terminal::end`]).
    pub(crate) fn signal_session(&self, sig: libc::c_int) -> usize {
        #[cfg(target_os = "linux")]
        if self.watch().is_some() {
            return signal_session(self.pid as libc::pid_t, sig);
        }
        let _ = sig;
        0
    }
    /// The pty thread is about to reap the child, or just did: the watcher no longer trusts
    /// the child's session id to name the child's session (a session left empty frees its
    /// number), so if this process dies later it kills only the group, through the pidfd.
    /// The byte is written once.
    pub(crate) fn note_reaped(&self) {
        #[cfg(target_os = "linux")]
        if !self.reap_noted.swap(true, std::sync::atomic::Ordering::SeqCst)
            && let Some(w) = self.watch().as_ref()
        {
            w.note_reaped();
        }
    }
    /// Has the child exited (a zombie, not reaped yet: `waitid` with
    /// `WNOWAIT` leaves it as it is)? Then [`ChildControl::note_reaped`] now, while its pid is
    /// still held, before the pty thread reaps it.
    pub(crate) fn note_if_exited(&self) {
        #[cfg(target_os = "linux")]
        // SAFETY: plain syscall on our own child, a local siginfo.
        unsafe {
            let mut si: libc::siginfo_t = std::mem::zeroed();
            let r = libc::waitid(libc::P_PID, self.pid as libc::id_t, &mut si, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT);
            if r == 0 && si.si_pid() == self.pid as libc::pid_t {
                self.note_reaped();
            }
        }
    }
    /// The watcher, stood down and reaped on THIS thread (a reaper thread, after the child was
    /// reaped or killed); a second call, and the last owner's drop after it,
    /// do nothing.
    pub(crate) fn stand_down_watch(&self) {
        let w = self.watch().take();
        drop(w);
    }
    /// The watcher's slot (a poisoned lock still holds it: nothing in it can be half-changed).
    fn watch(&self) -> std::sync::MutexGuard<'_, Option<ParentWatch>> {
        self.watch.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    fn signal(&self, sig: libc::c_int) {
        // SAFETY: plain signal syscall on a pid we own and have not yet reaped.
        unsafe {
            libc::killpg(self.pid as libc::pid_t, sig);
        }
    }
}

/// `die_with_parent` (Linux): a small watcher process, `ferrum-ptywatch`, that kills the
/// terminal child's process group when this process dies.
///
/// `alacritty_terminal::tty` builds the child's `Command` itself (no `pre_exec` hook), so
/// nothing can run in the child before it execs; and a parent-death signal on the child
/// alone would not reach its group (a hangup-ignoring grandchild survives). Instead:
/// * a pidfd of the child is opened while the child is ours and unreaped (the pty thread
///   that reaps it has not started), so it names exactly this child;
/// * a pipe: this process keeps the write end (close-on-exec, so programs started later do
///   not hold it);
/// * the watcher is this process's own binary executed afresh (`/proc/self/exe`
///   [`crate::PTYWATCH_ARG`] `<child pid>`, entered through
///   [`crate::ptywatch_main_if_requested`] first thing in `main`), started with
///   `posix_spawn` (a vfork-style clone: no copy of this process's page tables, no fork
///   handlers, nothing of its memory kept): in its own session, every signal blocked, an
///   empty environment, the pipe's read end as fd 3 and the pidfd as fd 4, nothing else
///   (everything else here is close-on-exec, and the watcher closes any other fd it finds);
/// * the watcher blocks in `read()`: no timer, no wakeup. End of file means every write end
///   is closed: this process died (also by SIGKILL); it then sends SIGKILL to the child's
///   process group through the pidfd (`PIDFD_SIGNAL_PROCESS_GROUP`, Linux 6.9: the group is
///   named by the kernel's pid object, never by a number that could be reused; it also
///   reaches members left after the child itself exited) and exits. Before that group kill it
///   sends SIGKILL to every process of the child's SESSION ([`signal_session`]: a job-control
///   shell's `cmd &` runs in a group of its own, in the shell's session),
///   unless the byte `r` came first ([`ParentWatch::note_reaped`]: the child was reaped while
///   this process ran, so its session id may no longer name its session). KILL at once, no
///   grace: nobody is left to wait one out, and the group gets SIGKILL too. Any other byte on
///   the pipe ([`Drop`]: a normal close) makes it exit without signalling anything; [`Drop`]
///   then reaps it (at most a one-second wait, then SIGKILL through its pidfd).
///
/// Kernels before 6.9 (no group flag): the group is signalled by number only while the
/// child is still unreaped (checked through the pidfd just before): its number is then
/// still in use and cannot name another group, except if the child is reaped, its whole
/// group empties and the pid space wraps around within the microseconds between the check
/// and the signal. Kernels before 5.3 (no pidfd), no `/proc`, or a watcher that cannot be
/// started: the spawn fails.
#[cfg(target_os = "linux")]
struct ParentWatch {
    stand_down: std::os::fd::OwnedFd,
    /// The terminal child's own pidfd (opened while it was ours and unreaped, so it names
    /// exactly that process): the group it leads is signalled through it after a close
    /// ([`ChildControl::kill_group_left`]).
    child: std::os::fd::OwnedFd,
    /// The watcher (our child until [`Drop`] reaps it).
    pid: libc::pid_t,
    pidfd: std::os::fd::OwnedFd,
}

#[cfg(target_os = "linux")]
const PIDFD_SIGNAL_PROCESS_GROUP: libc::c_uint = 1 << 2;

/// The watcher's fds: the pipe's read end and the child's pidfd.
#[cfg(target_os = "linux")]
const WATCH_READ_FD: libc::c_int = 3;
#[cfg(target_os = "linux")]
const WATCH_PIDFD: libc::c_int = 4;

#[cfg(target_os = "linux")]
fn pidfd_open(pid: libc::pid_t) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    // SAFETY: plain syscall (the pidfd is close-on-exec); the fd is owned right below.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a fresh fd from the kernel, owned by nothing else.
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as libc::c_int) })
}

#[cfg(target_os = "linux")]
impl ParentWatch {
    fn start(child: u32) -> anyhow::Result<Option<ParentWatch>> {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        // the watcher is this binary run again: without the hook it would run its `main`
        if !crate::ptywatch_entered() {
            anyhow::bail!("die_with_parent: this program does not call ferrum_term::ptywatch_main_if_requested first in main");
        }
        let last = || std::io::Error::last_os_error();
        let child_pidfd = pidfd_open(child as libc::pid_t).map_err(|e| anyhow::anyhow!("die_with_parent: pidfd_open: {e}"))?;
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: plain syscall writing two fds into `fds`.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            anyhow::bail!("die_with_parent: pipe: {}", last());
        }
        // SAFETY: fresh fds from the kernel, each owned once.
        let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        // Copies above the target numbers, so the two dup2 actions cannot overwrite each
        // other's source, and a source is never already its target (dup2 to itself would
        // keep close-on-exec).
        let high = |fd: &OwnedFd| -> anyhow::Result<OwnedFd> {
            // SAFETY: plain fcntl; the new fd is owned right below.
            let n = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, WATCH_PIDFD + 1) };
            if n < 0 {
                anyhow::bail!("die_with_parent: fcntl: {}", last());
            }
            // SAFETY: a fresh fd from the kernel.
            Ok(unsafe { OwnedFd::from_raw_fd(n) })
        };
        let (read, watch_pidfd) = (high(&read)?, high(&child_pidfd)?);
        let pid_arg = std::ffi::CString::new(child.to_string()).expect("digits");
        let arg0 = c"ferrum-ptywatch";
        let hook = std::ffi::CString::new(crate::PTYWATCH_ARG).expect("no NUL");
        let argv = [arg0.as_ptr() as *mut libc::c_char, hook.as_ptr() as *mut _, pid_arg.as_ptr() as *mut _, std::ptr::null_mut()];
        let envp = [std::ptr::null_mut::<libc::c_char>()];
        let mut pid: libc::pid_t = 0;
        // SAFETY: the attribute and file-action objects are initialised before use and
        // destroyed after; every pointer passed lives until `posix_spawn` returns.
        let rc = unsafe {
            let mut fa: libc::posix_spawn_file_actions_t = std::mem::zeroed();
            let mut at: libc::posix_spawnattr_t = std::mem::zeroed();
            libc::posix_spawn_file_actions_init(&mut fa);
            libc::posix_spawnattr_init(&mut at);
            let mut all: libc::sigset_t = std::mem::zeroed();
            libc::sigfillset(&mut all);
            let mut rc = libc::posix_spawn_file_actions_adddup2(&mut fa, read.as_raw_fd(), WATCH_READ_FD);
            if rc == 0 {
                rc = libc::posix_spawn_file_actions_adddup2(&mut fa, watch_pidfd.as_raw_fd(), WATCH_PIDFD);
            }
            if rc == 0 {
                rc = libc::posix_spawnattr_setsigmask(&mut at, &all);
            }
            if rc == 0 {
                rc = libc::posix_spawnattr_setflags(&mut at, (libc::POSIX_SPAWN_SETSIGMASK as libc::c_short) | libc::POSIX_SPAWN_SETSID);
            }
            if rc == 0 {
                rc = libc::posix_spawn(&mut pid, c"/proc/self/exe".as_ptr(), &fa, &at, argv.as_ptr(), envp.as_ptr());
            }
            libc::posix_spawn_file_actions_destroy(&mut fa);
            libc::posix_spawnattr_destroy(&mut at);
            rc
        };
        if rc != 0 {
            anyhow::bail!("die_with_parent: cannot start the watcher: {}", std::io::Error::from_raw_os_error(rc));
        }
        // Our unreaped child: the pidfd names it.
        let pidfd = match pidfd_open(pid) {
            Ok(fd) => fd,
            Err(e) => {
                // SAFETY: plain signal / wait syscalls on our own unreaped child.
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                    libc::waitpid(pid, std::ptr::null_mut(), 0);
                }
                anyhow::bail!("die_with_parent: pidfd_open: {e}");
            }
        };
        Ok(Some(ParentWatch { stand_down: write, child: child_pidfd, pid, pidfd }))
    }

    /// The pty thread reaped the child: one byte `r` on the pipe (see [`ParentWatch`]).
    fn note_reaped(&self) {
        use std::os::fd::AsRawFd;
        // SAFETY: a one-byte write to a pipe we own (written once, `ChildControl::note_reaped`;
        // the pipe holds at most this byte and the stand-down byte: it cannot block).
        unsafe {
            libc::write(self.stand_down.as_raw_fd(), b"r".as_ptr().cast(), 1);
        }
    }

    /// `sig` to the terminal child's process group through the child's pidfd
    /// (`PIDFD_SIGNAL_PROCESS_GROUP`, Linux 6.9): `Some(true)` sent, `Some(false)` the group is
    /// empty, `None` the kernel has no group flag (or refused).
    fn group_signal(&self, sig: libc::c_int) -> Option<bool> {
        use std::os::fd::AsRawFd;
        // SAFETY: plain syscall on a pidfd we own; the group is the kernel's pid object of it.
        let rc = unsafe { libc::syscall(libc::SYS_pidfd_send_signal, self.child.as_raw_fd(), sig, std::ptr::null::<libc::siginfo_t>(), PIDFD_SIGNAL_PROCESS_GROUP) };
        match rc {
            0 => Some(true),
            _ if std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) => Some(false),
            _ => None,
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for ParentWatch {
    /// A normal close (after the child was reaped or killed): the watcher exits quietly and
    /// is reaped here (normally within microseconds; a stopped or stuck watcher is killed
    /// after a second).
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // SAFETY: a one-byte write to a pipe we own (cannot block: the pipe holds at most the
        // byte of `note_reaped`), a
        // poll on one valid pollfd, a signal through the watcher's pidfd, and a wait for our
        // own child (it cannot be reaped by anyone else).
        unsafe {
            libc::write(self.stand_down.as_raw_fd(), b"q".as_ptr().cast(), 1);
            let mut p = libc::pollfd { fd: self.pidfd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            let mut r;
            loop {
                r = libc::poll(&mut p, 1, 1000);
                if !(r < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR)) {
                    break;
                }
            }
            if r != 1 {
                libc::syscall(libc::SYS_pidfd_send_signal, self.pidfd.as_raw_fd(), libc::SIGKILL, std::ptr::null::<libc::siginfo_t>(), 0 as libc::c_uint);
            }
            while libc::waitpid(self.pid, std::ptr::null_mut(), 0) < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {}
        }
    }
}

/// The watcher's body (see [`ParentWatch`]); `pid_arg`: the terminal child's pid. Checks it
/// was started as `ParentWatch` starts it (fd 3 a pipe's read end, fd 4 a pidfd), otherwise
/// exits with status 2 and no output: run by hand it does nothing, and handed a pipe and a
/// pidfd of its caller's choosing it can only kill a group (and a session: this user's
/// processes only) its caller could kill itself. Reads no configuration and allocates
/// nothing; opens nothing until the spawning process is gone (then `/proc`, for the session:
/// [`signal_session`]). Never returns.
#[cfg(target_os = "linux")]
pub(crate) fn ptywatch_main(pid_arg: Option<std::ffi::OsString>) -> ! {
    use std::os::unix::ffi::OsStrExt;
    let child = pid_arg
        .as_deref()
        .and_then(|a| std::str::from_utf8(a.as_bytes()).ok())
        .and_then(|a| a.parse::<libc::pid_t>().ok())
        .filter(|p| *p > 1);
    // SAFETY (whole body): plain syscalls on fds this process holds and on locals.
    unsafe {
        let errno = || *libc::__errno_location();
        // Already blocked by the spawn; also when started some other way.
        let mut all: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        libc::sigprocmask(libc::SIG_SETMASK, &all, std::ptr::null_mut());
        let Some(child) = child else { libc::_exit(2) };
        let mut st: libc::stat = std::mem::zeroed();
        let is_pipe_reader = libc::fstat(WATCH_READ_FD, &mut st) == 0
            && st.st_mode & libc::S_IFMT == libc::S_IFIFO
            && libc::fcntl(WATCH_READ_FD, libc::F_GETFL) & libc::O_ACCMODE == libc::O_RDONLY;
        // A signal 0 through a pidfd: 0 (alive) or ESRCH (gone); EBADF for any other fd.
        let none = std::ptr::null::<libc::siginfo_t>();
        let is_pidfd = libc::syscall(libc::SYS_pidfd_send_signal, WATCH_PIDFD, 0, none, 0 as libc::c_uint) == 0 || errno() == libc::ESRCH;
        if !is_pipe_reader || !is_pidfd {
            libc::_exit(2);
        }
        // Hold exactly fds 3 and 4: also nothing a careless parent left open.
        for (a, b) in [(0, WATCH_READ_FD - 1), (WATCH_PIDFD + 1, libc::c_int::MAX)] {
            if libc::syscall(libc::SYS_close_range, a as libc::c_uint, b as libc::c_uint, 0 as libc::c_uint) != 0 {
                // before Linux 5.9: one by one, up to the hard fd limit
                let mut lim: libc::rlimit = std::mem::zeroed();
                let max = if libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) == 0 { lim.rlim_max.min(1 << 20) as libc::c_int } else { 1 << 20 };
                let mut fd = a;
                while fd <= b && fd < max {
                    libc::close(fd);
                    fd += 1;
                }
            }
        }
        if libc::getsid(0) != libc::getpid() {
            libc::setsid();
        }
        libc::prctl(libc::PR_SET_NAME, c"ferrum-ptywatch".as_ptr() as libc::c_ulong, 0, 0, 0);
        let mut byte = 0u8;
        let mut reaped = false;
        loop {
            let n = libc::read(WATCH_READ_FD, (&mut byte as *mut u8).cast(), 1);
            if n == 1 && byte == b'r' {
                reaped = true; // the child was reaped: its session id is not trusted any more
                continue;
            }
            if n == 1 {
                libc::_exit(0); // stand down
            }
            if n < 0 && errno() == libc::EINTR {
                continue;
            }
            break; // end of file: the spawning process is gone
        }
        // the shell's session first (its jobs in groups of their own), a few passes for what
        // was forked before a SIGKILL landed; then the group, as before
        if !reaped {
            for _ in 0..SESSION_PASSES {
                if signal_session(child, libc::SIGKILL) == 0 {
                    break;
                }
            }
        }
        if libc::syscall(libc::SYS_pidfd_send_signal, WATCH_PIDFD, libc::SIGKILL, none, PIDFD_SIGNAL_PROCESS_GROUP) != 0
            && errno() == libc::EINVAL
            && libc::syscall(libc::SYS_pidfd_send_signal, WATCH_PIDFD, 0, none, 0 as libc::c_uint) == 0
        {
            // before Linux 6.9: the child is unreaped, so its number still names its group
            libc::kill(-child, libc::SIGKILL);
        }
        libc::_exit(0)
    }
}

/// [`signal_session`] with SIGKILL: at most this many passes (a pass that signals nothing ends
/// them); each catches what a member forked before the previous pass's SIGKILL landed.
#[cfg(target_os = "linux")]
pub(crate) const SESSION_PASSES: usize = 4;

/// [`signal_session`]: at most this many `/proc` entries per pass (Linux's largest `pid_max`).
#[cfg(target_os = "linux")]
const MAX_PROC_ENTRIES: usize = 1 << 22;

/// The pid of a `/proc/<pid>/stat` line (`stat`; the file owned by `owner`) when that process
/// may be signalled as a member of session `sid`: its session (field 6) is `sid`, it belongs
/// to `uid` (this process's user), it is not pid 1 and not `me`. The command name (field 2)
/// may hold spaces and parentheses: the fields after it are read after the LAST `)`. Anything
/// malformed: `None`. Pure (no allocation): the watcher runs it.
#[cfg(target_os = "linux")]
pub(crate) fn session_member(stat: &[u8], owner: u32, sid: i32, uid: u32, me: i32) -> Option<i32> {
    fn dec(b: &[u8]) -> Option<i32> {
        if b.is_empty() || b.len() > 10 {
            return None;
        }
        let mut n: i32 = 0;
        for &c in b {
            if !c.is_ascii_digit() {
                return None;
            }
            n = n.checked_mul(10)?.checked_add((c - b'0') as i32)?;
        }
        Some(n)
    }
    let open = stat.iter().position(|&b| b == b'(')?;
    let close = stat.iter().rposition(|&b| b == b')')?;
    if close < open {
        return None;
    }
    let pid = dec(stat[..open].strip_suffix(b" ")?)?;
    // after the command: state (3), ppid (4), process group (5), session (6)
    let mut fields = stat[close + 1..].split(|&b| b == b' ').filter(|f| !f.is_empty());
    let session = dec(fields.nth(3)?)?;
    (sid > 1 && session == sid && owner == uid && pid > 1 && pid != me).then_some(pid)
}

/// `/proc/self` read `link`: is it `me` (digits exactly, `me` > 0)? Pure (no allocation).
#[cfg(target_os = "linux")]
pub(crate) fn proc_self_is(link: &[u8], me: i32) -> bool {
    if me <= 0 || link.is_empty() || link.len() > 10 || !link.iter().all(u8::is_ascii_digit) {
        return false;
    }
    link.iter().try_fold(0i32, |n, &c| n.checked_mul(10)?.checked_add((c - b'0') as i32)) == Some(me)
}

/// `sig` to every process in session `sid` ([`session_member`]: this user's, never pid 1 or
/// this process), found by one bounded pass over `/proc`; returns how many were signalled.
/// Each candidate is pinned by a pidfd and its `stat` read AGAIN after that: the signal goes
/// through the pidfd, so it reaches exactly the process whose session was checked (a pid
/// recycled between the reads names another process; the pidfd does not follow it). Pure
/// syscalls on the stack: no allocation (the watcher runs it). The caller vouches that `sid`
/// names the terminal child's session (see [`ChildControl::signal_session`] and the watcher).
#[cfg(target_os = "linux")]
fn signal_session(sid: libc::pid_t, sig: libc::c_int) -> usize {
    use std::os::fd::AsRawFd;
    /// The pid named by `/proc` entry `name` when it is a member to signal.
    unsafe fn member(proc_fd: libc::c_int, name: &[u8], sid: i32, uid: u32, me: i32) -> Option<i32> {
        let mut path = [0u8; 32];
        if name.is_empty() || name.len() > 16 {
            return None;
        }
        path[..name.len()].copy_from_slice(name);
        path[name.len()..name.len() + 6].copy_from_slice(b"/stat\0");
        // SAFETY: a NUL-terminated path in `path`; fd, stat and buffer are locals.
        unsafe {
            let fd = libc::openat(proc_fd, path.as_ptr().cast(), libc::O_RDONLY | libc::O_CLOEXEC);
            if fd < 0 {
                return None;
            }
            let mut st: libc::stat = std::mem::zeroed();
            let ok = libc::fstat(fd, &mut st) == 0;
            // the fields up to the session fit: a user process's command name is at most 15
            // bytes (a kernel worker's up to 63, escaped at most twice that)
            let mut buf = [0u8; 512];
            let n = libc::read(fd, buf.as_mut_ptr().cast(), buf.len());
            libc::close(fd);
            if !ok || n <= 0 {
                return None;
            }
            session_member(&buf[..n as usize], st.st_uid, sid, uid, me)
        }
    }
    let mut hits = 0;
    // SAFETY (whole body): plain syscalls on fds opened here and on stack buffers.
    unsafe {
        let (uid, me) = (libc::getuid(), libc::getpid());
        let proc_fd = libc::open(c"/proc".as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC);
        if proc_fd < 0 {
            return 0;
        }
        // (m-2) only a `/proc` of this process's own pid namespace: its
        // numbers are the ones the child's session id and the pidfds use (fail closed)
        let mut link = [0u8; 32];
        let n = libc::readlinkat(proc_fd, c"self".as_ptr(), link.as_mut_ptr().cast(), link.len());
        if n <= 0 || !proc_self_is(&link[..n as usize], me) {
            libc::close(proc_fd);
            return 0;
        }
        let mut buf = [0u64; 1024]; // 8 KiB, aligned for `linux_dirent64`
        let mut seen = 0usize;
        'pass: loop {
            let n = libc::syscall(libc::SYS_getdents64, proc_fd, buf.as_mut_ptr(), std::mem::size_of_val(&buf));
            if n <= 0 {
                break;
            }
            let bytes = std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), n as usize);
            let mut off = 0;
            // linux_dirent64: d_ino (8), d_off (8), d_reclen (2), d_type (1), d_name (NUL-ended)
            while off + 19 < bytes.len() {
                let reclen = u16::from_ne_bytes([bytes[off + 16], bytes[off + 17]]) as usize;
                if reclen < 20 || off + reclen > bytes.len() {
                    break 'pass;
                }
                let name = &bytes[off + 19..off + reclen];
                let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
                off += reclen;
                seen += 1;
                if seen > MAX_PROC_ENTRIES {
                    break 'pass;
                }
                let Some(pid) = member(proc_fd, name, sid, uid, me) else { continue };
                let Ok(pidfd) = pidfd_open(pid) else { continue };
                if member(proc_fd, name, sid, uid, me) == Some(pid)
                    && libc::syscall(libc::SYS_pidfd_send_signal, pidfd.as_raw_fd(), sig, std::ptr::null::<libc::siginfo_t>(), 0 as libc::c_uint) == 0
                {
                    hits += 1;
                }
            }
        }
        libc::close(proc_fd);
    }
    hits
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

/// Other Unix systems: no watcher; started by hand, exit with status 2 and no output.
#[cfg(not(target_os = "linux"))]
pub(crate) fn ptywatch_main(_pid_arg: Option<std::ffi::OsString>) -> ! {
    std::process::exit(2)
}

/// The program and arguments that start `shell` `args` through this binary's
/// [`env_exec_main`] ([`crate::TerminalConfig::env_remove`]): `remove`, then the names in
/// `keep` (what the spawn sets itself), then `argv0` when given ([`crate::ENV_EXEC_ARGV0`]),
/// then the program.
pub(crate) fn env_exec<'a>(shell: String, args: Vec<String>, remove: &[String], keep: impl Iterator<Item = &'a String>, argv0: Option<String>) -> anyhow::Result<(String, Vec<String>)> {
    if !crate::ptywatch_entered() {
        anyhow::bail!("env_remove: this program does not call ferrum_term::ptywatch_main_if_requested first in main");
    }
    // Linux: resolved in the forked child, so it is this binary even if the file was replaced.
    let exe = match cfg!(target_os = "linux") {
        true => "/proc/self/exe".to_string(),
        false => std::env::current_exe()?.into_os_string().into_string().map_err(|_| anyhow::anyhow!("env_remove: this program's path is not UTF-8"))?,
    };
    let keep: Vec<&String> = keep.collect();
    let marker = if argv0.is_some() { crate::ENV_EXEC_ARGV0 } else { crate::ENV_EXEC_ARG };
    let mut a = vec![marker.to_string(), remove.len().to_string()];
    a.extend(remove.iter().cloned());
    a.push(keep.len().to_string());
    a.extend(keep.into_iter().cloned());
    a.extend(argv0);
    a.push(shell);
    a.extend(args);
    Ok((exe, a))
}

/// `name` matches `pattern` of [`crate::TerminalConfig::env_remove`]: ASCII case ignored, a
/// trailing `*` a prefix.
pub(crate) fn env_name_matches(name: &[u8], pattern: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(p) => name.len() >= p.len() && name[..p.len()].eq_ignore_ascii_case(p.as_bytes()),
        None => name.eq_ignore_ascii_case(pattern.as_bytes()),
    }
}

/// `<exe>` [`crate::ENV_EXEC_ARG`] `<n> <pattern>... <k> <kept>... <program> <args>...`:
/// every inherited name that matches a pattern and is not kept is left out of the
/// environment, and the program is executed in this process's place (no shell, no `PATH`
/// change). Status 2 for a malformed call, 127 when the program cannot be executed (the
/// message names no variable and no value). `with_argv0` ([`crate::ENV_EXEC_ARGV0`]): the
/// program's `argv[0]` comes before it.
pub(crate) fn env_exec_main(mut args: std::env::ArgsOs, with_argv0: bool) -> ! {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::process::CommandExt;
    fn list(args: &mut std::env::ArgsOs) -> Option<Vec<std::ffi::OsString>> {
        let n: usize = args.next()?.to_str()?.parse().ok()?;
        (0..n).map(|_| args.next()).collect()
    }
    let Some(remove) = list(&mut args) else { std::process::exit(2) };
    let Some(keep) = list(&mut args) else { std::process::exit(2) };
    let argv0 = match with_argv0 {
        true => match args.next() {
            Some(a) => Some(a),
            None => std::process::exit(2),
        },
        false => None,
    };
    let Some(program) = args.next() else { std::process::exit(2) };
    let mut cmd = std::process::Command::new(&program);
    if let Some(a) = argv0 {
        cmd.arg0(a);
    }
    cmd.args(args);
    for (name, _) in std::env::vars_os() {
        let hit = remove.iter().any(|p| p.to_str().is_some_and(|p| env_name_matches(name.as_bytes(), p)));
        if hit && !keep.contains(&name) {
            cmd.env_remove(&name);
        }
    }
    let e = cmd.exec();
    // (Sentence case; the io error only: no name, path or value of the environment.)
    eprintln!("Cannot start the program: {e}");
    std::process::exit(127)
}

/// OSC 7 path bytes (percent-decoded) -> path.
pub(crate) fn path_from_url_path(bytes: Vec<u8>) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

#[cfg(all(test, target_os = "linux"))]
mod session_tests {
    use super::session_member;

    const UID: u32 = 1000;
    const ME: i32 = 777;

    /// The selection of a session's members from `/proc/<pid>/stat` lines:
    /// field 6 after the LAST `)` (a command name may hold spaces and parentheses), only this
    /// user's processes, never pid 1, never this process, nothing from a malformed line.
    #[test]
    fn the_session_scan_selects_only_this_users_members_of_the_session() {
        let pick = |line: &str, owner: u32, sid: i32| session_member(line.as_bytes(), owner, sid, UID, ME);
        // a job in a group of its own (5001), in session 4200
        assert_eq!(pick("5001 (sleep) S 4200 5001 4200 34816 5001 4194304 0 0", UID, 4200), Some(5001));
        // the leader itself
        assert_eq!(pick("4200 (sh) S 4100 4200 4200 34816 4200 4194560 0 0", UID, 4200), Some(4200));
        // a command name with ") (" and spaces in it
        assert_eq!(pick("5002 (a) (b c) S 4200 5002 4200 34816 5002 0 0", UID, 4200), Some(5002));
        // a command name that looks like the fields: the real session is after the last `)`
        let tricky = "5003 (x) S 1 1 4200 () R 1 5003 999 34816 5003 0";
        assert_eq!(pick(tricky, UID, 4200), None, "read before the last `)`");
        assert_eq!(pick(tricky, UID, 999), Some(5003));
        // another session, another user, pid 1, this process
        assert_eq!(pick("5004 (sleep) S 4200 5004 4300 0 -1 0", UID, 4200), None);
        assert_eq!(pick("5005 (sudo) S 4200 5005 4200 0 -1 0", 0, 4200), None, "another user");
        assert_eq!(pick("1 (init) S 0 1 4200 0 -1 0", UID, 4200), None, "pid 1");
        assert_eq!(pick(&format!("{ME} (ferrum-ptywatch) S 1 {ME} 4200 0 -1 0"), UID, 4200), None, "this process");
        // a session id of 0 or 1 is never ours (kernel threads, init)
        assert_eq!(pick("5006 (kworker) I 2 0 0 0 -1 0", UID, 0), None);
        assert_eq!(pick("5007 (x) S 1 1 1 0 -1 0", UID, 1), None);
        // malformed: no parentheses, no pid, short, not digits, overflow
        for bad in ["5008 sleep S 4200 5008 4200", "(sleep) S 4200 5009 4200", "5010 (sleep) S 4200", "5011 (sleep) S 4200 5011 42x0 0", "5012x (sleep) S 1 1 4200 0", "99999999999 (s) S 1 1 4200 0", ""] {
            assert_eq!(pick(bad, UID, 4200), None, "{bad:?}");
        }
        // a truncated read past the session field still parses
        assert_eq!(pick("5013 (sleep) S 4200 5013 4200", UID, 4200), Some(5013));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod proc_ns_tests {
    use super::proc_self_is;

    /// (m-2) `/proc` is of this process's pid namespace only when its `self`
    /// link reads as this process's own pid: digits exactly, nothing else.
    #[test]
    fn proc_is_trusted_only_when_its_self_link_is_this_pid() {
        assert!(proc_self_is(b"4242", 4242));
        assert!(!proc_self_is(b"4243", 4242), "another namespace's numbering");
        assert!(!proc_self_is(b"1", 4242));
        for bad in [&b""[..], b"4242/", b" 4242", b"42x42", b"-4242", b"99999999999"] {
            assert!(!proc_self_is(bad, 4242), "{bad:?}");
        }
        assert!(!proc_self_is(b"0", 0), "never pid 0");
    }
}
