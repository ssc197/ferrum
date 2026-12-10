//! The SSH transport of a collaboration session.
//!
//! * **Guest side** ([`SshRoute`]): the system `ssh` runs `-W 127.0.0.1:<port> -- <dest>`
//!   (the argv of `ferrum_remote::launcher::ssh_stdio_args`, with the launcher's options,
//!   `BatchMode=yes` and the control master a terminal sign-in left). The child's stdout /
//!   stdin are the stream: everything from the preamble of 9.2 up is unchanged, so the ssh
//!   server sees Noise ciphertext only. The end of the ssh process is the disconnect. Ferrum
//!   never handles ssh credentials: when ssh needs the user, the join fails with
//!   [`super::dialer::JoinError::SshSignIn`] and the app runs the sign-in in its terminal
//!   .
//! * **Host side, through a common server** ([`ReverseForward`]): `ssh -N -R
//!   127.0.0.1:0:127.0.0.1:<port> -- <dest>` as a supervised child; the port the server
//!   allocated is read from ssh's "Allocated port <n> for remote forward" line and goes into
//!   the invite link. The session's end kills the child.
//!
//! Threads block in reads (ssh's stderr, the stream); nothing has a timer.

use crate::Waker;
use ferrum_remote::launcher::{self, SshMode};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};

/// The most of ssh's stderr kept (its diagnostics, for the failure message).
const STDERR_MAX: usize = 64 * 1024;
/// Options of the terminal sign-in before the launcher's own: nothing is forwarded.
/// ssh's `ConnectTimeout` (30 s, `launcher::ssh_stdio_args`) plus the handshake's 5 s.
pub const SSH_HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(35);
pub const SIGN_IN_OPTIONS: [&str; 6] = ["-o", "ForwardAgent=no", "-o", "ForwardX11=no", "-o", "ClearAllForwardings=yes"];

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How a guest reaches the host through ssh.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshRoute {
    pub dest: String,
    /// The host's port on `dest`'s loopback (the link's `p`).
    pub port: u16,
    pub program: PathBuf,
    /// Everything after the program.
    pub args: Vec<OsString>,
    /// From the start of ssh to the host's answer to the handshake (ssh's own `ConnectTimeout`
    /// plus 5 s): past it ssh is ended and the attempt fails.
    pub handshake_timeout: std::time::Duration,
}

impl SshRoute {
    /// The route by Ferrum's program policy (`launcher::resolve_ssh`) and the launcher's
    /// control path. Refuses a destination `launcher::valid_ssh_destination` refuses.
    pub fn new(dest: &str, port: u16) -> Result<SshRoute, String> {
        if !launcher::valid_ssh_destination(dest) {
            return Err(format!("'{dest}' is not a host name Ferrum passes to ssh"));
        }
        let prog = launcher::resolve_ssh()?;
        let control = launcher::control_path();
        let mut args = prog.pre.clone();
        args.extend(launcher::ssh_stdio_args(dest, control.as_deref(), SshMode::Batch, port));
        Ok(SshRoute { dest: dest.to_string(), port, program: prog.exec, args, handshake_timeout: SSH_HANDSHAKE_TIMEOUT })
    }

    /// The terminal sign-in's command (program, arguments): the same destination without
    /// `BatchMode`, as the control master later joins reuse.
    pub fn sign_in_command(&self) -> Result<(String, Vec<String>), String> {
        let prog = launcher::resolve_ssh()?;
        let control = launcher::control_path();
        let msg = format!("echo 'Ferrum: signed in to {}. This terminal closes by itself.'", self.dest);
        let mut args: Vec<String> = prog.pre.iter().map(|a| a.to_string_lossy().into_owned()).collect();
        // First on the command line, so they win over the user's ssh config: the sign-in
        // forwards nothing to a destination a link named.
        args.extend(SIGN_IN_OPTIONS.iter().map(|s| s.to_string()));
        args.extend(launcher::ssh_args(&self.dest, control.as_deref(), SshMode::Interactive, Some(&msg)).iter().map(|a| a.to_string_lossy().into_owned()));
        Ok((prog.exec.display().to_string(), args))
    }
}

/// ssh's stdout and stdin as one stream (the handshake reads and writes it).
pub struct Duplex {
    pub r: ChildStdout,
    pub w: ChildStdin,
}

impl Read for Duplex {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.r.read(buf)
    }
}

impl Write for Duplex {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.w.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }
}

/// A running `ssh -W`: the child and what it wrote on stderr.
pub struct Tunnel {
    child: Arc<Mutex<Option<Child>>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_done: Option<std::thread::JoinHandle<()>>,
}

impl Tunnel {
    /// Start ssh; returns the tunnel and the stream.
    pub fn spawn(route: &SshRoute) -> io::Result<(Tunnel, Duplex)> {
        let mut c = Command::new(&route.program);
        c.args(&route.args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).current_dir(ferrum_platform::cli::neutral_dir());
        let mut child = c.spawn()?;
        let (Some(w), Some(r), Some(mut e)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("ssh's pipes are missing"));
        };
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let buf = stderr.clone();
        let stderr_done = std::thread::Builder::new()
            .name("collab-ssh-err".into())
            .spawn(move || {
                let mut chunk = [0u8; 4096];
                while let Ok(n) = e.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    let mut b = lock(&buf);
                    let room = STDERR_MAX.saturating_sub(b.len());
                    b.extend_from_slice(&chunk[..n.min(room)]);
                }
            })
            .ok();
        log::info!("collab: ssh -W to {} (port {}) started", route.dest, route.port);
        Ok((Tunnel { child: Arc::new(Mutex::new(Some(child))), stderr, stderr_done }, Duplex { r, w }))
    }

    /// Ends the ssh process (and reaps it): the stream's end in both directions.
    pub fn killer(&self) -> Arc<dyn Fn() + Send + Sync> {
        let child = self.child.clone();
        Arc::new(move || {
            if let Some(mut c) = lock(&child).take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        })
    }

    /// Stop ssh without reaping (cancel from another thread: the joining thread reaps).
    pub fn interrupt(&self) -> Arc<dyn Fn() + Send + Sync> {
        let child = self.child.clone();
        Arc::new(move || {
            if let Some(c) = lock(&child).as_mut() {
                let _ = c.kill();
            }
        })
    }

    /// The stream failed before admission: how ssh ended (it is waited for; its stderr is
    /// read to the end). `None` when ssh was still running (it is killed): the failure was
    /// the host's, not ssh's.
    pub fn outcome(mut self) -> Option<(Option<i32>, String)> {
        let child = lock(&self.child).take();
        let mut child = child?;
        // The stream ended, so ssh is ending: give it a moment to exit by itself.
        let mut status = None;
        for _ in 0..100 {
            match child.try_wait() {
                Ok(Some(s)) => {
                    status = Some(s);
                    break;
                }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
                Err(_) => break,
            }
        }
        let ran = status.is_none();
        if ran {
            let _ = child.kill();
            status = child.wait().ok();
        }
        if let Some(h) = self.stderr_done.take() {
            let _ = h.join();
        }
        let err = String::from_utf8_lossy(&lock(&self.stderr)).into_owned();
        if ran {
            return None;
        }
        Some((status.and_then(|s| s.code()), err))
    }
}

/// What a [`ReverseForward`] reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForwardEvent {
    /// The server allocated this port on its loopback: put it into the link.
    Ready(u16),
    /// ssh ended (before or after `Ready`) with this reason.
    Ended(String),
}

struct FwdShared {
    events: Mutex<VecDeque<ForwardEvent>>,
    child: Mutex<Option<Child>>,
    waker: Waker,
}

/// The host's `ssh -N -R` meeting point, supervised: dropping it ends ssh.
pub struct ReverseForward {
    sh: Arc<FwdShared>,
    pub dest: String,
}

impl ReverseForward {
    /// Start `ssh <options> -N -R 127.0.0.1:0:127.0.0.1:<port> -- <dest>`; `Ready` follows
    /// once ssh printed the allocated port.
    pub fn start(dest: &str, port: u16, waker: Waker) -> Result<ReverseForward, String> {
        if !launcher::valid_ssh_destination(dest) {
            return Err(format!("'{dest}' is not a host name Ferrum passes to ssh"));
        }
        let prog = launcher::resolve_ssh()?;
        let mut c = Command::new(&prog.exec);
        c.args(&prog.pre).args(launcher::ssh_reverse_args(dest, port)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).current_dir(ferrum_platform::cli::neutral_dir());
        let mut child = c.spawn().map_err(|e| format!("ssh: {e}"))?;
        let Some(mut err) = child.stderr.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("ssh's stderr is missing".into());
        };
        let sh = Arc::new(FwdShared { events: Mutex::new(VecDeque::new()), child: Mutex::new(Some(child)), waker });
        let sh2 = sh.clone();
        let d = dest.to_string();
        std::thread::Builder::new()
            .name("collab-ssh-fwd".into())
            .spawn(move || {
                let mut pending = Vec::new();
                let mut last = String::new();
                let mut ready = false;
                let mut chunk = [0u8; 1024];
                let push = |e: ForwardEvent| {
                    lock(&sh2.events).push_back(e);
                    (sh2.waker)();
                };
                while let Ok(n) = err.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    pending.extend_from_slice(&chunk[..n]);
                    while let Some(i) = pending.iter().position(|b| *b == b'\n') {
                        let line: Vec<u8> = pending.drain(..=i).collect();
                        let line = String::from_utf8_lossy(&line).trim().to_string();
                        if line.is_empty() {
                            continue;
                        }
                        if !ready && let Some(p) = launcher::parse_allocated_port(&line, port) {
                            ready = true;
                            log::info!("collab: ssh -R on {d}: port {p} allocated");
                            push(ForwardEvent::Ready(p));
                        } else {
                            last = line.chars().take(300).collect();
                        }
                    }
                    if pending.len() > 4096 {
                        pending.clear();
                    }
                }
                let status = lock(&sh2.child).take().and_then(|mut c| c.wait().ok());
                let why = if last.is_empty() { format!("ssh ended ({})", status.map(|s| s.to_string()).unwrap_or_else(|| "stopped".into())) } else { last };
                log::info!("collab: ssh -R on {d} ended: {why}");
                push(ForwardEvent::Ended(why));
            })
            .map_err(|e| format!("cannot start a thread: {e}"))?;
        Ok(ReverseForward { sh, dest: dest.to_string() })
    }

    pub fn poll(&self) -> Vec<ForwardEvent> {
        lock(&self.sh.events).drain(..).collect()
    }

    /// The ssh process id (tests).
    pub fn pid(&self) -> Option<u32> {
        lock(&self.sh.child).as_ref().map(Child::id)
    }
}

impl Drop for ReverseForward {
    fn drop(&mut self) {
        // Ending the child closes its stderr: the supervising thread reaps it and ends.
        if let Some(c) = lock(&self.sh.child).as_mut() {
            let _ = c.kill();
        }
    }
}
