//! Windows ConPTY specifics (see `sys/mod.rs`). The pseudoconsole itself, its pipes and
//! the child-exit watcher are `alacritty_terminal::tty::windows`; this adds process-tree
//! containment (a Job Object), safe command-line construction and the default shell.

use std::path::PathBuf;
use std::process::ExitStatus;
use std::sync::Arc;

use alacritty_terminal::event_loop::Msg;
use alacritty_terminal::tty;
use ferrum_platform::process::ProcessTree;
use polling::Poller;

use crate::pty_loop::LoopSender;

pub(crate) const PTY_READ_WRITE_TOKEN: usize = tty::PTY_READ_WRITE_TOKEN;
pub(crate) const PTY_CHILD_EVENT_TOKEN: usize = tty::PTY_CHILD_EVENT_TOKEN;

/// The ConPTY output reader is a pipe pumped by a helper thread: a read of 0 bytes means
/// "nothing buffered yet", never end of file (exit is reported by the child watcher).
pub(crate) const READ_ZERO_IS_EOF: bool = false;

pub(crate) fn is_hangup_error(err: &std::io::Error) -> bool {
    // ERROR_BROKEN_PIPE (109): the pseudoconsole's output side closed.
    err.raw_os_error() == Some(109)
}

/// Drop the output reader's poller interest; the child watcher stays registered.
pub(crate) fn stop_reading(pty: &mut tty::Pty, _poll: &Arc<Poller>) {
    use alacritty_terminal::tty::EventedReadWrite;
    pty.reader().deregister();
}

pub(crate) fn exit_code(status: ExitStatus) -> Option<i32> {
    status.code()
}

/// PowerShell 7, then Windows PowerShell, then `cmd.exe` (absolute paths, `PATH` entries
/// that are absolute only).
pub(crate) fn default_shell() -> anyhow::Result<(String, Vec<String>)> {
    let c = ferrum_platform::shell::select_here(&ferrum_platform::shell::Settings::default(), &[]).map_err(anyhow::Error::msg)?;
    Ok((c.program, c.args))
}

/// Build the ConPTY options. `CreateProcessW` gets one command line and no application
/// name, so the program path is always quoted (an unquoted `C:\Program Files\...` would
/// first try `C:\Program.exe`) and must be absolute (a bare name would be searched in the
/// current and application directories first). Batch files run as
/// `cmd.exe /d /s /c ""x.cmd" "arg"..."` with arguments cmd.exe cannot pass literally
/// refused ([`ferrum_platform::quote::batch_command_line`]); other programs get MSVC CRT
/// quoting.
pub(crate) fn pty_options(
    shell: String,
    args: Vec<String>,
    cwd: Option<PathBuf>,
    env: std::collections::HashMap<String, String>,
) -> anyhow::Result<tty::Options> {
    use ferrum_platform::{program, quote, winpath};
    let shell = if winpath::parse(&shell).is_absolute() {
        shell
    } else {
        program::resolve_here(&shell, None, &[]).map_err(anyhow::Error::msg)?.to_string_lossy().into_owned()
    };
    if let Some(why) = winpath::io_refusal(&shell) {
        anyhow::bail!("{why}");
    }
    let (program, args, escape_args) = if program::is_batch(&shell) {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let cmd = winpath::join(&root, r"System32\cmd.exe");
        let line = quote::batch_command_line(&shell, &args).map_err(anyhow::Error::msg)?;
        (quote::program(&cmd).map_err(anyhow::Error::msg)?, vec![line], false)
    } else {
        (quote::program(&shell).map_err(anyhow::Error::msg)?, args, true)
    };
    Ok(tty::Options {
        shell: Some(tty::Shell::new(program, args)),
        working_directory: cwd,
        drain_on_exit: true,
        env,
        escape_args,
    })
}

/// What the pty thread's owner needs to stop the shell: its pid and its Job Object.
pub(crate) struct ChildControl {
    pid: u32,
    tree: ProcessTree,
}

impl ChildControl {
    /// `die_with_parent` needs nothing here: every terminal's tree is in a Job Object with
    /// kill-on-close, which ends it when Ferrum dies.
    pub(crate) fn new(pty: &tty::Pty, _die_with_parent: bool) -> anyhow::Result<ChildControl> {
        let w = pty.child_watcher();
        // The watcher owns the process handle until the pty is dropped; the job takes its
        // own reference to the process during assignment.
        let tree = ProcessTree::attach_raw(w.raw_handle());
        Ok(ChildControl { pid: w.pid().map_or(0, |p| p.get()), tree })
    }
    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }
    /// Close the pseudoconsole: the pty thread stops and drops the ConPTY, which sends
    /// `CTRL_CLOSE_EVENT` to every attached process (the Windows hangup).
    pub(crate) fn hangup(&self, sender: &LoopSender) {
        sender.send(Msg::Shutdown);
    }
    /// Nothing to do after a close: the Job Object ends the whole tree (see the Unix one).
    pub(crate) fn group_left(&self) -> Option<bool> {
        None
    }
    /// See [`ChildControl::group_left`]: a no-op here.
    pub(crate) fn kill_group_left(&self) {}
    /// No watcher process here (the Job Object): a no-op (see the Unix one).
    pub(crate) fn stand_down_watch(&self) {}
    /// The Job Object ends the whole tree: nothing to find by session (see the Unix one).
    pub(crate) fn signal_session(&self, _sig: i32) -> usize {
        0
    }
    /// No watcher process here: a no-op (see the Unix one).
    pub(crate) fn note_reaped(&self) {}
    /// No watcher process here: a no-op (see the Unix one).
    pub(crate) fn note_if_exited(&self) {}
    /// Terminate the shell and everything it started (the job). Without a job (creation
    /// failed) the console close still ends attached processes.
    pub(crate) fn kill(&self) {
        if !self.tree.kill() {
            log::warn!("terminal {}: no job object to terminate; relying on the console close", self.pid);
        }
    }
}

/// No watcher on Windows (the Job Object does its work): started by hand, exit with
/// status 2 and no output.
pub(crate) fn ptywatch_main(_pid_arg: Option<std::ffi::OsString>) -> ! {
    std::process::exit(2)
}

/// [`crate::TerminalConfig::env_remove`] is not built on Windows: the spawn fails, so
/// nothing starts with the names it should not have.
pub(crate) fn env_exec<'a>(_shell: String, _args: Vec<String>, _remove: &[String], _keep: impl Iterator<Item = &'a String>, _argv0: Option<String>) -> anyhow::Result<(String, Vec<String>)> {
    anyhow::bail!("env_remove is not supported on Windows")
}

/// Started by hand on Windows: exit with status 2 and no output.
pub(crate) fn env_exec_main(_args: std::env::ArgsOs, _argv0: bool) -> ! {
    std::process::exit(2)
}

/// OSC 7 path bytes (percent-decoded, `/C:/x`) -> `C:\x`.
pub(crate) fn path_from_url_path(bytes: Vec<u8>) -> Option<PathBuf> {
    super::windows_path_from_url_path(&bytes).map(PathBuf::from)
}
