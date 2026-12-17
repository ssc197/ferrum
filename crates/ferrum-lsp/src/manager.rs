//! Lazily starts and supervises one server per (language, workspace root).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use lsp_types::{TextDocumentContentChangeEvent, Uri};
use serde_json::Value;

use crate::client::{is_not_found, LspClient};
use crate::uri::normalize_uri_str;
use crate::resource::{OS_CAP_FACTOR, ResourceLimits, ResourceUsage};
use crate::supervisor::{Clock, Decision, DecisionKind, SamplerConfig, SamplerStats, SystemClock, Supervisor};
use crate::{LspEvent, ServerConfig, Waker};

/// Identifies a running (or failed) server: the primary language id of its
/// [`ServerConfig`] (its first `language_ids` entry) plus the workspace root.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ServerKey {
    pub language_id: String,
    pub root: PathBuf,
}

#[derive(Debug, Clone)]
pub struct ManagerOptions {
    /// Crashes tolerated before giving up on a server.
    pub max_restarts: u32,
    /// First restart delay; doubles per consecutive crash.
    pub backoff_base: Duration,
    pub backoff_max: Duration,
    /// Per-step timeout of the graceful shutdown on drop.
    pub shutdown_timeout: Duration,
}

impl Default for ManagerOptions {
    fn default() -> Self {
        Self {
            max_restarts: 5,
            backoff_base: Duration::from_millis(500),
            backoff_max: Duration::from_secs(30),
            shutdown_timeout: Duration::from_secs(2),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerStatus {
    Running,
    /// Crashed; a restart is scheduled.
    Backoff,
    NotInstalled,
    /// Crashed too often (or cannot be spawned); no more attempts.
    GivenUp,
    /// Deliberately not running: shut down for being idle (starts again on the next
    /// open) or stopped after repeated memory-limit kills (needs [`LspManager::restart`]).
    Stopped(StopReason),
}

/// Why a server was stopped on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// Repeated memory-limit kills; it stays stopped until [`LspManager::restart`].
    MemoryLimit,
    /// No document was open for the idle-shutdown time; the next open starts it again.
    Idle,
}

/// What the supervisor did about a server that crossed its hard memory limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitAction {
    /// Stopped (graceful, then killed with its whole process tree); restarts after `delay`.
    Restarting { delay: Duration },
    /// Stopped and left stopped: too many memory kills ([`ServerStatus::Stopped`]).
    Stopped,
}

impl SupervisionEvent {
    /// The server the event is about.
    pub fn server(&self) -> &ServerKey {
        match self {
            Self::ServerMemoryWarning { server, .. }
            | Self::ServerMemoryLimitExceeded { server, .. }
            | Self::ServerCpuRunaway { server, .. }
            | Self::ServerMemoryRecovered { server, .. }
            | Self::ServerCpuRecovered { server }
            | Self::ServerStopped { server, .. } => server,
        }
    }

    /// Events of one kind replace each other in the queue (see `LspManager::push_sup_event`);
    /// a stop for idleness and a stop for memory are different kinds.
    fn kind_index(&self) -> u8 {
        match self {
            Self::ServerMemoryWarning { .. } => 0,
            Self::ServerMemoryLimitExceeded { .. } => 1,
            Self::ServerCpuRunaway { .. } => 2,
            Self::ServerMemoryRecovered { .. } => 3,
            Self::ServerCpuRecovered { .. } => 4,
            Self::ServerStopped { reason: StopReason::Idle, .. } => 5,
            Self::ServerStopped { .. } => 6,
        }
    }
}

/// Resource supervision events, drained with [`LspManager::poll_supervision`]. Kept apart
/// from [`ManagerEvent`] so existing exhaustive matches on that enum keep compiling; the
/// app decides how to present these ("rust-analyzer used 4.2 GB (limit 4 GB) and was
/// restarted").
#[derive(Debug, Clone)]
pub enum SupervisionEvent {
    /// The server's memory ([`ResourceUsage::limit_bytes`]: PSS where available, build tools
    /// excluded) crossed the soft limit. Once per crossing: it re-arms only after usage
    /// falls below 90% of the limit.
    ServerMemoryWarning { server: ServerKey, usage: ResourceUsage, limit: u64 },
    /// The server's memory stayed over the hard limit for the confirmation window
    /// ([`ResourceLimits::hard_samples`] samples over [`ResourceLimits::hard_span`]) (or, with `os_enforced`, the OS job limit stopped
    /// the server) and the server was stopped.
    ServerMemoryLimitExceeded { server: ServerKey, usage: ResourceUsage, limit: u64, action: LimitAction, os_enforced: bool },
    /// The tree burned `percent` of a core for `for_duration` with no request outstanding
    /// and no progress reported. Warning only; nothing is killed.
    ServerCpuRunaway { server: ServerKey, usage: ResourceUsage, percent: u32, for_duration: Duration },
    /// Tree RSS fell back below 90% of the soft limit after a [`ServerMemoryWarning`](Self::ServerMemoryWarning)
    /// (the warning re-armed): lets a UI drop its warning badge without sampling.
    ServerMemoryRecovered { server: ServerKey, usage: ResourceUsage },
    /// A reported [`ServerCpuRunaway`](Self::ServerCpuRunaway) ended.
    ServerCpuRecovered { server: ServerKey },
    /// The supervisor stopped the server on purpose.
    ServerStopped { server: ServerKey, reason: StopReason },
}

#[derive(Debug, Clone)]
pub enum ManagerEvent {
    /// An event from a server's client.
    Lsp { server: ServerKey, event: LspEvent },
    /// A process was spawned. After a restart (`restart == true`) the app must
    /// re-send `did_open` for each of `documents` with current text.
    ServerStarted { server: ServerKey, restart: bool, documents: Vec<Uri> },
    /// The command does not exist. Emitted once per server; no retries.
    ServerNotInstalled { server: ServerKey, command: String },
    ServerRestarting { server: ServerKey, attempt: u32, delay: Duration },
    /// Gave up after repeated failures.
    ServerFailed { server: ServerKey, reason: String },
    /// The command check ([`LspManager::set_command_check`]) refused to spawn the server.
    /// Emitted once per server; no retries.
    ServerRefused { server: ServerKey, command: String, reason: String },
    /// A program the embedder installed itself ([`LspManager::set_own_programs`]) cannot be
    /// executed on this system: it could not be spawned, or it exited before it answered
    /// `initialize` and said that the system lacks what it needs. `reason` is one line.
    /// Emitted once per start; the server is not started again by itself.
    ServerCannotRun { server: ServerKey, command: String, reason: String },
}

/// Says whether a program (the path the command check answered) is one the embedder installed
/// itself. See [`LspManager::set_own_programs`].
pub type OwnPrograms = std::sync::Arc<dyn Fn(&Path) -> bool + Send + Sync>;

/// The line of `lines` (a program's first standard error lines) that says the system cannot
/// run the program: a missing or too old C library, a missing shared library, a missing
/// loader, a file of another architecture.
pub fn loader_message(lines: &[String]) -> Option<&str> {
    const SIGNS: [&str; 9] = [
        "GLIBC",
        "GLIBCXX",
        "libstdc++",
        "error while loading shared libraries",
        "Error loading shared library",
        "Error relocating",
        "cannot open shared object file",
        "Exec format error",
        "cannot execute",
    ];
    lines.iter().map(String::as_str).find(|l| SIGNS.iter().any(|s| l.contains(s)))
}

/// Does this spawn error say that the system cannot execute the file at all: no loader for it
/// (`ENOENT` for a file that exists), not a program of this system (`ENOEXEC`), or no permission
/// to run anything from where it lies (`EACCES`)? Every other error (`EAGAIN`, `ENOMEM`,
/// `EMFILE`, `ETXTBSY`, ...) may pass and is not one.
pub fn cannot_execute(err: &std::io::Error) -> bool {
    /// `ENOEXEC` on Linux and macOS.
    const ENOEXEC: i32 = 8;
    matches!(err.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied) || (cfg!(unix) && err.raw_os_error() == Some(ENOEXEC))
}

/// Decides, right before every spawn (first start and restarts), which program a server
/// runs: `Ok(absolute path)` to spawn it; `Err(NotFound)` reports the server as not
/// installed, `Err(Refused)` refuses it ([`ManagerEvent::ServerRefused`]). Gets the
/// configuration and the server root.
pub type CommandCheck = std::sync::Arc<dyn Fn(&ServerConfig, &Path) -> Result<PathBuf, crate::ProgramError> + Send + Sync>;

/// Check `config`'s command line, then each of its alternatives in order: the first whose
/// program is found is the one to start, and `config` is left with its command and arguments.
/// A refusal ends the search (the rules that refused one command line hold for the others).
/// When none is found the answer is the first command line's.
fn check_first(check: &CommandCheck, config: &mut ServerConfig, root: &Path) -> Result<PathBuf, crate::ProgramError> {
    let first = match check(config, root) {
        Err(crate::ProgramError::NotFound(why)) if !config.alternatives.is_empty() => why,
        answer => return answer,
    };
    for (i, (command, args)) in config.alternatives.iter().enumerate() {
        let mut other = config.clone();
        other.command = command.clone();
        other.args = args.clone();
        other.alternatives = config.alternatives[i + 1..].to_vec();
        match check(&other, root) {
            Err(crate::ProgramError::NotFound(_)) => continue,
            Err(refused) => return Err(refused),
            Ok(program) => {
                *config = other;
                return Ok(program);
            }
        }
    }
    Err(crate::ProgramError::NotFound(first))
}

struct Slot {
    config: ServerConfig,
    client: Option<LspClient>,
    status: ServerStatus,
    restarts: u32,
    restart_at: Option<Instant>,
    docs: HashMap<String, (Uri, String)>,
    /// Supervisor registration of the running client.
    sup_id: Option<u64>,
    /// Supervisor-clock times of recent memory-limit kills.
    mem_kills: Vec<Duration>,
    /// Set while a detached graceful shutdown of the previous process is still running;
    /// the restart waits for it (the new server must not start next to the old tree).
    stopping: Option<Arc<AtomicBool>>,
    /// The running program is one the embedder installed ([`LspManager::set_own_programs`]).
    own: bool,
    /// The program the command check answered for the last start.
    program: Option<PathBuf>,
}

pub struct LspManager {
    configs: Vec<ServerConfig>,
    /// Per-root overrides of `configs` (see [`LspManager::set_configs_scoped`]).
    scoped_configs: Vec<(PathBuf, Vec<ServerConfig>)>,
    options: ManagerOptions,
    waker: Waker,
    settings: Value,
    /// Per-root overrides of `settings`: a server whose root lies inside one of these
    /// folders (longest match) gets that value instead (see [`LspManager::set_settings_scoped`]).
    scoped_settings: Vec<(PathBuf, Value)>,
    servers: HashMap<ServerKey, Slot>,
    doc_server: HashMap<String, ServerKey>,
    pending_events: Vec<ManagerEvent>,
    command_check: Option<CommandCheck>,
    own_programs: Option<OwnPrograms>,
    sup: Supervisor,
    default_limits: ResourceLimits,
    /// Per primary language id.
    limits: HashMap<String, ResourceLimits>,
    sup_events: Vec<SupervisionEvent>,
}

/// Most supervision events kept for [`LspManager::poll_supervision`].
pub const MAX_SUPERVISION_EVENTS: usize = 64;

impl LspManager {
    pub fn new(configs: Vec<ServerConfig>, waker: Waker) -> Self {
        Self::with_options(configs, waker, ManagerOptions::default())
    }

    pub fn with_options(configs: Vec<ServerConfig>, waker: Waker, options: ManagerOptions) -> Self {
        Self::with_clock(configs, waker, options, Arc::new(SystemClock::new()), SamplerConfig::default())
    }

    /// [`with_options`](Self::with_options) with an injected supervisor clock and sampler
    /// intervals (tests simulate hours with [`crate::supervisor::ManualClock`]).
    pub fn with_clock(
        configs: Vec<ServerConfig>,
        waker: Waker,
        options: ManagerOptions,
        clock: Arc<dyn Clock>,
        sampler: SamplerConfig,
    ) -> Self {
        let sup = Supervisor::new(clock, waker.clone(), sampler);
        Self {
            configs,
            scoped_configs: Vec::new(),
            options,
            waker,
            settings: Value::Null,
            scoped_settings: Vec::new(),
            servers: HashMap::new(),
            doc_server: HashMap::new(),
            pending_events: Vec::new(),
            command_check: None,
            own_programs: None,
            sup,
            default_limits: ResourceLimits::default(),
            limits: HashMap::new(),
            sup_events: Vec::new(),
        }
    }

    // ---- resource supervision ----------------------------------------------

    /// Limits for every server without its own ([`set_limits`](Self::set_limits)).
    /// Starts as [`ResourceLimits::default`] (warn-only: no hard cap, soft warning at
    /// `max(50% of RAM, 4 GiB)`, 5 minute idle shutdown). Applies to running servers too.
    pub fn set_default_limits(&mut self, limits: ResourceLimits) {
        self.default_limits = limits;
        self.apply_limits();
    }

    /// Limits for the servers whose primary language id is `language_id` (`None` removes
    /// the override). Applies to running servers too.
    pub fn set_limits(&mut self, language_id: &str, limits: Option<ResourceLimits>) {
        match limits {
            Some(l) => self.limits.insert(language_id.to_string(), l),
            None => self.limits.remove(language_id),
        };
        self.apply_limits();
    }

    /// The limits in effect for a server.
    pub fn limits_for_server(&self, key: &ServerKey) -> ResourceLimits {
        self.limits.get(&key.language_id).copied().unwrap_or(self.default_limits)
    }

    fn apply_limits(&mut self) {
        let keys: Vec<ServerKey> = self.servers.keys().cloned().collect();
        for key in keys {
            let limits = self.limits_for_server(&key);
            let Some(slot) = self.servers.get(&key) else { continue };
            let (Some(id), Some(c)) = (slot.sup_id, &slot.client) else { continue };
            self.sup.set_limits(id, limits);
            if limits.os_cap && let Some(h) = limits.hard_rss {
                c.set_os_memory_limit(h.saturating_mul(OS_CAP_FACTOR));
            }
            if slot.docs.is_empty() {
                self.sup.set_idle_deadline(id, limits.idle_shutdown.map(|d| self.sup.now() + d));
            }
        }
    }

    /// The last sample of a running server (server process plus descendants). `None` when
    /// it is not running, not sampled yet, or the platform cannot measure.
    pub fn usage(&self, key: &ServerKey) -> Option<ResourceUsage> {
        self.sup.usage(self.servers.get(key)?.sup_id?)
    }

    /// The last sample of every running server.
    pub fn usage_all(&self) -> Vec<(ServerKey, ResourceUsage)> {
        self.servers.iter().filter_map(|(k, s)| Some((k.clone(), self.sup.usage(s.sup_id?)?))).collect()
    }

    /// Sampler counters (samples taken, UI wakes issued, ...), for tests and diagnostics.
    pub fn supervision_stats(&self) -> SamplerStats {
        self.sup.stats()
    }

    /// Drain resource-supervision events. Call after the waker fires (or after [`poll`](Self::poll)).
    pub fn poll_supervision(&mut self) -> Vec<SupervisionEvent> {
        let mut scratch = Vec::new();
        self.process_decisions(&mut scratch);
        self.pending_events.extend(scratch);
        std::mem::take(&mut self.sup_events)
    }

    /// Restart a server now: stops the current process (if any) and starts a fresh one
    /// once it is gone, whatever the state: running, backing off, given up, or stopped for
    /// the memory limit (this clears that state and the memory-kill count). Returns false
    /// for an unknown key. The start happens on the next [`poll`](Self::poll), which the
    /// waker triggers.
    pub fn restart(&mut self, key: &ServerKey) -> bool {
        let timeout = self.options.shutdown_timeout;
        let waker = self.waker.clone();
        let Some(slot) = self.servers.get_mut(key) else { return false };
        if let Some(id) = slot.sup_id.take() {
            self.sup.unregister(id);
        }
        if let Some(c) = slot.client.take() {
            slot.stopping = Some(detach_stop(c, timeout, waker.clone()));
        }
        slot.mem_kills.clear();
        slot.restarts = 0;
        slot.status = ServerStatus::Backoff;
        slot.restart_at = Some(Instant::now());
        waker();
        true
    }

    /// Stop every server whose program `is` accepts (asked with the path the command check
    /// answered for its last start) and keep it stopped until [`restart`](Self::restart): the
    /// file of a program that is to be removed must not be running, and must not be started
    /// again while it goes. Never blocks: each process ends on a detached thread (graceful,
    /// then killed with its whole tree). Returns, for each such server, its key and a flag that
    /// is set once its process tree is gone (at once for one that was not running). Servers
    /// started from any other program are not touched.
    pub fn stop_programs(&mut self, is: &dyn Fn(&Path) -> bool) -> Vec<(ServerKey, Arc<AtomicBool>)> {
        let timeout = self.options.shutdown_timeout;
        let mut stopped = Vec::new();
        for (key, slot) in self.servers.iter_mut() {
            if !slot.program.as_deref().is_some_and(is) {
                continue;
            }
            // Running, or between a crash (or a requested restart) and its next start.
            if slot.client.is_none() && slot.restart_at.is_none() {
                continue;
            }
            if let Some(id) = slot.sup_id.take() {
                self.sup.unregister(id);
            }
            if let Some(c) = slot.client.take() {
                slot.stopping = Some(detach_stop(c, timeout, self.waker.clone()));
            }
            let gone = slot.stopping.get_or_insert_with(|| Arc::new(AtomicBool::new(true))).clone();
            slot.status = ServerStatus::Backoff;
            slot.restart_at = None;
            stopped.push((key.clone(), gone));
        }
        stopped
    }

    /// Validate / resolve every server command right before it is spawned (see
    /// [`CommandCheck`]). Without a check the command is spawned as configured.
    pub fn set_command_check(&mut self, check: CommandCheck) {
        self.command_check = Some(check);
    }

    /// Tell the manager which programs the embedder installed itself (asked with the path the
    /// command check answered). Such a program that the system cannot execute is reported
    /// once ([`ManagerEvent::ServerCannotRun`]) and left alone: starting it again would fail
    /// the same way. Every other failure, and every other program, is handled as before.
    pub fn set_own_programs(&mut self, own: OwnPrograms) {
        self.own_programs = Some(own);
    }

    /// Replace the server table (affects servers started afterwards).
    pub fn set_configs(&mut self, configs: Vec<ServerConfig>) {
        self.set_configs_scoped(configs, Vec::new());
    }

    /// Replace the server table per root: a server rooted inside one of the `scoped`
    /// folders (the longest such folder wins) is built from that folder's table, every
    /// other server from `base`. Affects servers started afterwards.
    pub fn set_configs_scoped(&mut self, base: Vec<ServerConfig>, scoped: Vec<(PathBuf, Vec<ServerConfig>)>) {
        self.configs = base;
        self.scoped_configs = scoped;
    }

    /// The server table that applies to a server rooted at `root`.
    pub fn configs_for(&self, root: &Path) -> &[ServerConfig] {
        self.scoped_configs
            .iter()
            .filter(|(p, _)| root.starts_with(p))
            .max_by_key(|(p, _)| p.components().count())
            .map(|(_, c)| c.as_slice())
            .unwrap_or(&self.configs)
    }

    /// Settings answered to `workspace/configuration` (and pushed to running servers), the
    /// same for every server.
    pub fn set_settings(&mut self, settings: Value) {
        self.set_settings_scoped(settings, Vec::new());
    }

    /// Settings per server root: a server whose root lies inside one of the `scoped`
    /// folders (the longest such folder wins) is answered that folder's value, every other
    /// server `base`. Running servers get the new value pushed.
    pub fn set_settings_scoped(&mut self, base: Value, scoped: Vec<(PathBuf, Value)>) {
        self.settings = base;
        self.scoped_settings = scoped;
        for (key, s) in &self.servers {
            if let Some(c) = &s.client {
                c.set_settings(self.settings_for(&key.root));
            }
        }
    }

    /// The settings a server rooted at `root` is answered.
    pub fn settings_for(&self, root: &Path) -> Value {
        self.scoped_settings
            .iter()
            .filter(|(p, _)| root.starts_with(p))
            .max_by_key(|(p, _)| p.components().count())
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| self.settings.clone())
    }

    /// The server key that would handle `language_id` under `root`, if configured.
    pub fn key_for(&self, language_id: &str, root: &Path) -> Option<ServerKey> {
        let cfg = self.configs_for(root).iter().find(|c| c.language_ids.iter().any(|l| l == language_id))?;
        Some(ServerKey {
            language_id: cfg.language_ids.first().cloned().unwrap_or_else(|| language_id.to_string()),
            root: root.to_path_buf(),
        })
    }

    /// Open a document; starts the matching server on first use. Returns the
    /// serving key, or `None` if no server is configured for the language.
    /// Calling it again for an already-open URI re-sends `didOpen` (use after restarts).
    pub fn did_open(
        &mut self,
        root: &Path,
        uri: &Uri,
        language_id: &str,
        version: i32,
        text: &str,
    ) -> Option<ServerKey> {
        let key = self.key_for(language_id, root)?;
        if !self.servers.contains_key(&key) {
            let config = self.configs_for(root).iter().find(|c| c.language_ids.iter().any(|l| l == language_id))?.clone();
            self.servers.insert(
                key.clone(),
                Slot {
                    config,
                    client: None,
                    status: ServerStatus::Backoff,
                    restarts: 0,
                    restart_at: None,
                    docs: HashMap::new(),
                    sup_id: None,
                    mem_kills: Vec::new(),
                    stopping: None,
                    own: false,
                    program: None,
                },
            );
            self.start_slot(&key, false);
        } else if self.servers.get(&key).map(|s| s.status) == Some(ServerStatus::Stopped(StopReason::Idle)) {
            // Lazy restart after an idle shutdown. No document was open when it stopped, so
            // `documents` is empty and the document opened below is the only one to send.
            self.start_slot(&key, true);
        }
        let norm = normalize_uri_str(uri.as_str());
        self.doc_server.insert(norm.clone(), key.clone());
        let slot = self.servers.get_mut(&key)?;
        slot.docs.insert(norm, (uri.clone(), language_id.to_string()));
        if let Some(id) = slot.sup_id {
            self.sup.set_idle_deadline(id, None);
        }
        if let Some(c) = &slot.client {
            c.did_open(uri, language_id, version, text);
        }
        Some(key)
    }

    pub fn did_change(
        &self,
        uri: &Uri,
        version: i32,
        changes: Vec<TextDocumentContentChangeEvent>,
        full_text: impl FnOnce() -> String,
    ) {
        if let Some(c) = self.client_for_uri(uri) {
            c.did_change(uri, version, changes, full_text);
        }
    }

    pub fn did_save(&self, uri: &Uri, text: Option<&str>) {
        if let Some(c) = self.client_for_uri(uri) {
            c.did_save(uri, text);
        }
    }

    pub fn did_close(&mut self, uri: &Uri) {
        let norm = normalize_uri_str(uri.as_str());
        if let Some(key) = self.doc_server.remove(&norm)
            && let Some(slot) = self.servers.get_mut(&key)
        {
            slot.docs.remove(&norm);
            if let Some(c) = &slot.client {
                c.did_close(uri);
            }
            if slot.docs.is_empty()
                && let Some(id) = slot.sup_id
                && let Some(idle) = self.limits.get(&key.language_id).copied().unwrap_or(self.default_limits).idle_shutdown
            {
                self.sup.set_idle_deadline(id, Some(self.sup.now() + idle));
            }
        }
    }

    pub fn server_for_uri(&self, uri: &Uri) -> Option<&ServerKey> {
        self.doc_server.get(&normalize_uri_str(uri.as_str()))
    }

    pub fn client_for_uri(&self, uri: &Uri) -> Option<&LspClient> {
        self.client(self.server_for_uri(uri)?)
    }

    pub fn client(&self, key: &ServerKey) -> Option<&LspClient> {
        self.servers.get(key)?.client.as_ref()
    }

    pub fn status(&self, key: &ServerKey) -> Option<ServerStatus> {
        self.servers.get(key).map(|s| s.status)
    }

    pub fn servers(&self) -> impl Iterator<Item = (&ServerKey, ServerStatus)> {
        self.servers.iter().map(|(k, s)| (k, s.status))
    }

    pub fn open_documents(&self, key: &ServerKey) -> Vec<Uri> {
        self.servers.get(key).map(|s| s.docs.values().map(|(u, _)| u.clone()).collect()).unwrap_or_default()
    }

    /// Drain events from all clients and run due restarts. Call after the waker fires.
    pub fn poll(&mut self) -> Vec<ManagerEvent> {
        let mut out = std::mem::take(&mut self.pending_events);
        let keys: Vec<ServerKey> = self.servers.keys().cloned().collect();
        let mut crashed = Vec::new();
        for key in &keys {
            let Some(slot) = self.servers.get_mut(key) else { continue };
            let Some(client) = &slot.client else { continue };
            for ev in client.poll() {
                if matches!(ev, LspEvent::ServerExited { expected: false, .. }) {
                    // An installed program that ended before `initialize` was answered and
                    // said the system cannot run it.
                    let unrunnable = if slot.own && client.capabilities().is_none() { loader_message(&client.stderr_head()).map(str::to_string) } else { None };
                    crashed.push((key.clone(), client.os_memory_limit_hit(), unrunnable));
                }
                out.push(ManagerEvent::Lsp { server: key.clone(), event: ev });
            }
        }
        for (key, os_limit, unrunnable) in crashed {
            if let Some(reason) = unrunnable {
                self.cannot_run(&key, reason, &mut out);
            } else if os_limit {
                // the OS stopped it at the Job Object memory limit: same event as a polled kill
                let usage = self.usage(&key).unwrap_or_default();
                let limit = self.limits_for_server(&key).hard_rss.unwrap_or(0);
                self.memory_exceeded(&key, usage, limit, true);
            } else {
                self.on_crash(&key, "language server exited unexpectedly".into(), &mut out);
            }
        }
        self.process_decisions(&mut out);
        let now = Instant::now();
        let due: Vec<ServerKey> = self
            .servers
            .iter()
            .filter(|(_, s)| {
                s.status == ServerStatus::Backoff
                    && s.restart_at.is_some_and(|t| t <= now)
                    && s.stopping.as_ref().is_none_or(|f| f.load(Ordering::SeqCst))
            })
            .map(|(k, _)| k.clone())
            .collect();
        for key in due {
            self.start_slot(&key, true);
        }
        out.extend(std::mem::take(&mut self.pending_events));
        out
    }

    /// Queue a supervision event without letting the queue grow when nobody drains it: an
    /// older event of the same server and kind is replaced (the newest one wins and moves
    /// to the end, so the order of the last occurrences is kept), and above
    /// [`MAX_SUPERVISION_EVENTS`] the oldest event of the same kind goes first, then the
    /// oldest of all.
    fn push_sup_event(&mut self, ev: SupervisionEvent) {
        let kind = ev.kind_index();
        let server = ev.server().clone();
        self.sup_events.retain(|e| !(e.kind_index() == kind && *e.server() == server));
        if self.sup_events.len() >= MAX_SUPERVISION_EVENTS {
            let i = self.sup_events.iter().position(|e| e.kind_index() == kind).unwrap_or(0);
            self.sup_events.remove(i);
        }
        self.sup_events.push(ev);
    }

    /// Act on what the sampler decided since the last call.
    fn process_decisions(&mut self, _out: &mut Vec<ManagerEvent>) {
        for Decision { id, kind } in self.sup.drain() {
            let Some(key) = self.servers.iter().find(|(_, s)| s.sup_id == Some(id)).map(|(k, _)| k.clone()) else {
                continue; // stale: that process is gone
            };
            let limits = self.limits_for_server(&key);
            match kind {
                DecisionKind::Soft(usage) => {
                    if let Some(limit) = limits.soft_rss {
                        self.push_sup_event(SupervisionEvent::ServerMemoryWarning { server: key, usage, limit });
                    }
                }
                DecisionKind::SoftRearmed => {
                    let usage = self.usage(&key).unwrap_or_default();
                    self.push_sup_event(SupervisionEvent::ServerMemoryRecovered { server: key, usage });
                }
                DecisionKind::CpuRecovered => self.push_sup_event(SupervisionEvent::ServerCpuRecovered { server: key }),
                DecisionKind::Hard(usage) => {
                    if let Some(limit) = limits.hard_rss {
                        self.memory_exceeded(&key, usage, limit, false);
                    }
                }
                DecisionKind::CpuRunaway { usage, percent } => {
                    if let Some(c) = limits.cpu_runaway {
                        self.push_sup_event(SupervisionEvent::ServerCpuRunaway {
                            server: key,
                            usage,
                            percent,
                            for_duration: c.for_duration,
                        });
                    }
                }
                DecisionKind::Idle => self.idle_stop(&key),
            }
        }
    }

    fn idle_stop(&mut self, key: &ServerKey) {
        let timeout = self.options.shutdown_timeout;
        let waker = self.waker.clone();
        let Some(slot) = self.servers.get_mut(key) else { return };
        if !slot.docs.is_empty() || slot.client.is_none() {
            return; // a document was opened meanwhile
        }
        if let Some(id) = slot.sup_id.take() {
            self.sup.unregister(id);
        }
        if let Some(c) = slot.client.take() {
            slot.stopping = Some(detach_stop(c, timeout, waker));
        }
        slot.status = ServerStatus::Stopped(StopReason::Idle);
        slot.restart_at = None;
        self.push_sup_event(SupervisionEvent::ServerStopped { server: key.clone(), reason: StopReason::Idle });
    }

    /// The hard limit was crossed (polled) or the OS enforced the job limit: stop the whole
    /// tree and restart with backoff, or leave it stopped after too many in a window.
    fn memory_exceeded(&mut self, key: &ServerKey, usage: ResourceUsage, limit: u64, os_enforced: bool) {
        let limits = self.limits_for_server(key);
        let timeout = self.options.shutdown_timeout;
        let waker = self.waker.clone();
        let now = self.sup.now();
        let (base, max) = (self.options.backoff_base, self.options.backoff_max);
        let Some(slot) = self.servers.get_mut(key) else { return };
        if let Some(id) = slot.sup_id.take() {
            self.sup.unregister(id);
        }
        if let Some(c) = slot.client.take() {
            slot.stopping = Some(detach_stop(c, timeout, waker.clone()));
        }
        slot.mem_kills.retain(|t| now.saturating_sub(*t) < limits.memory_restart_window);
        slot.mem_kills.push(now);
        let n = slot.mem_kills.len() as u32;
        // only a limit the user set can leave the server stopped; it never stays stopped
        // silently (the stopped state always emits both events below)
        if limits.hard_explicit && n > limits.max_restarts_for_memory {
            slot.status = ServerStatus::Stopped(StopReason::MemoryLimit);
            slot.restart_at = None;
            self.push_sup_event(SupervisionEvent::ServerMemoryLimitExceeded {
                server: key.clone(),
                usage,
                limit,
                action: LimitAction::Stopped,
                os_enforced,
            });
            self.push_sup_event(SupervisionEvent::ServerStopped { server: key.clone(), reason: StopReason::MemoryLimit });
        } else {
            let delay = (base * (1u32 << (n - 1).min(16))).min(max);
            slot.status = ServerStatus::Backoff;
            slot.restart_at = Some(Instant::now() + delay);
            self.push_sup_event(SupervisionEvent::ServerMemoryLimitExceeded {
                server: key.clone(),
                usage,
                limit,
                action: LimitAction::Restarting { delay },
                os_enforced,
            });
            // wake the UI when the backoff elapses (no idle timers otherwise)
            let _ = std::thread::Builder::new().name("lsp-backoff".into()).spawn(move || {
                std::thread::sleep(delay);
                waker();
            });
        }
    }

    /// The installed program of `key` cannot be executed here: no restart, one event.
    fn cannot_run(&mut self, key: &ServerKey, reason: String, out: &mut Vec<ManagerEvent>) {
        let Some(slot) = self.servers.get_mut(key) else { return };
        slot.client = None;
        if let Some(id) = slot.sup_id.take() {
            self.sup.unregister(id);
        }
        slot.status = ServerStatus::NotInstalled;
        slot.restart_at = None;
        log::warn!("language server `{}` cannot run here: {reason}", slot.config.command);
        out.push(ManagerEvent::ServerCannotRun { server: key.clone(), command: slot.config.command.clone(), reason });
    }

    fn on_crash(&mut self, key: &ServerKey, reason: String, out: &mut Vec<ManagerEvent>) {
        let Some(slot) = self.servers.get_mut(key) else { return };
        slot.client = None;
        if let Some(id) = slot.sup_id.take() {
            self.sup.unregister(id);
        }
        slot.restarts += 1;
        if slot.restarts > self.options.max_restarts {
            slot.status = ServerStatus::GivenUp;
            slot.restart_at = None;
            out.push(ManagerEvent::ServerFailed { server: key.clone(), reason });
            return;
        }
        let shift = (slot.restarts - 1).min(16);
        let delay = (self.options.backoff_base * (1u32 << shift)).min(self.options.backoff_max);
        slot.status = ServerStatus::Backoff;
        slot.restart_at = Some(Instant::now() + delay);
        out.push(ManagerEvent::ServerRestarting { server: key.clone(), attempt: slot.restarts, delay });
        // wake the UI when the backoff elapses (no idle timers otherwise)
        let waker = self.waker.clone();
        let _ = std::thread::Builder::new().name("lsp-backoff".into()).spawn(move || {
            std::thread::sleep(delay);
            waker();
        });
    }

    fn start_slot(&mut self, key: &ServerKey, restart: bool) {
        let settings = self.settings_for(&key.root);
        let limits = self.limits_for_server(key);
        let Some(slot) = self.servers.get_mut(key) else { return };
        slot.restart_at = None;
        slot.stopping = None;
        let mut config = slot.config.clone();
        slot.own = false;
        slot.program = None;
        if let Some(check) = &self.command_check {
            match check_first(check, &mut config, &key.root) {
                Ok(program) => {
                    slot.own = self.own_programs.as_ref().is_some_and(|own| own(&program));
                    slot.program = Some(program.clone());
                    config.command = program.to_string_lossy().into_owned();
                }
                Err(crate::ProgramError::NotFound(why)) => {
                    slot.status = ServerStatus::NotInstalled;
                    log::warn!("language server `{}` not installed: {why}", slot.config.command);
                    self.pending_events.push(ManagerEvent::ServerNotInstalled { server: key.clone(), command: slot.config.command.clone() });
                    return;
                }
                Err(crate::ProgramError::Refused(reason)) => {
                    slot.status = ServerStatus::GivenUp;
                    log::warn!("language server `{}` refused: {reason}", slot.config.command);
                    self.pending_events.push(ManagerEvent::ServerRefused {
                        server: key.clone(),
                        command: slot.config.command.clone(),
                        reason,
                    });
                    return;
                }
            }
        }
        match LspClient::start(config, key.root.clone(), self.waker.clone()) {
            Ok(client) => {
                if !settings.is_null() {
                    client.set_settings(settings);
                }
                if limits.os_cap && let Some(h) = limits.hard_rss {
                    client.set_os_memory_limit(h.saturating_mul(OS_CAP_FACTOR));
                }
                let sup_id = self.sup.register_with(client.probe(), limits);
                client.set_activity_hook(self.sup.toucher(sup_id));
                slot.sup_id = Some(sup_id);
                slot.client = Some(client);
                slot.status = ServerStatus::Running;
                let documents = if restart { slot.docs.values().map(|(u, _)| u.clone()).collect() } else { vec![] };
                self.pending_events.push(ManagerEvent::ServerStarted { server: key.clone(), restart, documents });
            }
            // The file is there (it was just checked) and the system cannot execute it: no
            // loader for it, another architecture, a file system that runs nothing. Any other
            // spawn failure (no memory, too many processes or files, a file still being
            // written) may pass: it is handled below like every failed start.
            Err(e) if slot.own && key.root.is_dir() && e.chain().any(|c| c.downcast_ref::<std::io::Error>().is_some_and(cannot_execute)) => {
                let reason = e.chain().last().map(|c| c.to_string()).unwrap_or_else(|| format!("{e:#}"));
                let mut evs = Vec::new();
                self.cannot_run(key, reason, &mut evs);
                self.pending_events.extend(evs);
            }
            Err(e) if is_not_found(&e) && key.root.is_dir() => {
                slot.status = ServerStatus::NotInstalled;
                log::warn!("language server `{}` not installed: {e:#}", slot.config.command);
                self.pending_events.push(ManagerEvent::ServerNotInstalled {
                    server: key.clone(),
                    command: slot.config.command.clone(),
                });
            }
            Err(e) => {
                log::warn!("failed to start language server: {e:#}");
                let mut evs = Vec::new();
                let reason = format!("{e:#}");
                self.on_crash(key, reason, &mut evs);
                self.pending_events.extend(evs);
            }
        }
    }

    /// Gracefully stop every server (blocking, bounded by `shutdown_timeout`).
    /// Do not call on the UI thread; see [`shutdown_blocking`](Self::shutdown_blocking).
    pub fn shutdown(&mut self) {
        let timeout = self.options.shutdown_timeout;
        self.shutdown_blocking(timeout);
    }

    /// Stop every server in parallel and wait until each is gone. `timeout`
    /// applies to each step of the per-server handshake (`shutdown` reply,
    /// exit, then kill), so an unresponsive server costs about `2 * timeout`
    /// plus a short kill grace period in total. Intended for application exit
    /// (a detached shutdown would be cut off by process exit and could leave
    /// orphans); never call it on the UI thread otherwise.
    pub fn shutdown_blocking(&mut self, timeout: Duration) {
        // Stops already running detached (restart, memory kill, idle shutdown) are cut off
        // by process exit just like a drop would be: wait for them as well.
        let inflight: Vec<Arc<AtomicBool>> = self.servers.values_mut().filter_map(|s| s.stopping.take()).collect();
        let handles = self.spawn_shutdowns(timeout);
        for h in handles {
            let _ = h.join();
        }
        let deadline = Instant::now() + timeout * 2 + Duration::from_millis(500);
        for flag in inflight {
            while !flag.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }

    fn spawn_shutdowns(&mut self, timeout: Duration) -> Vec<std::thread::JoinHandle<()>> {
        let mut handles = Vec::new();
        for slot in self.servers.values_mut() {
            if let Some(id) = slot.sup_id.take() {
                self.sup.unregister(id);
            }
            if let Some(c) = slot.client.take()
                && let Ok(h) = std::thread::Builder::new()
                    .name("lsp-stop".into())
                    .spawn(move || c.shutdown_blocking(timeout))
            {
                handles.push(h);
            }
        }
        handles
    }
}

impl Drop for LspManager {
    /// Never blocks: each server's graceful shutdown continues on a detached
    /// thread (kill after `shutdown_timeout` per step, so no orphan remains
    /// as long as the process lives). Call
    /// [`shutdown_blocking`](LspManager::shutdown_blocking) before the process
    /// exits to guarantee the servers are gone.
    fn drop(&mut self) {
        let timeout = self.options.shutdown_timeout;
        drop(self.spawn_shutdowns(timeout)); // detach
    }
}

/// Stop a client on a detached thread (graceful, then kill of the whole tree). The flag is
/// set and the UI woken when the process tree is gone.
fn detach_stop(client: crate::LspClient, timeout: Duration, waker: Waker) -> Arc<AtomicBool> {
    let done = Arc::new(AtomicBool::new(false));
    let d2 = done.clone();
    let w2 = waker.clone();
    let spawned = std::thread::Builder::new().name("lsp-stop".into()).spawn(move || {
        client.shutdown_blocking(timeout);
        d2.store(true, Ordering::SeqCst);
        w2();
    });
    if spawned.is_err() {
        done.store(true, Ordering::SeqCst); // the client's Drop kills it
    }
    done
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    fn key(n: usize) -> ServerKey {
        ServerKey { language_id: format!("lang{n}"), root: PathBuf::from("/tmp") }
    }

    fn manager() -> LspManager {
        LspManager::new(Vec::new(), Arc::new(|| {}))
    }

    #[test]
    fn same_server_and_kind_coalesce_and_the_newest_wins() {
        let mut m = manager();
        for i in 0..1000u64 {
            m.push_sup_event(SupervisionEvent::ServerMemoryWarning {
                server: key(0),
                usage: ResourceUsage { rss_bytes: i, ..Default::default() },
                limit: 1,
            });
        }
        m.push_sup_event(SupervisionEvent::ServerCpuRecovered { server: key(0) });
        let ev = m.poll_supervision();
        assert_eq!(ev.len(), 2);
        assert!(matches!(&ev[0], SupervisionEvent::ServerMemoryWarning { usage, .. } if usage.rss_bytes == 999));
        assert!(matches!(ev[1], SupervisionEvent::ServerCpuRecovered { .. }));
    }

    #[test]
    fn the_queue_is_capped_and_drops_the_oldest_of_the_same_kind_first() {
        let mut m = manager();
        m.push_sup_event(SupervisionEvent::ServerCpuRecovered { server: key(10_000) });
        for n in 0..1000 {
            m.push_sup_event(SupervisionEvent::ServerMemoryWarning { server: key(n), usage: ResourceUsage::default(), limit: 1 });
        }
        assert!(m.sup_events.len() <= MAX_SUPERVISION_EVENTS);
        let ev = m.poll_supervision();
        assert_eq!(ev.len(), MAX_SUPERVISION_EVENTS);
        // the other kind survived; the survivors of the flooded kind are the newest ones
        assert!(ev.iter().any(|e| matches!(e, SupervisionEvent::ServerCpuRecovered { .. })));
        let newest = ev.iter().filter_map(|e| match e {
            SupervisionEvent::ServerMemoryWarning { server, .. } => Some(server.language_id.clone()),
            _ => None,
        });
        assert!(newest.clone().any(|l| l == "lang999") && !newest.clone().any(|l| l == "lang0"));
        assert!(m.poll_supervision().is_empty());
    }
}
