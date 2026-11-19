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
}

impl ChildControl {
    pub(crate) fn new(pty: &tty::Pty) -> ChildControl {
        ChildControl { pid: pty.child().id() }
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

/// OSC 7 path bytes (percent-decoded) -> path.
pub(crate) fn path_from_url_path(bytes: Vec<u8>) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}
