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
//!
//! Containment beyond the group (Linux): an agent is started through a small reaper (the
//! editor's own binary in [`REAPER_ARG`] mode, [`reaper_main`]) that makes itself a child
//! subreaper (`PR_SET_CHILD_SUBREAPER`) and starts the agent as its child: every process the
//! agent ever starts (also ones that left its group or session, like Node's `detached`)
//! stays a descendant of the reaper, so the descendants are tracked continuously by the
//! kernel, not by sampling. When the agent exits the reaper kills what is left of its tree
//! and exits with the agent's status; the reaper gets `PR_SET_PDEATHSIG(SIGTERM)` (the
//! editor died, even by a crash: it kills the whole tree) and the agent
//! `PR_SET_PDEATHSIG(SIGKILL)` (the reaper died). Without a reaper (tests, other
//! platforms) the agent itself gets `PR_SET_PDEATHSIG(SIGKILL)`. Windows: the agent is
//! assigned to a Job Object with kill-on-close (`ferrum_platform::process`), which kills
//! the tree when the editor exits or crashes (written by code, not verified on Windows).
//! Every child gets a `PATH` without relative or empty entries ([`sanitized_path`]).

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
#[cfg(target_os = "linux")]
use std::process::Command;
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
    /// route it.
    Remote { host: String },
}

/// The agent's environment. `set` may hold a per-chat secret (the Vault address).
/// `Debug` prints the names of `set`, never a value.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct EnvSpec {
    /// Start from the user's environment (local: this process's; remote: the login
    /// environment of the remote user). Always true for the built-in agents: they find
    /// their own login state through it.
    pub inherit: bool,
    pub set: Vec<(OsString, OsString)>,
    pub remove: Vec<OsString>,
}

impl std::fmt::Debug for EnvSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvSpec").field("inherit", &self.inherit).field("set", &self.set.iter().map(|(k, _)| k).collect::<Vec<_>>()).field("remove", &self.remove).finish()
    }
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
    /// Linux: start the agent through this reaper program (`<reaper> --ferrum-agent-reaper
    /// <program> <args>...`, see [`reaper_main`]). `None`: the agent is the direct child.
    pub reaper: Option<PathBuf>,
    /// Modes of `launchguard::USER_CHOOSABLE_MODES` the user chose for this process (Claude
    /// Code's `auto`): only these may appear as a `--permission-mode` value; a remote host's
    /// server gets them with the spawn request (`OpenAgentChild.user_modes`).
    pub chosen_modes: Vec<String>,
}

/// The `FERRUM_VAULT_URL` an agent process started from `env` gets: the spec's own value
/// (its last one) when it has the exact shape of [`crate::launchguard::vault_url_port`],
/// else none. Never the editor's own (an inherited value is removed whatever `inherit` and
/// `remove` say).
pub fn vault_env_of(env: &EnvSpec) -> Option<OsString> {
    let (_, v) = env.set.iter().rev().find(|(k, _)| crate::launchguard::is_vault_url_var(k))?;
    v.to_str().and_then(crate::launchguard::vault_url_port).map(|_| v.clone())
}

/// The argument that runs the editor binary as an agent reaper ([`reaper_main`]).
pub const REAPER_ARG: &str = "--ferrum-agent-reaper";

/// The `PATH` every child of Ferrum gets: the current one without relative and empty
/// entries (a relative entry such as `node_modules/.bin` or `.` would resolve against the
/// child's working directory, i.e. possibly a repository).
pub fn sanitized_path() -> Option<OsString> {
    let p = std::env::var_os("PATH")?;
    sanitize_path_list(&p)
}

/// Why an agent process is not started when nothing of its `PATH` is left after
/// [`ferrum_platform::cli::sanitize_path`] (every entry relative, empty or inside the folder):
/// it never gets an empty `PATH`, which glibc, shells and libuv read as "the current directory". The same sentence for an ACP agent and a terminal agent.
pub const NO_PATH_TEXT: &str = "The agent was not started: none of the folders in Ferrum's PATH can be given to it (each is relative, empty or inside the opened folder). Start Ferrum with a PATH that lists the system's program folders.";

/// The `PATH` an agent process started in `cwd` gets: Ferrum's own without relative, empty or
/// in-folder entries ([`workspace_of`]), the rule of [`spawn_local`]. `None`: Ferrum has no
/// `PATH`, or nothing of it is left; the agent is then not started ([`NO_PATH_TEXT`]). A
/// terminal agent's start uses it too.
pub fn sanitized_path_in(cwd: &Path) -> Option<OsString> {
    ferrum_platform::cli::sanitize_path(&std::env::var_os("PATH")?, &workspace_of(cwd))
}

/// [`sanitized_path`] of a given list.
pub fn sanitize_path_list(p: &std::ffi::OsStr) -> Option<OsString> {
    ferrum_platform::cli::sanitize_path(p, &[])
}

/// The folders whose `PATH` entries an agent process does not get: its working directory
/// (the workspace folder) unless that is the neutral directory or contains it (an agent
/// started in the home folder keeps `~/.local/bin`).
pub fn workspace_of(cwd: &Path) -> Vec<PathBuf> {
    let neutral = ferrum_platform::cli::neutral_dir();
    if neutral.starts_with(cwd) { Vec::new() } else { vec![cwd.to_path_buf()] }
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
    let reaper = if cfg!(target_os = "linux") { spec.reaper.clone() } else { None };
    // The shared invocation (`ferrum_platform::cli`): the spec's program and args (built by
    // `registry::spawn_spec` / a host's launch), its cwd (the folder), a PATH without relative,
    // empty or in-folder entries applied after the spec's environment.
    let path = spec.env.set.iter().rev().find(|(k, _)| k == "PATH").map(|(_, v)| v.clone()).or_else(|| if spec.env.inherit { std::env::var_os("PATH") } else { None });
    let inv = ferrum_platform::cli::invocation(
        &ferrum_platform::cli::Program { exec: spec.program.clone(), pre: spec.args.clone() },
        &[] as &[&str],
        ferrum_platform::cli::Cwd::Folder(spec.cwd.clone()),
        &workspace_of(&spec.cwd),
        Some(path.as_deref().unwrap_or_default()),
    );
    // nothing of the PATH left: not started, never with an empty (or no) PATH
    if inv.path.is_none() {
        return Err(anyhow!(NO_PATH_TEXT));
    }
    let set: Vec<(OsString, OsString)> = spec.env.set.iter().filter(|(k, _)| k != "PATH" && !crate::launchguard::is_vault_url_var(k)).cloned().collect();
    let mut cmd = match &reaper {
        Some(r) => inv.command_via(r, &[std::ffi::OsStr::new(REAPER_ARG)], !spec.env.inherit, set),
        None => inv.command_env(!spec.env.inherit, set),
    };
    for k in &spec.env.remove {
        cmd.env_remove(k);
    }
    // the Vault address: the spec's own value in its exact shape, or none (last, so neither
    // the inherited environment nor `remove` decides it)
    match vault_env_of(&spec.env) {
        Some(v) => cmd.env(crate::launchguard::VAULT_URL_VAR, v),
        None => cmd.env_remove(crate::launchguard::VAULT_URL_VAR),
    };
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    // A cgroup v2 scope for the reaper's tree when the session delegates one (`contain`).
    let cgroup = if reaper.is_some() { crate::contain::Cgroup::create() } else { None };
    let procs = cgroup.as_ref().and_then(crate::contain::Cgroup::procs_file);
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let procs_fd = procs.as_ref().map(|f| f.as_raw_fd());
        // Dies with the editor (thread that spawns: the UI thread, which lives as long as
        // the process); refuses to start when the editor is already gone.
        let parent = std::process::id() as libc::pid_t;
        let sig = if reaper.is_some() { libc::SIGTERM } else { libc::SIGKILL };
        // SAFETY: prctl / getppid / write are async-signal-safe; nothing is allocated.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut cmd, move || {
                if let Some(fd) = procs_fd {
                    // into the agent's own cgroup before anything runs (best effort: the
                    // sampled tree still applies when the kernel refuses)
                    let _ = libc::write(fd, b"0".as_ptr().cast(), 1);
                }
                if libc::prctl(libc::PR_SET_PDEATHSIG, sig as libc::c_ulong, 0, 0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() != parent {
                    return Err(std::io::Error::other("the editor exited"));
                }
                Ok(())
            });
        }
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let (mut child, tree) = ferrum_platform::process::spawn_contained(&mut cmd)
        .with_context(|| format!("failed to start agent `{}`", spec.program.display()))?;
    drop(procs);
    let pid = child.id();
    let sampled = crate::contain::Sampled::new(pid);
    let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
        tree.kill();
        let _ = child.kill();
        let _ = child.wait();
        return Err(anyhow!("agent stdio unavailable"));
    };
    let exit_wait = ExitWait::new(&child);
    let reader: Box<dyn Read + Send> = Box::new(ActivityReader { inner: stdout, sampled: sampled.clone() });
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
        sampled,
        cgroup,
    });
    Ok(Transport { reader, writer: Box::new(stdin), stderr: Some(Box::new(stderr)), supervisor: Some(sup) })
}

/// The agent's stdout: every read that returns data asks for a sample of its tree (on the
/// shared sampler thread; nothing while the agent is silent).
struct ActivityReader<R> {
    inner: R,
    sampled: Arc<crate::contain::Sampled>,
}

impl<R: Read> Read for ActivityReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.sampled.note_activity();
        }
        Ok(n)
    }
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
    /// The tree as sampled while the agent wrote (killed when the reaper dies).
    sampled: Arc<crate::contain::Sampled>,
    /// The tree's cgroup, when the session delegates one.
    cgroup: Option<crate::contain::Cgroup>,
}

impl LocalChild {
    /// The steps the exit path took, in order. For tests.
    pub fn exit_trace(&self) -> Vec<&'static str> {
        lock(&self.trace).clone()
    }

    fn refresh_members(&self) {
        let mut m = lock(&self.members);
        if let Some(s) = ferrum_platform::process::sample_tree(self.pid) {
            for p in s.members {
                if !m.contains(&p) {
                    m.push(p);
                }
            }
        }
        for p in lock(&self.sampled.members).iter() {
            if !m.contains(p) {
                m.push(*p);
            }
        }
    }

    /// Everything of the tree that can still be reached: the cgroup (no escape), the
    /// sampled members and what is below them.
    fn kill_contained(&self) {
        if let Some(c) = &self.cgroup {
            c.kill();
        }
        self.sampled.kill_all();
    }

    /// Whether the tree runs in its own cgroup (tests, diagnostics).
    pub fn in_cgroup(&self) -> bool {
        self.cgroup.is_some()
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
        // the reaper may have died first (killed by a descendant): its re-parented
        // descendants are reached through the cgroup / the sampled tree
        self.kill_contained();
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
        self.kill_contained();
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
        self.kill_contained();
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

/// The agent reaper (Linux; see the module docs): `<editor> --ferrum-agent-reaper <program>
/// <args>...`. Becomes a child subreaper, starts the agent with the inherited stdio, waits;
/// when the agent exits it kills every remaining descendant and exits with the agent's
/// status; when the editor dies (SIGTERM via the parent-death signal) it kills the whole
/// tree first. Never returns.
#[cfg(target_os = "linux")]
pub fn reaper_main(args: &[OsString]) -> ! {
    use std::sync::atomic::{AtomicBool, Ordering};
    static STOP: AtomicBool = AtomicBool::new(false);
    extern "C" fn on_term(_: libc::c_int) {
        STOP.store(true, Ordering::SeqCst);
    }
    let Some((program, rest)) = args.split_first() else { std::process::exit(2) };
    // SAFETY: plain syscalls; the handler only stores an atomic. No SA_RESTART: a blocked
    // waitpid returns EINTR on SIGTERM.
    extern "C" fn on_chld(_: libc::c_int) {}
    // SAFETY: all-zero sigset_t is valid before sigemptyset fills it.
    let mut open: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: plain signal-mask / handler syscalls; the handlers only touch an atomic.
    unsafe {
        libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1 as libc::c_ulong, 0, 0, 0);
        let mut block: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut block);
        for s in [libc::SIGTERM, libc::SIGHUP, libc::SIGCHLD] {
            libc::sigaddset(&mut block, s);
        }
        libc::sigprocmask(libc::SIG_BLOCK, &block, &mut open);
        for s in [libc::SIGTERM, libc::SIGHUP, libc::SIGCHLD] {
            libc::sigdelset(&mut open, s);
        }
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_term as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGHUP, &sa, std::ptr::null_mut());
        let mut sc: libc::sigaction = std::mem::zeroed();
        sc.sa_sigaction = on_chld as *const () as usize;
        libc::sigemptyset(&mut sc.sa_mask);
        libc::sigaction(libc::SIGCHLD, &sc, std::ptr::null_mut());
        if libc::getppid() == 1 {
            std::process::exit(1);
        }
    }
    let me = std::process::id() as libc::pid_t;
    let mut cmd = Command::new(program);
    cmd.args(rest);
    // SAFETY: async-signal-safe prctl / getppid only.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut cmd, move || {
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong, 0, 0, 0);
            if libc::getppid() != me {
                return Err(std::io::Error::other("the reaper exited"));
            }
            Ok(())
        });
    }
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ferrum agent reaper: cannot start {}: {e}", Path::new(program).display());
            std::process::exit(127);
        }
    };
    let agent = child.id() as libc::pid_t;
    std::mem::forget(child); // reaped below with waitpid
    let kill_all = || {
        // Everything left below us: kill until nothing is left (descendants may fork while
        // we kill), then reap.
        for _ in 0..16 {
            let members = ferrum_platform::process::sample_tree(me as u32).map(|s| s.members).unwrap_or_default();
            let others: Vec<ProcId> = members.into_iter().filter(|m| m.pid != me as u32).collect();
            if others.is_empty() {
                break;
            }
            ferrum_platform::process::kill_members(&others);
            // reap what died (non-blocking)
            loop {
                let mut st = 0;
                // SAFETY: plain waitpid on our own children.
                let r = unsafe { libc::waitpid(-1, &mut st, libc::WNOHANG) };
                if r <= 0 {
                    break;
                }
            }
        }
    };
    let mut status: Option<i32> = None;
    'wait: loop {
        loop {
            let mut st = 0;
            // SAFETY: plain waitpid on our children (the agent and adopted orphans).
            let r = unsafe { libc::waitpid(-1, &mut st, libc::WNOHANG) };
            if r == agent {
                status = Some(st);
                break 'wait;
            }
            if r < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD) {
                break 'wait;
            }
            if r <= 0 {
                break;
            }
        }
        if STOP.load(Ordering::SeqCst) {
            kill_all();
            std::process::exit(143);
        }
        // SAFETY: atomically unblock and wait for SIGCHLD / SIGTERM / SIGHUP (no lost wakeup).
        unsafe {
            libc::sigsuspend(&open);
        }
    }
    kill_all();
    match status {
        Some(st) if libc::WIFSIGNALED(st) => {
            let sig = libc::WTERMSIG(st);
            // SAFETY: re-raise the agent's signal with the default action (same status).
            unsafe {
                libc::signal(sig, libc::SIG_DFL);
                libc::raise(sig);
            }
            std::process::exit(128 + sig)
        }
        Some(st) if libc::WIFEXITED(st) => std::process::exit(libc::WEXITSTATUS(st)),
        _ => std::process::exit(1),
    }
}

/// Not Linux: no reaper (the agent is started directly).
#[cfg(not(target_os = "linux"))]
pub fn reaper_main(_args: &[OsString]) -> ! {
    std::process::exit(2)
}

#[cfg(all(test, unix))]
mod path_tests {
    use super::*;

    /// An ACP agent whose `PATH` has nothing left (every entry relative,
    /// empty or inside its folder) is not started; it never gets `PATH=`.
    #[test]
    fn an_agent_with_nothing_left_of_its_path_is_not_started() {
        let d = tempfile::tempdir().unwrap();
        let ws = std::fs::canonicalize(d.path()).unwrap();
        let spec = |path: String| SpawnSpec {
            program: PathBuf::from("/bin/true"),
            args: Vec::new(),
            env: EnvSpec { inherit: false, set: vec![("PATH".into(), path.into())], remove: Vec::new() },
            cwd: ws.clone(),
            target: SpawnTarget::Local,
            reaper: None,
            chosen_modes: Vec::new(),
        };
        for path in ["rel:.:".to_string(), format!("{}:sub", ws.join("bin").display())] {
            match spawn_local(&spec(path.clone())) {
                Ok(_) => panic!("started with the PATH {path}"),
                Err(e) => assert_eq!(e.to_string(), NO_PATH_TEXT, "{path}"),
            }
        }
    }
}
