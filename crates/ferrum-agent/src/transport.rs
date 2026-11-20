//! Transports and agent process supervision.
//!
//! The connection only needs a byte stream pair ([`Transport`]): a local child process
//! today ([`spawn_local`]), the agent running on the WSL side behind `ferrum-server` later
//! (the server spawns it and relays its stdio over the existing channel: same framing,
//! same [`Transport`], a remote [`Supervisor`]), or in-memory pipes in tests.
//!
//! Local supervision follows the lessons of `ferrum-lsp/src/client.rs`:
//! * the agent leads its own process group (Unix) / sits in a Job Object with
//!   kill-on-close (Windows), so the whole tree (Node adapter, the CLI it starts, the
//!   commands that runs) dies with it;
//! * exit is detected by a waiter that blocks in the OS (`waitid(WNOWAIT)` / a process
//!   handle), never by polling, and never reaps;
//! * the group is signalled ONLY while the exited child is still an unreaped zombie (its
//!   pid and group id cannot be recycled then), THEN reaped; nothing signals a pid or a
//!   group after the reap; leftover descendants are killed only identity-checked (pid AND
//!   start time).

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use ferrum_platform::process::{ProcId, ProcessTree, TreeUsage};

use crate::util::lock;

/// How the agent process ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExitInfo {
    pub code: Option<i32>,
    /// Unix signal number.
    pub signal: Option<i32>,
}

/// Process control behind a transport.
pub trait Supervisor: Send + Sync {
    /// Block until the process has exited. Must not reap (Unix: the zombie stays until
    /// [`Supervisor::reap`]).
    fn wait_exit(&self);
    /// Collect the exit status, killing what is left of the tree first (see module docs).
    /// Idempotent.
    fn reap(&self) -> ExitInfo;
    /// Kill the process tree now (safe to call at any time, also after the reap).
    fn kill(&self);
    /// The process id (diagnostics only).
    fn pid(&self) -> Option<u32>;
    /// Memory / CPU of the whole tree, if measurable.
    fn sample_usage(&self) -> Option<TreeUsage> {
        None
    }
    /// Windows: cap the job's memory (OS-enforced). False where unsupported.
    fn set_memory_limit(&self, _bytes: u64) -> bool {
        false
    }
}

/// A connected byte stream to an agent.
pub struct Transport {
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
    /// The agent's log stream (stderr), drained and logged line by line.
    pub stderr: Option<Box<dyn Read + Send>>,
    /// `None` for transports without a process (in-memory pipes): exit = reader EOF.
    pub supervisor: Option<Arc<dyn Supervisor>>,
}

/// Where the agent runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpawnTarget {
    /// A child process of this editor.
    Local,
    /// On a remote host (WSL distro) through `ferrum-server`, in that host's login
    /// environment. Not implemented yet: the spec is carried so the app can
    Remote { host: String },
}

/// The agent's environment.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct EnvSpec {
    /// Start from the user's environment (local: this process's; remote: the login
    /// environment of the remote user). Always true for the built-in agents: they find
    /// their own login state through it.
    pub inherit: bool,
    pub set: Vec<(OsString, OsString)>,
    pub remove: Vec<OsString>,
}

/// Everything needed to start an agent. `program` is an ABSOLUTE path resolved outside
/// every workspace folder (see [`crate::registry::resolve_program`]); `args` are fixed
/// argv entries; no shell is ever involved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpawnSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: EnvSpec,
    /// Working directory of the process (the session's `cwd` is sent separately).
    pub cwd: PathBuf,
    pub target: SpawnTarget,
}

/// Start a local agent process.
pub fn spawn_local(spec: &SpawnSpec) -> Result<Transport> {
    if spec.target != SpawnTarget::Local {
        return Err(anyhow!("remote agents are not supported in this build"));
    }
    if !spec.program.is_absolute() {
        return Err(anyhow!("agent program must be an absolute path: {}", spec.program.display()));
    }
    if !spec.cwd.is_dir() {
        return Err(anyhow!("agent working directory is not a directory: {}", spec.cwd.display()));
    }
    let mut cmd = Command::new(&spec.program);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    if !spec.env.inherit {
        cmd.env_clear();
    }
    for k in &spec.env.remove {
        cmd.env_remove(k);
    }
    for (k, v) in &spec.env.set {
        cmd.env(k, v);
    }
    cmd.args(&spec.args).current_dir(&spec.cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let (mut child, tree) = ferrum_platform::process::spawn_contained(&mut cmd)
        .with_context(|| format!("failed to start agent `{}`", spec.program.display()))?;
    let pid = child.id();
    let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
        tree.kill();
        let _ = child.kill();
        let _ = child.wait();
        return Err(anyhow!("agent stdio unavailable"));
    };
    let exit_wait = ExitWait::new(&child);
    let sup = Arc::new(LocalChild {
        start_time: ferrum_platform::process::process_start_time(pid),
        child: Mutex::new(Some(child)),
        pid,
        group: cfg!(unix),
        tree,
        members: Mutex::new(Vec::new()),
        exit_wait,
        status: Mutex::new(None),
        trace: Mutex::new(Vec::new()),
    });
    Ok(Transport { reader: Box::new(stdout), writer: Box::new(stdin), stderr: Some(Box::new(stderr)), supervisor: Some(sup) })
}

/// A local agent child process.
pub struct LocalChild {
    child: Mutex<Option<Child>>,
    pid: u32,
    group: bool,
    start_time: Option<u64>,
    tree: ProcessTree,
    members: Mutex<Vec<ProcId>>,
    exit_wait: ExitWait,
    status: Mutex<Option<ExitInfo>>,
    /// Order of the exit steps ("group-kill", "reaped"), for tests.
    trace: Mutex<Vec<&'static str>>,
}

impl LocalChild {
    /// The steps the exit path took, in order. For tests.
    pub fn exit_trace(&self) -> Vec<&'static str> {
        lock(&self.trace).clone()
    }

    fn refresh_members(&self) {
        if let Some(s) = ferrum_platform::process::sample_tree(self.pid) {
            let mut m = lock(&self.members);
            for p in s.members {
                if !m.contains(&p) {
                    m.push(p);
                }
            }
        }
    }

    /// Kill the group while the exited child is still an unreaped zombie (caller holds
    /// the `child` lock and has not reaped).
    fn kill_group_while_pinned(&self) {
        lock(&self.trace).push("group-kill");
        #[cfg(unix)]
        if self.group {
            // SAFETY: `self.pid` is our own unreaped child, so no other process can own
            // that pid or its process-group id.
            unsafe {
                libc::kill(-(self.pid as libc::pid_t), libc::SIGKILL);
            }
        }
        self.refresh_members();
        ferrum_platform::process::kill_members(&lock(&self.members));
    }
}

fn exit_info(s: std::process::ExitStatus) -> ExitInfo {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        ExitInfo { code: s.code(), signal: s.signal() }
    }
    #[cfg(not(unix))]
    {
        ExitInfo { code: s.code(), signal: None }
    }
}

impl Supervisor for LocalChild {
    fn wait_exit(&self) {
        wait_for_exit(&self.exit_wait, self);
    }

    fn reap(&self) -> ExitInfo {
        if let Some(s) = *lock(&self.status) {
            return s;
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut info = ExitInfo::default();
        let mut group_killed = false;
        loop {
            let mut g = lock(&self.child);
            let Some(c) = g.as_mut() else { break };
            if !group_killed && child_has_exited(self.pid) {
                group_killed = true;
                self.kill_group_while_pinned();
            }
            // Unix: never reap before the group kill (see ferrum-lsp: try_wait could reap a
            // fresh zombie and leave the group alive with a free id).
            let may_reap = group_killed || !cfg!(unix);
            let waited = if may_reap { c.try_wait() } else { Ok(None) };
            match waited {
                Ok(Some(st)) => {
                    lock(&self.trace).push("reaped");
                    info = exit_info(st);
                    *g = None;
                    break;
                }
                Ok(None) if Instant::now() < deadline => {
                    drop(g);
                    std::thread::sleep(Duration::from_millis(5));
                }
                _ => {
                    self.tree.kill();
                    self.refresh_members();
                    ferrum_platform::process::kill_tree(self.pid, self.group);
                    ferrum_platform::process::kill_members(&lock(&self.members));
                    let _ = c.kill();
                    info = c.wait().map(exit_info).unwrap_or_default();
                    lock(&self.trace).push("reaped");
                    *g = None;
                    break;
                }
            }
        }
        // Descendants that outlived it: identity-checked only (the group id may be free now).
        ferrum_platform::process::kill_members(&lock(&self.members));
        *lock(&self.status) = Some(info);
        info
    }

    fn kill(&self) {
        self.tree.kill();
        let mut g = lock(&self.child);
        if let Some(c) = g.as_mut() {
            // `g` still holds the child: not reaped, its pid / group are still ours.
            self.refresh_members();
            ferrum_platform::process::kill_tree(self.pid, self.group);
            ferrum_platform::process::kill_members(&lock(&self.members));
            let _ = c.kill();
        } else {
            drop(g);
            ferrum_platform::process::kill_members(&lock(&self.members));
        }
    }

    fn pid(&self) -> Option<u32> {
        Some(self.pid)
    }

    fn sample_usage(&self) -> Option<TreeUsage> {
        if lock(&self.status).is_some() {
            return None; // reaped: the pid may be recycled
        }
        let opts = ferrum_platform::process::SampleOptions { expect_start: self.start_time, ..Default::default() };
        let s = self.tree.sample_with(self.pid, &opts).or_else(|| ferrum_platform::process::sample_tree_with(self.pid, &opts))?;
        if !s.members.is_empty() {
            *lock(&self.members) = s.members.clone();
        }
        Some(s.usage)
    }

    fn set_memory_limit(&self, bytes: u64) -> bool {
        self.tree.set_memory_limit(bytes)
    }
}

/// What the waiter blocks on (never a polling loop where the OS can wait).
struct ExitWait {
    #[cfg(unix)]
    pid: u32,
    #[cfg(windows)]
    handle: Option<std::os::windows::io::OwnedHandle>,
}

impl ExitWait {
    fn new(child: &Child) -> ExitWait {
        #[cfg(unix)]
        {
            ExitWait { pid: child.id() }
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsHandle;
            ExitWait { handle: child.as_handle().try_clone_to_owned().ok() }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = child;
            ExitWait {}
        }
    }
}

#[cfg(unix)]
fn child_has_exited(pid: u32) -> bool {
    // SAFETY: all-zero is a valid siginfo_t; waitid only writes it.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let r = unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) };
    // SAFETY: reading si_pid of the initialised siginfo (0 when nothing exited).
    r == 0 && unsafe { info.si_pid() } != 0
}

#[cfg(not(unix))]
fn child_has_exited(_pid: u32) -> bool {
    false
}

#[cfg(unix)]
fn wait_for_exit(w: &ExitWait, _c: &LocalChild) {
    loop {
        // SAFETY: as above.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let r = unsafe { libc::waitid(libc::P_PID, w.pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOWAIT) };
        if r == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return;
        }
    }
}

#[cfg(windows)]
fn wait_for_exit(w: &ExitWait, c: &LocalChild) {
    match &w.handle {
        Some(h) => ferrum_platform::process::wait_handle(h),
        None => poll_for_exit(c),
    }
}

#[cfg(not(any(unix, windows)))]
fn wait_for_exit(_w: &ExitWait, c: &LocalChild) {
    poll_for_exit(c)
}

#[cfg(not(unix))]
fn poll_for_exit(c: &LocalChild) {
    loop {
        match lock(&c.child).as_mut().map(|ch| ch.try_wait()) {
            Some(Ok(None)) => {}
            _ => return,
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The agent's end of an in-memory pair: (what it reads, where it writes).
pub type AgentSide = (Box<dyn Read + Send>, Box<dyn Write + Send>);

/// An in-memory transport pair for tests and in-process agents: returns the client side
/// and the agent side (agent reads what the client writes and vice versa).
pub fn memory_pair() -> std::io::Result<(Transport, AgentSide)> {
    let (client_read, agent_write) = std::io::pipe()?;
    let (agent_read, client_write) = std::io::pipe()?;
    Ok((
        Transport { reader: Box::new(client_read), writer: Box::new(client_write), stderr: None, supervisor: None },
        (Box::new(agent_read), Box::new(agent_write)),
    ))
}

/// Is `p` an absolute, normal path (no `.` / `..` components)?
pub fn is_clean_absolute(p: &Path) -> bool {
    p.is_absolute() && p.components().all(|c| !matches!(c, std::path::Component::CurDir | std::path::Component::ParentDir))
}
