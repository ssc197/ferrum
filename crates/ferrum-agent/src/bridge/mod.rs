//! Built-in bridges: Ferrum speaks ONE agent protocol (ACP) to every agent. For agents whose
//! native interface is not ACP (Codex `app-server`, Claude Code's stream-json), Ferrum
//! spawns the user's own native binary and an in-process translator ([`Bridge`]) presents
//! it to the existing ACP client ([`crate::connection::AgentConnection`]) as if it were an
//! ACP agent. No Node.js, no downloaded adapter.
//!
//! Seam ([`bridge_transport`]): the native child is spawned and supervised exactly like an
//! ACP agent ([`crate::transport::spawn_local`]: process group / job object, kill-on-drop).
//! Its stdio is then wrapped into a new [`Transport`] whose
//! * writer (driven by the connection's existing `acp-write` thread) hands every ACP line
//!   from the client to [`Bridge::on_client`] and QUEUES the native lines it returns for
//!   the child (bounded, never a blocking write: [`ChildWriter`]);
//! * reader (read by the connection's existing `acp-read` thread) yields the ACP lines the
//!   bridge produced, from a bounded channel fed by `bridge-read`, which reads the child's
//!   stdout line by line (bounded, [`LineReader`]) into [`Bridge::on_agent_line`];
//! * the child's stdin is written by its own thread (`bridge-write`) from that queue: no
//!   lock is ever held across a read from or a write to the child, so a child that stops
//!   reading blocks neither the client, nor the other direction, nor a kill. A full queue
//!   = the child stopped responding: the bridge gives up visibly and the tree is killed;
//! * stderr is drained by the seam (`bridge-err`): a byte count at debug level; the text
//!   only at trace level with `FERRUM_AGENT_STDERR=1` (it can carry account details).
//!
//! Energy / backpressure: every thread blocks in the OS or on a channel when idle (zero
//! wakeups). The channel to the client is bounded: when the UI stops draining, the
//! connection's reader stops reading, the channel fills, `bridge-read` stops reading the
//! child's stdout and the child blocks writing it, as without a bridge. The message size
//! limit applies to native lines (`max_line`) and, unchanged, to the ACP lines.
//!
//! Bridges are pure state machines (no threads, clocks or processes): everything they do
//! is a return value. They are driven under one mutex, so calls never overlap.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use serde_json::{Value, json};

use crate::jsonrpc::{self, Line, LineReader};
use crate::transport::{ExitInfo, SpawnSpec, Supervisor, Transport};
use crate::util::lock;

pub mod claude;
pub mod codex;
pub mod paths;

/// What a bridge wants done.
#[derive(Clone, Debug, PartialEq)]
pub enum BridgeOut {
    /// A complete ACP JSON-RPC message for Ferrum's ACP client (`"jsonrpc": "2.0"` is
    /// added when missing).
    ToClient(Value),
    /// One line for the native agent's stdin, without the newline.
    ToAgent(String),
    /// The bridge cannot continue: the native process tree is stopped (the client sees
    /// the agent exit). Emit a user-facing explanation as `ToClient` first.
    Fatal(String),
}

/// The ACP extension request of both built-in bridges for a message INTO the running turn
/// (`{"sessionId", "prompt": [content blocks]}` -> `{}`): Claude Code gets a stream-JSON
/// user message with `priority: "next"`, Codex `turn/steer`. No running turn: an error
/// (`INVALID_REQUEST`); an agent without it answers METHOD_NOT_FOUND. Either way the app
/// falls back to Stop, then send.
pub const STEER_METHOD: &str = "_ferrum/steer";

/// The Codex bridge's chat-history request (`{"op": "list", "cwd"}` / `{"op": "read" |
/// "delete", "sessionId"}`), answered with `crate::history` JSON (`Listing` / `Transcript`
/// / `{}`); asks Codex's `thread/list` / `thread/read` / `thread/delete` (no model call).
pub const HISTORY_METHOD: &str = "_ferrum/history";

/// How to start a native agent (the bridge's part of the spawn: fixed args, extra env, an
/// optional working directory). `program` is the absolute path resolved by the registry.
/// `env` may hold a per-chat secret (the Vault address): `Debug` prints its names only.
#[derive(Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
    pub cwd: Option<PathBuf>,
    /// The user-chosen modes this launch passes (see `SpawnSpec::chosen_modes`).
    pub chosen_modes: Vec<String>,
}

impl std::fmt::Debug for LaunchSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchSpec")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("env", &self.env.iter().map(|(k, _)| k).collect::<Vec<_>>())
            .field("cwd", &self.cwd)
            .field("chosen_modes", &self.chosen_modes)
            .finish()
    }
}

/// A translator between Ferrum's ACP client and one native agent process.
pub trait Bridge: Send {
    /// Lines the bridge wants to send to the native agent right after spawn (may be empty).
    fn on_start(&mut self) -> Vec<BridgeOut>;
    /// One ACP JSON-RPC message from Ferrum's ACP client (request, response or notification).
    fn on_client(&mut self, msg: serde_json::Value) -> Vec<BridgeOut>;
    /// One line from the native agent's stdout.
    fn on_agent_line(&mut self, line: &str) -> Vec<BridgeOut>;
    /// The native agent exited.
    fn on_agent_exit(&mut self, code: Option<i32>) -> Vec<BridgeOut>;
    /// The native agent stopped reading its input (its queue is full): the seam kills its
    /// tree next; the bridge can say so in its last words.
    fn on_agent_stalled(&mut self) -> Vec<BridgeOut> {
        Vec::new()
    }
}

/// The built-in bridges (registry: `AgentKind::Native { bridge, program }`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BridgeKind {
    /// `codex app-server` (JSON-RPC over stdio, see [`codex`]).
    Codex,
    /// Claude Code (stream-json, see [`claude`]): one `claude` process PER SESSION, so it
    /// is not a [`Bridge`] over one child; [`spawn_native`] starts it through
    /// [`claude::seam`].
    Claude,
}

/// Options a bridge is created with.
#[derive(Clone, Default)]
pub struct BridgeOptions {
    /// Ferrum's version (sent as `clientInfo.version`).
    pub client_version: String,
    /// Launch options of the Claude bridge (limits, mode, model).
    pub claude: claude::ClaudeOptions,
    /// How the bridges read files to show old text. `None`: [`paths::RootsFileView`]
    /// (the session's workspace roots, regular files, size-bounded). The app plugs
    /// Ferrum's policy in here.
    pub file_view: Option<Arc<dyn paths::FileView>>,
    /// The project-configuration gate for the processes a
    /// bridge starts by itself: the Claude bridge checks it right before EVERY `claude` it
    /// starts (a second chat, the inline session, a resume after an exit or an eviction).
    /// The Codex bridge starts its one process when the connection starts (the app gates
    /// that start) and never restarts it.
    pub gate: Option<Arc<crate::project_config::SpawnGate>>,
    /// Where the native processes run and how their host is asked (default: this machine).
    pub host: HostSeams,
}

/// The seams to the host the native agent runs on (see [`crate::hostops`]). The default
/// is this machine.
#[derive(Clone, Default)]
pub struct HostSeams {
    /// Starts the native processes (`None`: [`crate::hostops::LocalSpawner`]).
    pub spawner: Option<Arc<dyn crate::hostops::Spawner>>,
    /// Runs the CLI feature probes (`None`: [`crate::registry::StdRunner`]).
    pub runner: Option<Arc<dyn crate::registry::ProbeRunner + Send + Sync>>,
    /// The host's path rules.
    pub rules: crate::pathrules::PathRules,
}

impl std::fmt::Debug for BridgeOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BridgeOptions")
            .field("client_version", &self.client_version)
            .field("claude", &self.claude)
            .field("file_view", &self.file_view.is_some())
            .field("gate", &self.gate.is_some())
            .field("remote_spawner", &self.host.spawner.is_some())
            .field("rules", &self.host.rules)
            .finish()
    }
}

impl BridgeKind {
    pub fn id(&self) -> &'static str {
        match self {
            BridgeKind::Codex => "codex",
            BridgeKind::Claude => "claude",
        }
    }

    /// How to launch the native binary at `program`.
    pub fn launch(&self, program: &Path) -> LaunchSpec {
        match self {
            BridgeKind::Codex => codex::launch(program),
            BridgeKind::Claude => LaunchSpec { program: program.to_path_buf(), args: vec![], env: vec![], cwd: None, chosen_modes: Vec::new() },
        }
    }

    /// A fresh translator for one connection.
    pub fn create(&self, opts: &BridgeOptions) -> Box<dyn Bridge> {
        match self {
            BridgeKind::Codex => Box::new(codex::CodexBridge::new(opts)),
            BridgeKind::Claude => Box::new(Unavailable("Claude Code runs one process per session: start it with `bridge::spawn_native`".into())),
        }
    }
}

/// Merge a bridge's [`LaunchSpec`] into the registry's spawn spec (program, environment,
/// working directory already resolved there): the bridge's args come AFTER the spec's own
/// (an `env` script's interpreter runs `<interpreter> [..] <script>`: dropping them would run
/// the interpreter on a file named like the first bridge arg in the folder), its env is
/// appended, its cwd (if any) replaces the process cwd.
pub fn native_spawn_spec(kind: BridgeKind, mut spec: SpawnSpec) -> SpawnSpec {
    let l = kind.launch(&spec.program);
    spec.program = l.program;
    spec.args.extend(l.args);
    spec.env.set.extend(l.env);
    if let Some(c) = l.cwd {
        spec.cwd = c;
    }
    spec
}

/// A bridge that refuses to start (a kind not available in this build).
pub struct Unavailable(pub String);

impl Bridge for Unavailable {
    fn on_start(&mut self) -> Vec<BridgeOut> {
        Vec::new()
    }
    fn on_client(&mut self, msg: Value) -> Vec<BridgeOut> {
        match msg.get("id") {
            Some(id) if msg.get("method").is_some() => vec![BridgeOut::ToClient(error_response(id, jsonrpc::codes::INTERNAL_ERROR, &self.0))],
            _ => Vec::new(),
        }
    }
    fn on_agent_line(&mut self, _: &str) -> Vec<BridgeOut> {
        Vec::new()
    }
    fn on_agent_exit(&mut self, _: Option<i32>) -> Vec<BridgeOut> {
        Vec::new()
    }
}

// ---------------------------------------------------------------- effort levels

/// At most this many effort levels are read per model.
pub(crate) const MAX_EFFORT_LEVELS: usize = 12;

/// An effort level the agent listed, usable as a config option value and in a settings
/// object: letters, digits, `-` and `_` (the word `default` is the picker's own entry).
pub(crate) fn valid_effort(l: &str) -> bool {
    !l.is_empty() && l.len() <= 32 && l != "default" && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// An effort level's name in the picker (sentence case).
pub(crate) fn effort_name(level: &str) -> String {
    if level == "xhigh" {
        return "Extra high".into();
    }
    let mut c = level.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

// ---------------------------------------------------------------- ACP message helpers

/// `{"jsonrpc":"2.0","id":..,"result":..}`
pub fn response(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

/// `{"jsonrpc":"2.0","id":..,"error":{code,message}}`
pub fn error_response(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

pub fn notification(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": method, "params": params })
}

pub fn request(id: &Value, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

/// A `session/update` notification.
pub fn session_update(session_id: &str, update: Value) -> Value {
    notification("session/update", json!({ "sessionId": session_id, "update": update }))
}

// ---------------------------------------------------------------- the seam

/// Lines queued for one native child's stdin.
pub const NATIVE_QUEUE: usize = 1024;

/// What happened to a line pushed to a [`ChildWriter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Push {
    Queued,
    /// The queue is full: the child stopped reading.
    Full,
    /// The writer is gone (the child's stdin is closed).
    Gone,
}

/// A bounded queue in front of a child's stdin, written by its own thread. Pushing never
/// blocks; dropping it lets the thread write what is queued and then close the stdin
/// (EOF). The thread blocks on the queue or in the OS: no wakeups when idle.
pub struct ChildWriter {
    tx: Sender<String>,
}

impl ChildWriter {
    pub fn push(&self, mut line: String) -> Push {
        // a native line never contains a raw newline (JSON escapes them)
        line.retain(|c| c != '\n' && c != '\r');
        line.push('\n');
        match self.tx.try_send(line) {
            Ok(()) => Push::Queued,
            Err(crossbeam_channel::TrySendError::Full(_)) => Push::Full,
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => Push::Gone,
        }
    }
}

/// Start the writer thread of a child's stdin (`name`), with a queue of `cap` lines.
pub fn child_writer(name: &str, mut w: Box<dyn Write + Send>, cap: usize) -> std::io::Result<ChildWriter> {
    let (tx, rx) = crossbeam_channel::bounded::<String>(cap.max(1));
    std::thread::Builder::new().name(name.into()).spawn(move || {
        while let Ok(l) = rx.recv() {
            if w.write_all(l.as_bytes()).and_then(|_| w.flush()).is_err() {
                log::debug!("bridge: a native agent's stdin closed");
                break;
            }
        }
        // the queue closed (or the pipe broke): dropping `w` closes the child's stdin
    })?;
    Ok(ChildWriter { tx })
}

/// Remove account fields from a native message (captures of live conformance checks):
/// every member named like an account, e-mail or organization, at any depth.
pub fn redact_account(v: &mut Value) {
    const KEYS: [&str; 10] = ["account", "email", "emailAddress", "organization", "organizationName", "organizationUuid", "organization_uuid", "accountUuid", "account_uuid", "planType"];
    match v {
        Value::Object(m) => {
            m.retain(|k, _| !KEYS.iter().any(|x| k.eq_ignore_ascii_case(x)));
            for x in m.values_mut() {
                redact_account(x);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(redact_account),
        _ => {}
    }
}

/// Drain a native agent's stderr on its own thread: a byte count at debug level; the text
/// only at trace level and only with `FERRUM_AGENT_STDERR=1` (it can carry account details).
pub fn drain_stderr(thread: &str, what: &'static str, err: Box<dyn Read + Send>) {
    let text = std::env::var_os("FERRUM_AGENT_STDERR").is_some_and(|v| v == "1");
    let _ = std::thread::Builder::new().name(thread.into()).spawn(move || {
        let mut r = LineReader::new(err, 8 * 1024);
        while let Ok(Some(l)) = r.next_line() {
            match l {
                Line::Message(b) => {
                    log::debug!("{what} stderr: {} bytes", b.len());
                    if text {
                        log::trace!("{what} stderr: {}", String::from_utf8_lossy(&b));
                    }
                }
                Line::TooLong(n) => log::debug!("{what} stderr: a line of {n} bytes"),
            }
        }
    });
}

/// Counters of one bridged connection (tests, diagnostics).
#[derive(Debug, Default)]
pub struct BridgeStats {
    pub agent_lines: AtomicU64,
    pub agent_lines_too_long: AtomicU64,
    pub client_messages: AtomicU64,
    pub to_client: AtomicU64,
    pub to_agent: AtomicU64,
}

/// Capacity (messages) of the channel from the bridge to the ACP client's reader.
const TO_CLIENT_CAP: usize = 256;

struct Seam {
    bridge: Mutex<Box<dyn Bridge>>,
    /// The child's stdin queue (locked only for a non-blocking push).
    stdin: Mutex<Option<ChildWriter>>,
    to_client: Mutex<Option<Sender<Vec<u8>>>>,
    supervisor: Option<Arc<dyn Supervisor>>,
    fatal: AtomicBool,
    stats: Arc<BridgeStats>,
    /// Set when `bridge-read` has delivered everything (EOF + `on_agent_exit`).
    done: Mutex<bool>,
    done_cv: Condvar,
}

impl Seam {
    /// Drive the bridge once and carry out what it returned, in order: ACP lines go to the
    /// client's channel, native lines to the child's queue (both in the bridge's order).
    /// Nothing here blocks on the child.
    fn drive(&self, f: impl FnOnce(&mut dyn Bridge) -> Vec<BridgeOut>) {
        let mut b = lock(&self.bridge);
        let outs = f(&mut **b);
        let mut fatal: Option<String> = None;
        for o in outs {
            match o {
                BridgeOut::ToClient(mut v) => {
                    if let Value::Object(m) = &mut v
                        && !m.contains_key("jsonrpc")
                    {
                        m.insert("jsonrpc".into(), json!("2.0"));
                    }
                    let tx = lock(&self.to_client).clone();
                    if let Some(tx) = tx
                        && tx.send(jsonrpc::encode(&v)).is_ok()
                    {
                        self.stats.to_client.fetch_add(1, Ordering::Relaxed);
                    }
                }
                BridgeOut::ToAgent(l) => {
                    let pushed = lock(&self.stdin).as_ref().map(|w| w.push(l));
                    match pushed {
                        Some(Push::Queued) => {
                            self.stats.to_agent.fetch_add(1, Ordering::Relaxed);
                        }
                        Some(Push::Full) if fatal.is_none() => {
                            fatal = Some("the agent stopped reading its input".into());
                            let _ = b.on_agent_stalled();
                        }
                        _ => {}
                    }
                }
                BridgeOut::Fatal(m) => fatal = Some(m),
            }
        }
        drop(b);
        if let Some(m) = fatal {
            self.fail(&m);
        }
    }

    fn fail(&self, why: &str) {
        if self.fatal.swap(true, Ordering::SeqCst) {
            return;
        }
        log::warn!("bridge: giving up: {why}");
        *lock(&self.stdin) = None;
        match &self.supervisor {
            Some(s) => s.kill(),
            // no process: end the client's stream
            None => *lock(&self.to_client) = None,
        }
    }

    fn mark_done(&self) {
        *lock(&self.done) = true;
        self.done_cv.notify_all();
    }
}

/// The client-facing writer: ACP lines in, native lines out.
struct SeamWriter {
    seam: Arc<Seam>,
    buf: Vec<u8>,
}

impl Write for SeamWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        while let Some(i) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=i).collect();
            let line = &line[..line.len() - 1];
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            match serde_json::from_slice::<Value>(line) {
                Ok(v) => {
                    self.seam.stats.client_messages.fetch_add(1, Ordering::Relaxed);
                    self.seam.drive(|b| b.on_client(v));
                }
                Err(e) => log::warn!("bridge: unparseable line from the ACP client: {e}"),
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for SeamWriter {
    fn drop(&mut self) {
        // The client closed its side: close the native agent's stdin (it exits).
        *lock(&self.seam.stdin) = None;
    }
}

/// The client-facing reader: the ACP lines the bridge produced.
struct SeamReader {
    rx: Receiver<Vec<u8>>,
    cur: Vec<u8>,
    pos: usize,
}

impl Read for SeamReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.cur.len() {
            match self.rx.recv() {
                Ok(b) => {
                    self.cur = b;
                    self.pos = 0;
                }
                Err(_) => return Ok(0), // EOF
            }
        }
        let n = out.len().min(self.cur.len() - self.pos);
        out[..n].copy_from_slice(&self.cur[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// The supervisor the connection sees: the native child's, except that "exited" also
/// waits (bounded) for `bridge-read` to deliver the bridge's last words, so they reach the
/// client before the connection reports the exit.
struct SeamSupervisor {
    inner: Arc<dyn Supervisor>,
    seam: Arc<Seam>,
}

impl Supervisor for SeamSupervisor {
    fn wait_exit(&self) {
        self.inner.wait_exit();
        let mut d = lock(&self.seam.done);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !*d {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            d = self.seam.done_cv.wait_timeout(d, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
    fn reap(&self) -> ExitInfo {
        self.inner.reap()
    }
    fn kill(&self) {
        self.inner.kill()
    }
    fn pid(&self) -> Option<u32> {
        self.inner.pid()
    }
    fn sample_usage(&self) -> Option<ferrum_platform::process::TreeUsage> {
        self.inner.sample_usage()
    }
    fn set_memory_limit(&self, bytes: u64) -> bool {
        self.inner.set_memory_limit(bytes)
    }
}

/// Wrap a native agent's transport (a supervised child from
/// [`crate::transport::spawn_local`], or in-memory pipes in tests) so that it speaks ACP
/// through `bridge`. `max_line`: longest accepted native line (longer ones are skipped and
/// counted). Starts one thread (`bridge-read`).
pub fn bridge_transport(native: Transport, bridge: Box<dyn Bridge>, max_line: usize) -> std::io::Result<Transport> {
    bridge_transport_with_stats(native, bridge, max_line).map(|(t, _)| t)
}

/// [`bridge_transport`] that also returns the seam's counters.
pub fn bridge_transport_with_stats(
    native: Transport,
    bridge: Box<dyn Bridge>,
    max_line: usize,
) -> std::io::Result<(Transport, Arc<BridgeStats>)> {
    let Transport { reader, writer, stderr, supervisor } = native;
    let (tx, rx) = crossbeam_channel::bounded::<Vec<u8>>(TO_CLIENT_CAP);
    let stats = Arc::new(BridgeStats::default());
    let stdin = match child_writer("bridge-write", writer, NATIVE_QUEUE) {
        Ok(w) => w,
        Err(e) => {
            if let Some(sup) = &supervisor {
                sup.kill();
            }
            return Err(e);
        }
    };
    if let Some(err) = stderr {
        drain_stderr("bridge-err", "native agent", err);
    }
    let seam = Arc::new(Seam {
        bridge: Mutex::new(bridge),
        stdin: Mutex::new(Some(stdin)),
        to_client: Mutex::new(Some(tx)),
        supervisor: supervisor.clone(),
        fatal: AtomicBool::new(false),
        stats: stats.clone(),
        done: Mutex::new(false),
        done_cv: Condvar::new(),
    });
    seam.drive(|b| b.on_start());
    let s = seam.clone();
    let spawned = std::thread::Builder::new().name("bridge-read".into()).spawn(move || {
        let mut r = LineReader::new(reader, max_line);
        loop {
            match r.next_line() {
                Ok(Some(Line::Message(bytes))) => {
                    s.stats.agent_lines.fetch_add(1, Ordering::Relaxed);
                    let line = String::from_utf8_lossy(&bytes);
                    s.drive(|b| b.on_agent_line(&line));
                }
                Ok(Some(Line::TooLong(n))) => {
                    s.stats.agent_lines_too_long.fetch_add(1, Ordering::Relaxed);
                    log::warn!("bridge: native line of {n} bytes exceeds the {max_line} byte limit; dropped");
                }
                Ok(None) => break,
                Err(e) => {
                    log::warn!("bridge: native read error: {e}");
                    break;
                }
            }
        }
        // EOF: the agent closed its stdout (it is exiting). Its exit code, if supervised.
        let code = match &s.supervisor {
            Some(sup) => {
                sup.wait_exit();
                sup.reap().code
            }
            None => None,
        };
        s.drive(|b| b.on_agent_exit(code));
        *lock(&s.to_client) = None; // EOF for the client after the last words
        s.mark_done();
    });
    if let Err(e) = spawned {
        if let Some(sup) = &supervisor {
            sup.kill();
        }
        return Err(e);
    }
    let sup: Option<Arc<dyn Supervisor>> =
        supervisor.map(|inner| Arc::new(SeamSupervisor { inner, seam: seam.clone() }) as Arc<dyn Supervisor>);
    Ok((
        Transport {
            reader: Box::new(SeamReader { rx, cur: Vec::new(), pos: 0 }),
            writer: Box::new(SeamWriter { seam, buf: Vec::new() }),
            stderr: None,
            supervisor: sup,
        },
        stats,
    ))
}

/// Spawn a native agent locally and bridge it (`spec` from
/// [`crate::registry::spawn_spec`]; the bridge's launch args are applied here).
pub fn spawn_native(kind: BridgeKind, spec: &SpawnSpec, opts: &BridgeOptions, max_line: usize) -> anyhow::Result<Transport> {
    if kind == BridgeKind::Claude {
        return claude::spawn_on(spec, &opts.claude, opts.file_view.clone(), opts.gate.clone(), max_line, &opts.host);
    }
    let spec = native_spawn_spec(kind, spec.clone());
    // One process per connection, started here: the app's gate decided this start; a
    // remote host checks the gate again in the same step as the spawn.
    let spawner = crate::hostops::spawner_or_local(opts.host.spawner.as_ref());
    let gate = opts.gate.as_deref().filter(|_| opts.host.spawner.is_some());
    let t = spawner.spawn(&spec, gate, &|| false).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(bridge_transport(t, kind.create(opts), max_line)?)
}

#[cfg(test)]
mod tests;
