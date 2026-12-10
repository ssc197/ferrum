//! One ACP connection: JSON-RPC over a [`Transport`], reader / writer / waiter threads,
//! a bounded, coalescing event queue drained by the UI thread with [`AgentConnection::poll`]
//! after the [`Waker`] fires.
//!
//! Energy and memory rules:
//! * The waker fires once when the queue goes from "drained" to "has events", and at most
//!   once per `min_wake_interval`: a flood of updates costs the UI one wake per frame, not
//!   one per message. A UI that stops polling gets no further wakes.
//! * The queue is bounded in bytes and events. When full, the reader thread stops reading
//!   (the agent blocks writing to its stdout): a stalled UI does not grow memory.
//!   Consecutive text chunks of one message are appended, consecutive updates of one tool
//!   call are merged, before they count against the budget.
//! * Idle (no messages, no request deadlines) every thread blocks in the OS: zero wakeups.
//!
//! Every message from the agent is untrusted (see [`crate::jsonrpc`], [`crate::protocol`]).

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use crossbeam_channel::Sender;
use serde_json::{Value, json};

use crate::jsonrpc::{self, Id, Incoming, Line, LineReader, RpcError, codes};
use crate::protocol::{self, AgentInit, ClientCapabilities, ContentBlock, SessionUpdate};
use crate::transport::{ExitInfo, Supervisor, Transport};
use crate::util::lock;

/// Wake callback.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// Id of a request this client sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ReqId(pub i64);

/// Connection limits and identity.
#[derive(Clone, Debug)]
pub struct ConnectionConfig {
    pub client_name: String,
    pub client_version: String,
    pub capabilities: ClientCapabilities,
    /// Longest accepted line from the agent; longer ones are skipped.
    pub max_message_bytes: usize,
    /// Queue budget: approximate bytes of undrained events.
    pub max_queue_bytes: usize,
    /// Queue budget: undrained events.
    pub max_queue_events: usize,
    /// Minimum time between two wakes.
    pub min_wake_interval: Duration,
    /// Deadline for `initialize`.
    pub init_timeout: Duration,
    /// Sees the agent's complete lines BEFORE they are queued for the UI, on a thread of
    /// its own (`acp-facts`), in batches: every line that arrived while the previous batch
    /// was being looked at (at most [`INSPECT_BATCH`]). It may block (bounded): the lines
    /// are delivered in order after it returned, and the agent's output waits behind it (the
    /// queue to it is bounded). A window on a remote host fetches the facts of the paths
    /// the messages name here, in ONE round trip per batch, so that the UI thread's policy
    /// checks never wait on the link and a flood of messages costs a few round trips, not
    /// one each.
    pub inspect: Option<Inspect>,
}

/// See [`ConnectionConfig::inspect`].
#[derive(Clone)]
pub struct Inspect(pub Arc<InspectFn>);

/// What an [`Inspect`] runs on a batch of lines.
pub type InspectFn = dyn Fn(&[Vec<u8>]) + Send + Sync;

/// Most lines one [`ConnectionConfig::inspect`] call sees (also the queue in front of it).
pub const INSPECT_BATCH: usize = 256;

impl std::fmt::Debug for Inspect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Inspect")
    }
}

impl Default for ConnectionConfig {
    fn default() -> Self {
        ConnectionConfig {
            client_name: "ferrum".into(),
            client_version: env!("CARGO_PKG_VERSION").into(),
            capabilities: ClientCapabilities { read_text_file: true, write_text_file: true, terminal: true },
            max_message_bytes: 16 << 20,
            max_queue_bytes: 8 << 20,
            max_queue_events: 20_000,
            min_wake_interval: Duration::from_millis(16),
            init_timeout: Duration::from_secs(60),
            inspect: None,
        }
    }
}

/// What the connection reports to the UI thread.
#[derive(Clone, Debug, PartialEq)]
pub enum AgentEvent {
    /// `initialize` succeeded and the agent speaks protocol version 1.
    Ready(AgentInit),
    /// The connection could not be established (handshake error, version mismatch); the
    /// agent is being stopped.
    Failed(String),
    /// The answer to a request sent with [`AgentConnection::request`]. `local`: the
    /// transport produced it (the agent exited or never answered in time), not the agent.
    Response { id: ReqId, method: String, local: bool, result: Result<Value, RpcError> },
    /// A request from the agent (`fs/*`, `terminal/*`, `session/request_permission`):
    /// answer it with [`AgentConnection::respond`].
    Request { id: Id, method: String, params: Value },
    /// A parsed `session/update`.
    Update { session_id: String, update: SessionUpdate },
    /// The agent withdrew one of its requests (`$/cancel_request`).
    CancelRequest { id: Id },
    /// Any other notification (extensions such as `_auth/status_update`); params capped.
    Notification { method: String, params: Value },
    /// The agent sent something unusable (counted; reported at a bounded rate).
    ProtocolError(String),
    /// The agent process is gone. `expected`: we stopped it.
    Exited { info: ExitInfo, expected: bool },
}

impl AgentEvent {
    fn cost(&self) -> usize {
        match self {
            AgentEvent::Update { update, .. } => update.cost(),
            AgentEvent::Request { params, .. } | AgentEvent::Notification { params, .. } => 256 + approx_size(params),
            AgentEvent::Response { result: Ok(v), .. } => 256 + approx_size(v),
            _ => 256,
        }
    }
}

fn approx_size(v: &Value) -> usize {
    match v {
        Value::String(s) => s.len() + 8,
        Value::Array(a) => 8 + a.iter().map(approx_size).sum::<usize>(),
        Value::Object(o) => 8 + o.iter().map(|(k, v)| k.len() + approx_size(v)).sum::<usize>(),
        _ => 8,
    }
}

/// Counters (tests, diagnostics).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConnStats {
    pub wakes: u64,
    pub messages_in: u64,
    pub messages_out: u64,
    pub coalesced: u64,
    pub protocol_errors: u64,
    pub queue_peak_bytes: u64,
    pub queue_peak_events: u64,
    pub backpressure_waits: u64,
    /// Iterations of the timer thread (each is one wakeup of it): flat while idle.
    pub ticks: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Starting,
    Ready,
    Dead,
}

struct Queue {
    events: VecDeque<AgentEvent>,
    /// For each queued event, the number of the agent line it came from (its first line
    /// when later ones were coalesced into it): in order, like the events.
    lines: VecDeque<u64>,
    /// The last agent line fully handled (its events, if any, are queued).
    handled: u64,
    bytes: usize,
    /// A wake was requested and the UI has not polled since.
    wake_pending: bool,
    closed: bool,
}

struct Pending {
    method: String,
    deadline: Option<Instant>,
}

struct Ticker {
    /// A wake is waiting for `min_wake_interval` to pass.
    wake_requested: bool,
    /// Set (under the lock) by every producer, so a notification sent while the ticker
    /// thread is not waiting is never lost.
    dirty: bool,
    last_wake: Option<Instant>,
    closed: bool,
}

struct Shared {
    cfg: ConnectionConfig,
    queue: Mutex<Queue>,
    /// Signalled when the UI drains (reader backpressure) and when events arrive
    /// (blocking test receive).
    queue_cv: Condvar,
    pending: Mutex<HashMap<i64, Pending>>,
    ticker: Mutex<Ticker>,
    ticker_cv: Condvar,
    writer: Mutex<Option<Sender<Vec<u8>>>>,
    phase: Mutex<Phase>,
    init: Mutex<Option<AgentInit>>,
    supervisor: Option<Arc<dyn Supervisor>>,
    waker: Waker,
    exited: AtomicBool,
    exit_expected: AtomicBool,
    next_id: AtomicI64,
    stats: Mutex<ConnStats>,
    wakes: AtomicU64,
    errors_reported: AtomicU64,
    /// Complete agent lines read from the transport (each gets the next number).
    lines_read: AtomicU64,
    /// The number of the line being handled (what its events are tagged with).
    line_now: AtomicU64,
}

/// One connection to an agent. Dropping it closes the agent's stdin and stops the
/// process tree (after a short grace period, on a detached thread).
pub struct AgentConnection {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for AgentConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentConnection").finish_non_exhaustive()
    }
}

const INIT_ID: i64 = 0;

impl AgentConnection {
    /// Start the reader / writer / waiter threads and send `initialize`. Returns at once;
    /// [`AgentEvent::Ready`] (or `Failed`) arrives through [`AgentConnection::poll`].
    pub fn start(transport: Transport, cfg: ConnectionConfig, waker: Waker) -> Result<AgentConnection> {
        let (wr_tx, wr_rx) = crossbeam_channel::unbounded::<Vec<u8>>();
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue { events: VecDeque::new(), lines: VecDeque::new(), handled: 0, bytes: 0, wake_pending: false, closed: false }),
            queue_cv: Condvar::new(),
            pending: Mutex::new(HashMap::new()),
            ticker: Mutex::new(Ticker { wake_requested: false, dirty: false, last_wake: None, closed: false }),
            ticker_cv: Condvar::new(),
            writer: Mutex::new(Some(wr_tx)),
            phase: Mutex::new(Phase::Starting),
            init: Mutex::new(None),
            supervisor: transport.supervisor.clone(),
            waker,
            exited: AtomicBool::new(false),
            exit_expected: AtomicBool::new(false),
            next_id: AtomicI64::new(1),
            stats: Mutex::new(ConnStats::default()),
            wakes: AtomicU64::new(0),
            errors_reported: AtomicU64::new(0),
            lines_read: AtomicU64::new(0),
            line_now: AtomicU64::new(0),
            cfg,
        });

        let Transport { reader, writer, stderr, supervisor } = transport;
        let mut writer = writer;
        std::thread::Builder::new().name("acp-write".into()).spawn(move || {
            while let Ok(bytes) = wr_rx.recv() {
                if writer.write_all(&bytes).and_then(|_| writer.flush()).is_err() {
                    break;
                }
            }
            // channel closed: dropping `writer` closes the agent's stdin
        })?;
        if let Some(err) = stderr {
            // as the bridges: a byte count at debug; the text only at trace and only with
            // FERRUM_AGENT_STDERR=1 (an agent's stderr can carry account details or keys)
            crate::bridge::drain_stderr("acp-stderr", "agent", err);
        }
        // The inspection stage (see `ConnectionConfig::inspect`): a bounded queue and one
        // thread that blocks on it when idle (no wakeups).
        let stage_done = Arc::new((Mutex::new(shared.cfg.inspect.is_none()), std::sync::Condvar::new()));
        let stage = match shared.cfg.inspect.clone() {
            Some(f) => {
                let (tx, rx) = crossbeam_channel::bounded::<(u64, Vec<u8>)>(INSPECT_BATCH);
                let (ss, done) = (shared.clone(), stage_done.clone());
                std::thread::Builder::new().name("acp-facts".into()).spawn(move || {
                    let mut batch: Vec<Vec<u8>> = Vec::new();
                    let mut nums: Vec<u64> = Vec::new();
                    while let Ok((n, first)) = rx.recv() {
                        batch.clear();
                        nums.clear();
                        batch.push(first);
                        nums.push(n);
                        while batch.len() < INSPECT_BATCH {
                            match rx.try_recv() {
                                Ok((n, l)) => {
                                    batch.push(l);
                                    nums.push(n);
                                }
                                Err(_) => break,
                            }
                        }
                        (f.0)(&batch);
                        for (n, l) in nums.iter().zip(&batch) {
                            ss.handle_line(*n, l);
                        }
                    }
                    // the reader is done and every line was delivered
                    *lock(&done.0) = true;
                    done.1.notify_all();
                    ss.on_exit();
                })?;
                Some(tx)
            }
            None => None,
        };
        let rs = shared.clone();
        std::thread::Builder::new().name("acp-read".into()).spawn(move || {
            let mut r = LineReader::new(reader, rs.cfg.max_message_bytes);
            loop {
                match r.next_line() {
                    Ok(Some(Line::Message(bytes))) => {
                        let n = rs.lines_read.fetch_add(1, Ordering::SeqCst) + 1;
                        match &stage {
                            Some(tx) => {
                                if tx.send((n, bytes)).is_err() {
                                    break;
                                }
                            }
                            None => rs.handle_line(n, &bytes),
                        }
                    }
                    Ok(Some(Line::TooLong(n))) => {
                        rs.protocol_error(format!("message of {n} bytes exceeds the {} byte limit; dropped", rs.cfg.max_message_bytes))
                    }
                    Ok(None) => break,
                    Err(e) => {
                        log::warn!("agent read error: {e}");
                        break;
                    }
                }
            }
            match stage {
                // the stage reports the exit after it delivered what is queued
                Some(tx) => drop(tx),
                None => rs.on_exit(),
            }
        })?;
        if let Some(sup) = supervisor {
            let ws = shared.clone();
            std::thread::Builder::new().name("acp-wait".into()).spawn(move || {
                sup.wait_exit();
                // give the reader a moment to deliver what the agent wrote before exiting
                // (with an inspection stage: until it delivered its queue, bounded)
                let d = lock(&stage_done.0);
                if !*d {
                    let _ = stage_done.1.wait_timeout_while(d, Duration::from_secs(3), |done| !*done);
                } else {
                    drop(d);
                }
                std::thread::sleep(Duration::from_millis(100));
                ws.on_exit();
            })?;
        }
        let ts = shared.clone();
        std::thread::Builder::new().name("acp-tick".into()).spawn(move || ts.ticker_loop())?;

        // initialize
        let c = &shared.cfg;
        let params = json!({
            "protocolVersion": protocol::PROTOCOL_VERSION,
            "clientCapabilities": c.capabilities.to_value(),
            "clientInfo": { "name": c.client_name, "title": "Ferrum", "version": c.client_version }
        });
        lock(&shared.pending).insert(
            INIT_ID,
            Pending { method: "initialize".into(), deadline: Some(Instant::now() + shared.cfg.init_timeout) },
        );
        shared.poke_ticker();
        shared.send(&jsonrpc::request(&Id::Num(INIT_ID), "initialize", params));
        Ok(AgentConnection { shared })
    }

    /// Drain the queued events. Call on the UI thread after the waker fired.
    pub fn poll(&self) -> Vec<AgentEvent> {
        let mut q = lock(&self.shared.queue);
        q.wake_pending = false;
        q.bytes = 0;
        let out: Vec<AgentEvent> = q.events.drain(..).collect();
        q.lines.clear();
        drop(q);
        self.shared.queue_cv.notify_all();
        out
    }

    /// Drain at most `max` events (bounded work per UI frame). Returns whether more are
    /// queued: the caller then polls again soon (no further wake comes for them: the
    /// wake is still pending).
    pub fn poll_max(&self, max: usize) -> (Vec<AgentEvent>, bool) {
        let mut q = lock(&self.shared.queue);
        let n = max.max(1).min(q.events.len());
        let out: Vec<AgentEvent> = q.events.drain(..n).collect();
        let k = n.min(q.lines.len());
        q.lines.drain(..k);
        let more = !q.events.is_empty();
        if more {
            for e in &out {
                q.bytes = q.bytes.saturating_sub(e.cost());
            }
        } else {
            q.bytes = 0;
            q.wake_pending = false;
        }
        drop(q);
        self.shared.queue_cv.notify_all();
        (out, more)
    }

    /// Complete lines of the agent read from its transport so far: the causal mark of "now"
    /// for [`caught_up`](Self::caught_up). Whatever the agent wrote before an effect seen
    /// now (a file it wrote: the watcher's event) is in these lines, as far as this side
    /// can tell (the bytes already received).
    pub fn lines_read(&self) -> u64 {
        self.shared.lines_read.load(Ordering::SeqCst)
    }

    /// Has the UI taken every event of the agent's lines up to number `mark` (a
    /// [`lines_read`](Self::lines_read))? Lines are handled in order, so: line `mark` was
    /// handled and no event of a line up to it is still queued. The watermark the
    /// attribution waits for (attribution); never blocks.
    pub fn caught_up(&self, mark: u64) -> bool {
        let q = lock(&self.shared.queue);
        q.handled >= mark && q.lines.front().is_none_or(|first| *first > mark)
    }

    /// Block until at least one event is queued (or `d` passes), then drain. Tests and
    /// tools only: never on the UI thread.
    pub fn recv_timeout(&self, d: Duration) -> Vec<AgentEvent> {
        let deadline = Instant::now() + d;
        let mut q = lock(&self.shared.queue);
        while q.events.is_empty() && !q.closed {
            let now = Instant::now();
            if now >= deadline {
                return Vec::new();
            }
            q = self.shared.queue_cv.wait_timeout(q, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
        drop(q);
        self.poll()
    }

    /// Send a request. `timeout`: answer with a `TIMED_OUT` error (and send
    /// `$/cancel_request`) if the agent has not answered by then; `None` = no deadline
    /// (prompt turns). Never blocks.
    pub fn request(&self, method: &str, params: Value, timeout: Option<Duration>) -> ReqId {
        let id = self.shared.next_id.fetch_add(1, Ordering::SeqCst);
        if *lock(&self.shared.phase) == Phase::Dead {
            self.shared.push(AgentEvent::Response {
                id: ReqId(id),
                method: method.into(),
                local: true,
                result: Err(RpcError::new(codes::AGENT_EXITED, "the agent is not running")),
            });
            return ReqId(id);
        }
        lock(&self.shared.pending)
            .insert(id, Pending { method: method.into(), deadline: timeout.map(|t| Instant::now() + t) });
        if timeout.is_some() {
            self.shared.poke_ticker();
        }
        self.shared.send(&jsonrpc::request(&Id::Num(id), method, params));
        ReqId(id)
    }

    pub fn notify(&self, method: &str, params: Value) {
        self.shared.send(&jsonrpc::notification(method, params));
    }

    /// Answer a request from the agent.
    pub fn respond(&self, id: &Id, result: Result<Value, RpcError>) {
        self.shared.send(&jsonrpc::response(id, result));
    }

    /// Ask the agent to cancel one of our requests (`$/cancel_request`). The request stays
    /// pending: the agent must still answer it (spec), with a result or `-32800`.
    pub fn cancel_request(&self, id: ReqId) {
        if lock(&self.shared.pending).contains_key(&id.0) {
            self.notify("$/cancel_request", json!({ "requestId": id.0 }));
        }
    }

    pub fn is_pending(&self, id: ReqId) -> bool {
        lock(&self.shared.pending).contains_key(&id.0)
    }

    pub fn is_ready(&self) -> bool {
        *lock(&self.shared.phase) == Phase::Ready
    }

    pub fn is_alive(&self) -> bool {
        *lock(&self.shared.phase) != Phase::Dead
    }

    /// What the agent reported in `initialize` (once ready).
    pub fn init(&self) -> Option<AgentInit> {
        lock(&self.shared.init).clone()
    }

    /// Stop the agent process tree now.
    pub fn kill(&self) {
        self.shared.exit_expected.store(true, Ordering::SeqCst);
        *lock(&self.shared.writer) = None;
        if let Some(s) = &self.shared.supervisor {
            s.kill();
        }
    }

    pub fn stats(&self) -> ConnStats {
        let mut s = lock(&self.shared.stats).clone();
        s.wakes = self.shared.wakes.load(Ordering::SeqCst);
        s
    }

    pub fn supervisor(&self) -> Option<Arc<dyn Supervisor>> {
        self.shared.supervisor.clone()
    }
}

/// How long a stopping agent gets after its stdin closed before its tree is killed.
pub const STOP_BOUND: Duration = Duration::from_secs(1);

impl AgentConnection {
    /// Begin stopping without waiting: stdin is closed (a well-behaved agent exits).
    pub fn begin_stop(&self) {
        self.shared.exit_expected.store(true, Ordering::SeqCst);
        *lock(&self.shared.writer) = None;
    }

    /// Has the agent process exited?
    pub fn has_exited(&self) -> bool {
        self.shared.exited.load(Ordering::SeqCst)
    }
}

impl Drop for AgentConnection {
    fn drop(&mut self) {
        self.shared.exit_expected.store(true, Ordering::SeqCst);
        *lock(&self.shared.writer) = None; // closes stdin: a well-behaved agent exits
        {
            let mut t = lock(&self.shared.ticker);
            t.closed = true;
        }
        self.shared.ticker_cv.notify_all();
        lock(&self.shared.queue).closed = true;
        self.shared.queue_cv.notify_all();
        if let Some(sup) = self.shared.supervisor.clone() {
            let shared = self.shared.clone();
            let _ = std::thread::Builder::new().name("acp-stop".into()).spawn(move || {
                let deadline = Instant::now() + STOP_BOUND;
                while !shared.exited.load(Ordering::SeqCst) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(20));
                }
                // Always: also after a clean exit, descendants that outlived it go.
                sup.kill();
            });
        }
    }
}

impl Shared {
    fn poke_ticker(&self) {
        lock(&self.ticker).dirty = true;
        self.ticker_cv.notify_all();
    }

    fn send(&self, v: &Value) {
        let bytes = jsonrpc::encode(v);
        if let Some(tx) = lock(&self.writer).as_ref() {
            let _ = tx.send(bytes);
            lock(&self.stats).messages_out += 1;
        }
    }

    fn protocol_error(&self, msg: String) {
        let n = {
            let mut s = lock(&self.stats);
            s.protocol_errors += 1;
            s.protocol_errors
        };
        log::warn!("agent protocol error: {msg}");
        // Report the first ten, then one per hundred: a broken agent cannot flood the UI.
        if n <= 10 || n.is_multiple_of(100) {
            self.errors_reported.fetch_add(1, Ordering::Relaxed);
            self.push(AgentEvent::ProtocolError(msg));
        }
    }

    /// Handle agent line number `n` (lines come in order, on one thread).
    fn handle_line(&self, n: u64, bytes: &[u8]) {
        self.line_now.store(n, Ordering::SeqCst);
        self.handle_message(bytes);
        let mut q = lock(&self.queue);
        q.handled = q.handled.max(n);
    }

    fn handle_message(&self, bytes: &[u8]) {
        lock(&self.stats).messages_in += 1;
        // a `_ferrum/mcp` line over its bound is refused from its size, never parsed
        if let Some(id) = protocol::mcp_line_over(bytes) {
            return match id {
                Some(id) => self.send(&jsonrpc::response(&id, Err(RpcError::new(codes::INVALID_PARAMS, "the _ferrum/mcp message is too large")))),
                None => self.protocol_error("an oversized _ferrum/mcp message without a usable id; dropped".into()),
            };
        }
        let msg = match jsonrpc::decode(bytes) {
            Ok(m) => m,
            Err(e) => return self.protocol_error(e.to_string()),
        };
        match msg {
            Incoming::Response { id, result } => {
                let Id::Num(n) = id else { return self.protocol_error("response with an id we never sent".into()) };
                let Some(p) = lock(&self.pending).remove(&n) else {
                    log::debug!("late or unknown response id {n}");
                    return;
                };
                if n == INIT_ID {
                    return self.on_initialized(result);
                }
                self.push(AgentEvent::Response { id: ReqId(n), method: p.method, local: false, result });
            }
            // the same bound after parsing (whatever the scan above did not see)
            Incoming::Request { id, method, .. } if method == protocol::MCP_METHOD && bytes.len() > protocol::MAX_MCP_LINE => {
                self.send(&jsonrpc::response(&id, Err(RpcError::new(codes::INVALID_PARAMS, "the _ferrum/mcp message is too large"))))
            }
            Incoming::Request { id, method, params } => match method.as_str() {
                "fs/read_text_file" | "fs/write_text_file" | "terminal/create" | "terminal/output" | "terminal/release"
                | "terminal/wait_for_exit" | "terminal/kill" | "session/request_permission" | "_ferrum/ask_questions" | protocol::MCP_METHOD => {
                    if *lock(&self.phase) != Phase::Ready {
                        self.send(&jsonrpc::response(&id, Err(RpcError::new(codes::INVALID_REQUEST, "not initialized"))));
                    } else {
                        self.push(AgentEvent::Request { id, method, params });
                    }
                }
                _ => self.send(&jsonrpc::response(
                    &id,
                    Err(RpcError::new(codes::METHOD_NOT_FOUND, format!("method not supported by this client: {method}"))),
                )),
            },
            Incoming::Notification { method, params } => match method.as_str() {
                "session/update" => match SessionUpdate::parse(&params) {
                    Some((session_id, update)) => self.push(AgentEvent::Update { session_id, update }),
                    None => self.protocol_error("malformed session/update".into()),
                },
                "$/cancel_request" => match params.get("requestId").and_then(|v| match v {
                    Value::Number(n) => n.as_i64().map(Id::Num),
                    Value::String(s) if s.len() <= jsonrpc::MAX_ID_LEN => Some(Id::Str(s.clone())),
                    _ => None,
                }) {
                    Some(id) => self.push(AgentEvent::CancelRequest { id }),
                    None => self.protocol_error("malformed $/cancel_request".into()),
                },
                _ => {
                    let params = if approx_size(&params) > 64 * 1024 { json!({"_ferrum": "dropped: too large"}) } else { params };
                    self.push(AgentEvent::Notification { method, params });
                }
            },
        }
    }

    fn on_initialized(&self, result: Result<Value, RpcError>) {
        let failed = |why: String| {
            *lock(&self.phase) = Phase::Dead;
            self.push(AgentEvent::Failed(why));
            self.exit_expected.store(true, Ordering::SeqCst);
            *lock(&self.writer) = None;
            if let Some(s) = &self.supervisor {
                s.kill();
            }
        };
        match result {
            Err(e) => failed(format!("the agent refused to start: {e}")),
            Ok(v) => match AgentInit::parse(&v) {
                None => failed("the agent's initialize answer is malformed".into()),
                Some(init) if init.protocol_version != protocol::PROTOCOL_VERSION => failed(format!(
                    "the agent speaks Agent Client Protocol version {}; Ferrum supports version {}",
                    init.protocol_version,
                    protocol::PROTOCOL_VERSION
                )),
                Some(init) => {
                    *lock(&self.init) = Some(init.clone());
                    *lock(&self.phase) = Phase::Ready;
                    self.push(AgentEvent::Ready(init));
                }
            },
        }
    }

    /// Queue an event (coalescing), applying backpressure when the budget is spent.
    fn push(&self, ev: AgentEvent) {
        let must_deliver = matches!(ev, AgentEvent::Exited { .. } | AgentEvent::Failed(_));
        let mut q = lock(&self.queue);
        if q.closed && !must_deliver {
            return;
        }
        let cost = ev.cost();
        // Backpressure first (also for events that would merge into the tail): wait for the
        // UI to drain. Only the reader thread pushes agent traffic, so blocking here stops
        // reading from the agent.
        let mut waited = false;
        while !must_deliver
            && !q.closed
            && !q.events.is_empty()
            && (q.bytes + cost > self.cfg.max_queue_bytes || q.events.len() >= self.cfg.max_queue_events)
        {
            if !waited {
                waited = true;
                lock(&self.stats).backpressure_waits += 1;
            }
            q = self.queue_cv.wait(q).unwrap_or_else(|e| e.into_inner());
        }
        if q.closed && !must_deliver {
            return;
        }
        if coalesce(&mut q.events, &ev) {
            lock(&self.stats).coalesced += 1;
        } else {
            q.events.push_back(ev);
            // (an event from another thread — an exit, a deadline — is tagged with the line
            // in hand: never later than it)
            let n = self.line_now.load(Ordering::SeqCst);
            q.lines.push_back(n);
        }
        q.bytes += cost;
        {
            let mut s = lock(&self.stats);
            s.queue_peak_bytes = s.queue_peak_bytes.max(q.bytes as u64);
            s.queue_peak_events = s.queue_peak_events.max(q.events.len() as u64);
        }
        let need_wake = !q.wake_pending;
        q.wake_pending = true;
        drop(q);
        self.queue_cv.notify_all();
        if need_wake {
            let mut t = lock(&self.ticker);
            t.wake_requested = true;
            t.dirty = true;
            drop(t);
            self.ticker_cv.notify_all();
        }
    }

    /// The single timer thread: rate-limited wakes and request deadlines. Blocks without
    /// a timeout when there is nothing to do.
    fn ticker_loop(&self) {
        let mut t = lock(&self.ticker);
        loop {
            if t.closed {
                return;
            }
            t.dirty = false;
            lock(&self.stats).ticks += 1;
            let now = Instant::now();
            // wake, if requested and the interval has passed
            let mut next: Option<Instant> = None;
            if t.wake_requested {
                let due = t.last_wake.map_or(now, |l| l + self.cfg.min_wake_interval);
                if due <= now {
                    t.wake_requested = false;
                    drop(t);
                    // the UI may have drained meanwhile (it polls for other reasons too)
                    let has_events = !lock(&self.queue).events.is_empty();
                    t = lock(&self.ticker);
                    if has_events {
                        t.last_wake = Some(now);
                        drop(t);
                        self.wakes.fetch_add(1, Ordering::SeqCst);
                        (self.waker)();
                        t = lock(&self.ticker);
                    }
                    continue;
                }
                next = Some(due);
            }
            // request deadlines
            drop(t);
            let expired: Vec<(i64, String)> = {
                let mut p = lock(&self.pending);
                let ids: Vec<i64> = p.iter().filter(|(_, v)| v.deadline.is_some_and(|d| d <= now)).map(|(k, _)| *k).collect();
                for v in p.values() {
                    if let Some(d) = v.deadline.filter(|&d| d > now) {
                        next = Some(next.map_or(d, |n| n.min(d)));
                    }
                }
                ids.into_iter().filter_map(|id| p.remove(&id).map(|v| (id, v.method))).collect()
            };
            for (id, method) in expired {
                if id == INIT_ID {
                    self.on_initialized(Err(RpcError::new(codes::TIMED_OUT, "no answer to initialize")));
                } else {
                    self.send(&jsonrpc::notification("$/cancel_request", json!({ "requestId": id })));
                    self.push(AgentEvent::Response {
                        id: ReqId(id),
                        method,
                        local: true,
                        result: Err(RpcError::new(codes::TIMED_OUT, "the agent did not answer in time")),
                    });
                }
            }
            t = lock(&self.ticker);
            if t.closed {
                return;
            }
            if t.dirty {
                continue; // something arrived while the lock was released
            }
            t = match next {
                Some(n) => {
                    let d = n.saturating_duration_since(Instant::now());
                    self.ticker_cv.wait_timeout(t, d).unwrap_or_else(|e| e.into_inner()).0
                }
                None => self.ticker_cv.wait(t).unwrap_or_else(|e| e.into_inner()),
            };
        }
    }

    /// The agent is gone (reader EOF or process exit, whichever first): runs once.
    fn on_exit(&self) {
        if self.exited.swap(true, Ordering::SeqCst) {
            return;
        }
        *lock(&self.phase) = Phase::Dead;
        *lock(&self.writer) = None;
        let info = match &self.supervisor {
            Some(s) => s.reap(),
            None => ExitInfo::default(),
        };
        let drained: Vec<(i64, Pending)> = lock(&self.pending).drain().collect();
        for (id, p) in drained {
            if id == INIT_ID {
                self.push(AgentEvent::Failed("the agent exited during startup".into()));
                continue;
            }
            self.push(AgentEvent::Response {
                id: ReqId(id),
                method: p.method,
                local: true,
                result: Err(RpcError::new(codes::AGENT_EXITED, "the agent exited")),
            });
        }
        self.push(AgentEvent::Exited { info, expected: self.exit_expected.load(Ordering::SeqCst) });
    }
}

/// Merge `ev` into the tail of the queue when that loses nothing: text chunks of the same
/// message, updates of the same tool call (only across other updates: never reordered
/// past a request or response).
fn coalesce(events: &mut VecDeque<AgentEvent>, ev: &AgentEvent) -> bool {
    let AgentEvent::Update { session_id, update } = ev else { return false };
    match update {
        SessionUpdate::AgentMessageChunk { message_id, parent, content: ContentBlock::Text { text, truncated } }
        | SessionUpdate::AgentThoughtChunk { message_id, parent, content: ContentBlock::Text { text, truncated } } => {
            let thought = matches!(update, SessionUpdate::AgentThoughtChunk { .. });
            let Some(AgentEvent::Update { session_id: s, update: last }) = events.back_mut() else { return false };
            if s != session_id {
                return false;
            }
            let (m, pa, t, tr) = match last {
                SessionUpdate::AgentMessageChunk { message_id: m, parent: pa, content: ContentBlock::Text { text: t, truncated: tr } } if !thought => (m, pa, t, tr),
                SessionUpdate::AgentThoughtChunk { message_id: m, parent: pa, content: ContentBlock::Text { text: t, truncated: tr } } if thought => (m, pa, t, tr),
                _ => return false,
            };
            // text of one agent only: a subagent's chunk never joins the main agent's
            if m != message_id || pa != parent || t.len() + text.len() > protocol::caps::TEXT * 4 {
                return false;
            }
            t.push_str(text);
            *tr |= *truncated;
            true
        }
        SessionUpdate::ToolCallUpdate(u) => {
            for e in events.iter_mut().rev() {
                let AgentEvent::Update { session_id: s, update: last } = e else { return false };
                if s != session_id {
                    continue;
                }
                match last {
                    SessionUpdate::ToolCall(t) | SessionUpdate::ToolCallUpdate(t) if t.id == u.id => {
                        t.merge(u.clone());
                        return true;
                    }
                    _ => {}
                }
            }
            false
        }
        _ => false,
    }
}

#[cfg(test)]
mod coalesce_tests {
    use super::*;

    fn chunk(parent: Option<&str>, text: &str) -> AgentEvent {
        AgentEvent::Update {
            session_id: "s".into(),
            update: SessionUpdate::AgentMessageChunk { message_id: Some("m".into()), parent: parent.map(str::to_string), content: ContentBlock::Text { text: text.into(), truncated: false } },
        }
    }

    /// Text chunks join only within one agent: a subagent's never joins the main agent's or
    /// another subagent's, even under the same message id.
    #[test]
    fn chunks_of_different_agents_are_not_joined() {
        let mut q = VecDeque::new();
        q.push_back(chunk(None, "a"));
        assert!(coalesce(&mut q, &chunk(None, "b")));
        assert!(!coalesce(&mut q, &chunk(Some("task1"), "c")));
        q.push_back(chunk(Some("task1"), "c"));
        assert!(coalesce(&mut q, &chunk(Some("task1"), "d")));
        assert!(!coalesce(&mut q, &chunk(Some("task2"), "e")));
        assert!(!coalesce(&mut q, &chunk(None, "f")));
        let texts: Vec<String> = q.iter().map(|e| match e {
            AgentEvent::Update { update: SessionUpdate::AgentMessageChunk { content, .. }, .. } => content.text().to_string(),
            _ => String::new(),
        }).collect();
        assert_eq!(texts, ["ab", "cd"]);
    }
}

#[cfg(test)]
mod watermark_tests {
    use super::*;

    struct ChanRead(crossbeam_channel::Receiver<Vec<u8>>, Vec<u8>);
    impl std::io::Read for ChanRead {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.1.is_empty() {
                match self.0.recv() {
                    Ok(b) => self.1 = b,
                    Err(_) => return Ok(0),
                }
            }
            let n = buf.len().min(self.1.len());
            buf[..n].copy_from_slice(&self.1[..n]);
            self.1.drain(..n);
            Ok(n)
        }
    }

    fn wait_for(what: impl Fn() -> bool) {
        let until = Instant::now() + Duration::from_secs(30);
        while !what() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(what());
    }

    /// The watermark: a line read from the transport is not "caught up" while the
    /// inspection stage holds it (a remote window fetching the facts of its paths), nor
    /// while its event waits in the queue for the UI; it is once the UI took the event.
    #[test]
    fn caught_up_waits_for_the_inspection_stage_and_the_ui() {
        let (agent_out, out_rx) = crossbeam_channel::unbounded::<Vec<u8>>();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let g = gate.clone();
        let cfg = ConnectionConfig {
            inspect: Some(Inspect(Arc::new(move |_lines: &[Vec<u8>]| {
                let mut open = lock(&g.0);
                while !*open {
                    open = g.1.wait(open).unwrap_or_else(|e| e.into_inner());
                }
            }))),
            ..Default::default()
        };
        let t = Transport { reader: Box::new(ChanRead(out_rx, Vec::new())), writer: Box::new(std::io::sink()), stderr: None, supervisor: None };
        let c = AgentConnection::start(t, cfg, Arc::new(|| {})).unwrap();
        assert!(c.caught_up(c.lines_read()), "nothing read: caught up");
        let line = |id: &str| {
            let u = json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s", "update": {"sessionUpdate": "tool_call", "toolCallId": id, "title": "Edit a", "kind": "edit", "status": "in_progress"}}});
            format!("{u}\n").into_bytes()
        };
        agent_out.send(line("t1")).unwrap();
        wait_for(|| c.lines_read() == 1);
        let mark = c.lines_read();
        // read, but held by the inspection stage
        assert!(!c.caught_up(mark));
        assert!(c.caught_up(mark - 1));
        *lock(&gate.0) = true;
        gate.1.notify_all();
        wait_for(|| c.stats().messages_in == 1);
        // handled: its event is queued, the UI has not taken it
        assert!(!c.caught_up(mark));
        assert_eq!(c.poll().len(), 1);
        assert!(c.caught_up(mark), "the UI took the line's event");
        // bounded polling: caught up only when the events up to the mark are taken
        agent_out.send([line("t2"), line("t3")].concat()).unwrap();
        wait_for(|| c.stats().messages_in == 3);
        let mark = c.lines_read();
        assert_eq!(mark, 3);
        let (evs, more) = c.poll_max(1);
        assert_eq!((evs.len(), more), (1, true));
        assert!(c.caught_up(2) && !c.caught_up(3));
        let _ = c.poll_max(1);
        assert!(c.caught_up(3));
    }
}
