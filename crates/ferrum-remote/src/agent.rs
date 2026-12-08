//! Agents on the remote host (protocol 5, capability `agents`).
//!
//! * [`RemoteAgentHost`]: the agent host channel. Every call is a BLOCKING request with a
//!   deadline: call it from a background thread, never from the UI thread. (Program
//!   resolution, probes, the project-configuration scan, folder snapshots, path facts,
//!   bounded file reads.)
//! * [`RemoteChild`]: one agent process on the server, behind a channel of its own. The
//!   open message is the spawn request ([`RemoteAgentHost::spawn`] waits for the server's
//!   `AgentStarted` / `AgentRefused`). Afterwards it is a byte stream:
//!   [`ChildReader`] (blocking `Read` of the child's stdout or stderr),
//!   [`ChildWriter`] (`Write` to its stdin) and [`ChildControl`] (exit, kill).
//!
//! Flow control (nothing polls; everything blocks in a condition variable or the OS):
//! * stdout / stderr: the channel's credit window. A chunk's credit goes back to the
//!   server only when a reader has taken the chunk, so a consumer that stops reading
//!   leaves at most one window queued here and stops the server's relay thread (and then
//!   the child, whose pipe fills).
//! * stdin: at most [`STDIN_WINDOW`] bytes are unacknowledged (`AgentStdinAck` comes when
//!   the child's stdin took them). A child that stops reading blocks [`ChildWriter::write`]
//!   after one window; nothing queues without bound on the server.
//! * Kill never waits: [`ChildControl::kill`] marks the child gone locally (blocked readers
//!   and writers return at once), sends `AgentKill` and closes the channel; the server
//!   kills the process tree when either arrives, and when the connection ends.

use crate::conn::{Connection, Sink, lock};
use ferrum_remote_proto::msg::{self, AgentPathW, AgentProgramW, Msg, code};
use ferrum_remote_proto::wire::Bytes;
use ferrum_remote_proto::{Link, RemotePath};
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Bytes of stdin that may be unacknowledged (the server's `STDIN_WINDOW`).
pub const STDIN_WINDOW: usize = 256 * 1024;
/// Largest stdin chunk in one message.
const CHUNK: usize = 32 * 1024;

// ---------------------------------------------------------------- the agent host channel

struct HostSink {
    pending: Mutex<HashMap<u64, crossbeam_channel::Sender<Msg>>>,
    dead: Mutex<Option<String>>,
    /// Requests sent / answered (tests, diagnostics).
    sent: AtomicU64,
    /// The server answered the open (`Opened`): the channel is registered there, so an agent
    /// child channel may name it (protocol 6). Signalled with `opened_cv` (also on failure).
    opened: Mutex<bool>,
    opened_cv: Condvar,
}

fn answer_id(m: &Msg) -> Option<u64> {
    Some(match m {
        Msg::AgentResolved(x) => x.id,
        Msg::AgentProbeDone(x) => x.id,
        Msg::AgentScanDone(x) => x.id,
        Msg::AgentSnapshotDone(x) => x.id,
        Msg::AgentStatDone(x) => x.id,
        Msg::AgentReadDone(x) => x.id,
        Msg::AgentCustomizeDone(x) => x.id,
        Msg::AgentRoutineDone(x) => x.id,
        Msg::AgentHistoryDone(x) => x.id,
        Msg::AgentPathsDone(x) => x.id,
        Msg::Error(x) => x.id,
        _ => return None,
    })
}

impl HostSink {
    fn fail_all(&self, why: &str, code: u16) {
        let mut d = lock(&self.dead);
        if d.is_none() {
            *d = Some(why.to_string());
        }
        drop(d);
        self.opened_cv.notify_all();
        for (id, tx) in lock(&self.pending).drain() {
            let _ = tx.send(Msg::Error(msg::Error { id, code, message: why.to_string() }));
        }
    }
}

impl Sink for HostSink {
    fn deliver(&self, link: &Link, chan: u32, m: Msg, size: u32) {
        if size > 0 {
            link.consumed(chan, size);
        }
        match &m {
            Msg::Opened(_) => {
                *lock(&self.opened) = true;
                self.opened_cv.notify_all();
                return;
            }
            Msg::ChannelError(e) => return self.fail_all(&e.message, code::REFUSED),
            Msg::Closed(c) => return self.fail_all(&format!("closed by the server: {}", c.reason), code::DISCONNECTED),
            _ => {}
        }
        if let Some(id) = answer_id(&m)
            && let Some(tx) = lock(&self.pending).remove(&id)
        {
            let _ = tx.send(m);
        }
    }

    fn disconnect(&self, reason: &str) {
        self.fail_all(reason, code::DISCONNECTED);
    }
}

struct HostInner {
    conn: Connection,
    chan: u32,
    link: Option<Link>,
    sink: Arc<HostSink>,
    root: RemotePath,
    trusted: bool,
    next_slot: AtomicU32,
}

impl Drop for HostInner {
    fn drop(&mut self) {
        if let Some(l) = &self.link {
            l.send(self.chan, &Msg::Close(msg::Close {}));
        }
        self.conn.unregister(self.chan);
    }
}

/// The agent host channel of one workspace folder. Cheap to clone; the channel closes
/// when the last clone is dropped.
#[derive(Clone)]
pub struct RemoteAgentHost {
    inner: Arc<HostInner>,
}

/// A program the server found.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteProgram {
    pub path: RemotePath,
    /// The argv prefix the server starts it with (display only).
    pub launch: Vec<Vec<u8>>,
    pub len: u64,
    pub mtime: Option<(i64, u32)>,
}

/// Why a remote spawn did not happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpawnRefused {
    /// The project configuration is not the accepted one (or could not be checked).
    Gate(String),
    Other(String),
}

impl RemoteAgentHost {
    /// Open the channel for `root`. `trusted`: the client's trust decision for that folder
    /// (the server refuses every request of an untrusted one).
    pub fn open(conn: &Connection, root: &RemotePath, trusted: bool) -> RemoteAgentHost {
        let sink = Arc::new(HostSink { pending: Mutex::new(HashMap::new()), dead: Mutex::new(None), sent: AtomicU64::new(0), opened: Mutex::new(false), opened_cv: Condvar::new() });
        let (chan, link) = conn.register(sink.clone(), None);
        if let Some(l) = &link {
            l.send(chan, &Msg::OpenAgentHost(msg::OpenAgentHost { root: root.clone(), trusted }));
        }
        RemoteAgentHost { inner: Arc::new(HostInner { conn: conn.clone(), chan, link, sink, root: root.clone(), trusted, next_slot: AtomicU32::new(1) }) }
    }

    pub fn root(&self) -> &RemotePath {
        &self.inner.root
    }

    pub fn trusted(&self) -> bool {
        self.inner.trusted
    }

    /// The channel id a terminal agent names (`OpenTerminal.agent_host`; capability
    /// `terminal-agents`): the program gets this channel's folder and trust. The server knows
    /// the channel once it answered a request on it.
    pub fn channel(&self) -> u32 {
        self.inner.chan
    }

    /// Why the channel is dead, if it is.
    pub fn dead(&self) -> Option<String> {
        if self.inner.link.is_none() {
            return Some("not connected".into());
        }
        lock(&self.inner.sink.dead).clone()
    }

    /// Requests sent on this channel (tests, diagnostics).
    pub fn requests(&self) -> u64 {
        self.inner.sink.sent.load(Ordering::Relaxed)
    }

    /// One blocking request. `Err`: the reason (the server refused, did not answer in
    /// `timeout`, or the connection is gone).
    fn call(&self, build: impl FnOnce(u64) -> Msg, timeout: Duration) -> Result<Msg, String> {
        let i = &self.inner;
        if let Some(d) = self.dead() {
            return Err(d);
        }
        let Some(link) = &i.link else { return Err("not connected".into()) };
        let id = i.conn.next_id();
        let (tx, rx) = crossbeam_channel::bounded(1);
        lock(&i.sink.pending).insert(id, tx);
        i.conn.add_deadline(id, i.chan, timeout);
        i.sink.sent.fetch_add(1, Ordering::Relaxed);
        if !link.send(i.chan, &build(id)) {
            lock(&i.sink.pending).remove(&id);
            i.conn.clear_deadline(id);
            return Err("not connected".into());
        }
        // the deadline thread answers with a TIMEOUT error; the margin covers its wake
        let r = rx.recv_timeout(timeout + Duration::from_secs(2));
        i.conn.clear_deadline(id);
        lock(&i.sink.pending).remove(&id);
        match r {
            Ok(Msg::Error(e)) => Err(e.message),
            Ok(m) => Ok(m),
            Err(_) => Err("the server did not answer in time".into()),
        }
    }

    /// Resolve an agent program in the distro. `Err((refused, why))`.
    pub fn resolve(&self, program: &AgentProgramW) -> Result<RemoteProgram, (bool, String)> {
        match self.call(|id| msg::AgentResolve { id, program: program.clone() }.into(), Duration::from_secs(20)) {
            Ok(Msg::AgentResolved(r)) => match r.path {
                Some(path) => Ok(RemoteProgram { path, launch: r.launch.into_iter().map(|b| b.0).collect(), len: r.len, mtime: r.mtime }),
                None => Err((r.refused, r.error)),
            },
            Ok(m) => Err((false, format!("unexpected answer {}", m.name()))),
            Err(e) => Err((false, e)),
        }
    }

    /// Run one of the agent CLI's status / help commands in the distro (a neutral
    /// directory). `None`: it did not run or did not finish.
    pub fn probe(&self, program: &AgentProgramW, args: &[String], timeout: Duration) -> Option<(i32, String)> {
        let ms = timeout.as_millis().min(30_000) as u32;
        match self.call(|id| msg::AgentProbe { id, program: program.clone(), args: args.to_vec(), timeout_ms: ms }.into(), timeout + Duration::from_secs(5)) {
            Ok(Msg::AgentProbeDone(d)) if d.ran => Some((d.code, d.output)),
            _ => None,
        }
    }

    /// The project-configuration scan of the folder for the launch profile `tag`, as the
    /// JSON of `ferrum_agent::project_config::ProjectConfig::to_json`.
    pub fn scan(&self, tag: &str) -> Result<String, String> {
        match self.call(|id| msg::AgentScan { id, tag: tag.to_string() }.into(), Duration::from_secs(30))? {
            Msg::AgentScanDone(d) => Ok(d.json),
            m => Err(format!("unexpected answer {}", m.name())),
        }
    }

    /// One request of the Agent Customizations view (JSON in, JSON out; see
    /// `ferrum_agent::customize::ops`). Blocking: a CLI command may take minutes.
    pub fn customize(&self, json: &str, timeout: Duration) -> Result<String, String> {
        match self.call(|id| msg::AgentCustomize { id, json: json.to_string() }.into(), timeout)? {
            Msg::AgentCustomizeDone(d) => Ok(d.json),
            m => Err(format!("unexpected answer {}", m.name())),
        }
    }

    /// One unattended routine run in the channel's folder (protocol 10; JSON in, the run's
    /// outcome out). Blocking for the whole run: call it from a background thread.
    pub fn routine(&self, json: &str, timeout: Duration) -> Result<String, String> {
        match self.call(|id| msg::AgentRoutine { id, json: json.to_string() }.into(), timeout)? {
            Msg::AgentRoutineDone(d) => Ok(d.json),
            m => Err(format!("unexpected answer {}", m.name())),
        }
    }

    /// One chat-history request of the channel's folder (protocol 12; JSON in, JSON out, see
    /// `ferrum_agent::history::ops`). Blocking: call it from a background thread.
    pub fn history(&self, json: &str) -> Result<String, String> {
        match self.call(|id| msg::AgentHistory { id, json: json.to_string() }.into(), Duration::from_secs(30))? {
            Msg::AgentHistoryDone(d) => Ok(d.json),
            m => Err(format!("unexpected answer {}", m.name())),
        }
    }

    /// The remote `@` (protocol 15, `agent-paths`): files of the channel's folder matching
    /// `query`, relative with `/`, best first, at most `limit` (the server caps it at 20 000);
    /// `more`: further files matched. Blocking: call it from a background thread.
    pub fn paths(&self, query: &str, limit: u32) -> Result<(Vec<String>, bool), String> {
        match self.call(|id| msg::AgentPaths { id, query: query.to_string(), limit }.into(), Duration::from_secs(30))? {
            Msg::AgentPathsDone(d) => Ok((d.paths, d.more)),
            m => Err(format!("unexpected answer {}", m.name())),
        }
    }

    /// A fresh slot number for [`Self::snapshot`].
    pub fn new_slot(&self) -> u32 {
        self.inner.next_slot.fetch_add(1, Ordering::SeqCst)
    }

    /// Snapshot the folder into `slot` on the server; with `compare`, also get the
    /// differences from that earlier slot; `forget`: slots to drop.
    pub fn snapshot(&self, slot: u32, compare: Option<u32>, forget: &[u32]) -> Result<msg::AgentSnapshotDone, String> {
        match self.call(|id| msg::AgentSnapshot { id, slot, compare, forget: forget.to_vec() }.into(), Duration::from_secs(120))? {
            Msg::AgentSnapshotDone(d) => Ok(d),
            m => Err(format!("unexpected answer {}", m.name())),
        }
    }

    /// Ground truth about paths (one round trip for all of them).
    pub fn stat(&self, paths: &[RemotePath]) -> Result<Vec<AgentPathW>, String> {
        match self.call(|id| msg::AgentStat { id, paths: paths.to_vec() }.into(), Duration::from_secs(15))? {
            Msg::AgentStatDone(d) if d.facts.len() == paths.len() => Ok(d.facts),
            m => Err(format!("unexpected answer {}", m.name())),
        }
    }

    /// The text of a regular file inside `roots` (bounded). `Err((missing, why))`.
    pub fn read(&self, roots: &[RemotePath], path: &RemotePath, max: u64) -> Result<String, (bool, String)> {
        match self.call(|id| msg::AgentRead { id, roots: roots.to_vec(), path: path.clone(), max }.into(), Duration::from_secs(20)) {
            Ok(Msg::AgentReadDone(d)) if d.kind == 0 => Ok(d.text),
            Ok(Msg::AgentReadDone(d)) => Err((d.kind == 2, d.why)),
            Ok(m) => Err((false, format!("unexpected answer {}", m.name()))),
            Err(e) => Err((false, e)),
        }
    }

    /// Start an agent process on the server: `open` is the spawn request (the server
    /// resolves the program itself, checks the gate and spawns in one step). Blocks until
    /// the server answered (bounded by `timeout`: the gate's scan can take seconds).
    pub fn spawn(&self, mut open: msg::OpenAgentChild, timeout: Duration) -> Result<RemoteChild, SpawnRefused> {
        // the child gets THIS channel's folder and trust (protocol 6: the server pins it):
        // the server must have opened this channel first (no wait once it has: the app opens
        // it at detection, long before a spawn)
        open.host = self.inner.chan;
        let end = Instant::now() + timeout;
        {
            let s = &self.inner.sink;
            let mut g = lock(&s.opened);
            while !*g && lock(&s.dead).is_none() {
                let left = end.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(SpawnRefused::Other("the agent host channel was not opened in time".into()));
                }
                g = s.opened_cv.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
            }
            if let Some(d) = lock(&s.dead).clone() {
                return Err(SpawnRefused::Other(d));
            }
        }
        let conn = &self.inner.conn;
        let st = Arc::new(ChildState::new());
        let sink: Arc<dyn Sink> = st.clone();
        let (chan, link) = conn.register(sink, None);
        let Some(link) = link else { return Err(SpawnRefused::Other("not connected".into())) };
        *lock(&st.link) = Some((link.clone(), chan));
        if !link.send(chan, &Msg::OpenAgentChild(open)) {
            conn.unregister(chan);
            return Err(SpawnRefused::Other("not connected".into()));
        }
        let mut g = lock(&st.m);
        loop {
            if let Some(s) = g.started {
                drop(g);
                let ctl = ChildControl { st: st.clone(), conn: conn.clone(), chan, pid: s.0, cgroup: s.1 };
                return Ok(RemoteChild {
                    stdout: ChildReader { st: st.clone(), err: false, cur: Vec::new(), pos: 0, owed: 0 },
                    stderr: ChildReader { st: st.clone(), err: true, cur: Vec::new(), pos: 0, owed: 0 },
                    stdin: ChildWriter { st: st.clone() },
                    control: Arc::new(ctl),
                });
            }
            if let Some(r) = g.refused.take() {
                drop(g);
                link.send(chan, &Msg::Close(msg::Close {}));
                conn.unregister(chan);
                return Err(r);
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                drop(g);
                // the server may still spawn: closing the channel kills whatever it started
                link.send(chan, &Msg::Close(msg::Close {}));
                conn.unregister(chan);
                return Err(SpawnRefused::Other("the server did not answer in time".into()));
            }
            g = st.cv.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

// ---------------------------------------------------------------- one agent process

#[derive(Default)]
struct ChildQ {
    out: VecDeque<(Vec<u8>, u32)>,
    err: VecDeque<(Vec<u8>, u32)>,
    /// (pid, cgroup) once the server started it.
    started: Option<(u32, bool)>,
    refused: Option<SpawnRefused>,
    /// The spawn used up the once-only gate decision.
    gate_used: bool,
    /// The child exited (code, signal), or the channel / connection ended (`gone`).
    exit: Option<(Option<i32>, Option<i32>)>,
    gone: Option<String>,
    /// Nobody reads stderr any more: its chunks are dropped (their credit returned).
    err_dropped: bool,
    /// Bytes of stdin the server has not acknowledged.
    unacked: usize,
    stdin_closed: bool,
    /// Most bytes ever queued here (tests: bounded by the window).
    peak: usize,
    queued: usize,
}

struct ChildState {
    m: Mutex<ChildQ>,
    cv: Condvar,
    link: Mutex<Option<(Link, u32)>>,
    killed: AtomicBool,
}

impl ChildState {
    fn new() -> ChildState {
        ChildState { m: Mutex::new(ChildQ::default()), cv: Condvar::new(), link: Mutex::new(None), killed: AtomicBool::new(false) }
    }

    fn send(&self, m: Msg) -> bool {
        match &*lock(&self.link) {
            Some((l, chan)) => l.send(*chan, &m),
            None => false,
        }
    }

    fn consumed(&self, size: u32) {
        if size > 0
            && let Some((l, chan)) = &*lock(&self.link)
        {
            l.consumed(*chan, size);
        }
    }

    fn end(&self, why: &str) {
        let mut g = lock(&self.m);
        if g.started.is_none() && g.refused.is_none() && g.exit.is_none() && g.gone.is_none() {
            g.refused = Some(SpawnRefused::Other(why.to_string()));
        }
        if g.gone.is_none() {
            g.gone = Some(why.to_string());
        }
        drop(g);
        self.cv.notify_all();
    }
}

impl Sink for ChildState {
    fn deliver(&self, link: &Link, chan: u32, m: Msg, size: u32) {
        let mut g = lock(&self.m);
        let mut give_back = size;
        match m {
            Msg::AgentStdout(o) => {
                if self.killed.load(Ordering::SeqCst) {
                    // nobody will read it
                } else {
                    g.queued += o.data.0.len();
                    g.peak = g.peak.max(g.queued);
                    g.out.push_back((o.data.0, size));
                    give_back = 0;
                }
            }
            Msg::AgentStderr(o) => {
                if !g.err_dropped && !self.killed.load(Ordering::SeqCst) {
                    g.queued += o.data.0.len();
                    g.peak = g.peak.max(g.queued);
                    g.err.push_back((o.data.0, size));
                    give_back = 0;
                }
            }
            Msg::AgentStarted(s) => g.started = Some((s.pid, s.cgroup)),
            Msg::AgentGateUsed(_) => g.gate_used = true,
            Msg::AgentRefused(r) => g.refused = Some(if r.gate { SpawnRefused::Gate(r.message) } else { SpawnRefused::Other(r.message) }),
            Msg::AgentStdinAck(a) => g.unacked = g.unacked.saturating_sub(a.bytes as usize),
            Msg::AgentExit(e) => g.exit = Some((e.code, e.signal)),
            Msg::ChannelError(e) => {
                if g.started.is_none() && g.refused.is_none() {
                    g.refused = Some(SpawnRefused::Other(e.message.clone()));
                }
                if g.gone.is_none() {
                    g.gone = Some(e.message);
                }
            }
            Msg::Closed(c) => {
                if g.started.is_none() && g.refused.is_none() {
                    g.refused = Some(SpawnRefused::Other(format!("closed by the server: {}", c.reason)));
                }
                if g.gone.is_none() {
                    g.gone = Some(format!("closed by the server: {}", c.reason));
                }
            }
            _ => {}
        }
        drop(g);
        if give_back > 0 {
            link.consumed(chan, give_back);
        }
        self.cv.notify_all();
    }

    fn disconnect(&self, reason: &str) {
        self.end(reason);
    }
}

/// The child's stdout or stderr: a blocking reader. EOF when the child exited (after its
/// last chunk), the channel ended or the child was killed from here.
pub struct ChildReader {
    st: Arc<ChildState>,
    err: bool,
    cur: Vec<u8>,
    pos: usize,
    /// Credit of the current chunk, returned once it has been handed out completely.
    owed: u32,
}

impl Read for ChildReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.pos >= self.cur.len() {
            if self.owed > 0 {
                self.st.consumed(std::mem::take(&mut self.owed));
            }
            let mut g = lock(&self.st.m);
            loop {
                let next = if self.err { g.err.pop_front() } else { g.out.pop_front() };
                if let Some((b, size)) = next {
                    g.queued = g.queued.saturating_sub(b.len());
                    self.cur = b;
                    self.pos = 0;
                    self.owed = size;
                    break;
                }
                if g.exit.is_some() || g.gone.is_some() || self.st.killed.load(Ordering::SeqCst) {
                    return Ok(0);
                }
                g = self.st.cv.wait(g).unwrap_or_else(|e| e.into_inner());
            }
        }
        let n = out.len().min(self.cur.len() - self.pos);
        out[..n].copy_from_slice(&self.cur[self.pos..self.pos + n]);
        self.pos += n;
        if self.pos >= self.cur.len() && self.owed > 0 {
            self.st.consumed(std::mem::take(&mut self.owed));
        }
        Ok(n)
    }
}

impl Drop for ChildReader {
    fn drop(&mut self) {
        // What was queued for a reader that is gone must not hold the window.
        let mut back = std::mem::take(&mut self.owed);
        let mut g = lock(&self.st.m);
        if self.err {
            g.err_dropped = true;
            for (b, size) in std::mem::take(&mut g.err) {
                g.queued = g.queued.saturating_sub(b.len());
                back += size;
            }
        }
        drop(g);
        self.st.consumed(back);
    }
}

/// The child's stdin. `write` blocks while [`STDIN_WINDOW`] bytes are unacknowledged (the
/// child is not reading); it fails with `BrokenPipe` once the child is gone or killed.
/// Dropping it is the child's EOF.
pub struct ChildWriter {
    st: Arc<ChildState>,
}

impl Write for ChildWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let gone = || std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the agent process is gone");
        let n = data.len().min(CHUNK);
        if n == 0 {
            return Ok(0);
        }
        let mut g = lock(&self.st.m);
        loop {
            if g.exit.is_some() || g.gone.is_some() || g.stdin_closed || self.st.killed.load(Ordering::SeqCst) {
                return Err(gone());
            }
            if g.unacked + n <= STDIN_WINDOW {
                break;
            }
            g = self.st.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        g.unacked += n;
        drop(g);
        if !self.st.send(msg::AgentStdin { data: Bytes(data[..n].to_vec()) }.into()) {
            return Err(gone());
        }
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for ChildWriter {
    fn drop(&mut self) {
        lock(&self.st.m).stdin_closed = true;
        self.st.send(msg::AgentStdinClose {}.into());
        self.st.cv.notify_all();
    }
}

/// Exit and kill of a remote child. The channel closes (the server kills the tree) when
/// this is dropped.
pub struct ChildControl {
    st: Arc<ChildState>,
    conn: Connection,
    chan: u32,
    pid: u32,
    cgroup: bool,
}

impl ChildControl {
    /// The child's process id on the server (the reaper's; diagnostics).
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// The server put the tree into a cgroup of its own.
    pub fn in_cgroup(&self) -> bool {
        self.cgroup
    }

    /// The spawn used up the once-only project-configuration decision.
    pub fn gate_used(&self) -> bool {
        lock(&self.st.m).gate_used
    }

    /// Block until the child exited, the channel ended or it was killed from here.
    pub fn wait_exit(&self) {
        let mut g = lock(&self.st.m);
        while g.exit.is_none() && g.gone.is_none() && !self.st.killed.load(Ordering::SeqCst) {
            g = self.st.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }

    pub fn has_exited(&self) -> bool {
        let g = lock(&self.st.m);
        g.exit.is_some() || g.gone.is_some() || self.st.killed.load(Ordering::SeqCst)
    }

    /// (exit code, signal) when the server reported the exit.
    pub fn exit(&self) -> Option<(Option<i32>, Option<i32>)> {
        lock(&self.st.m).exit
    }

    /// Why the channel ended without an exit report (connection lost, closed by the server).
    pub fn gone(&self) -> Option<String> {
        lock(&self.st.m).gone.clone()
    }

    /// Kill the child's process tree. Never waits: the child counts as gone here at once;
    /// the server kills the tree when the message (or the channel's close) arrives.
    pub fn kill(&self) {
        if self.st.killed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.st.send(msg::AgentKill {}.into());
        self.close();
        // what was queued for readers is dropped; its credit goes back
        let mut back = 0u32;
        let mut g = lock(&self.st.m);
        let dropped: Vec<(Vec<u8>, u32)> = std::mem::take(&mut g.out).into_iter().chain(std::mem::take(&mut g.err)).collect();
        for (_, size) in dropped {
            back += size;
        }
        g.queued = 0;
        drop(g);
        self.st.consumed(back);
        self.st.cv.notify_all();
    }

    fn close(&self) {
        self.st.send(Msg::Close(msg::Close {}));
        self.conn.unregister(self.chan);
    }

    /// Most bytes of the child's output ever queued on this side (tests: bounded by the
    /// channel window).
    pub fn peak_queued(&self) -> usize {
        lock(&self.st.m).peak
    }
}

impl Drop for ChildControl {
    fn drop(&mut self) {
        if !self.st.killed.swap(true, Ordering::SeqCst) {
            self.st.send(msg::AgentKill {}.into());
            self.close();
            self.st.cv.notify_all();
        }
    }
}

/// One agent process on the server.
pub struct RemoteChild {
    pub stdout: ChildReader,
    pub stderr: ChildReader,
    pub stdin: ChildWriter,
    pub control: Arc<ChildControl>,
}

/// `AgentPathW` helpers.
pub fn path_real(f: &AgentPathW) -> Result<&RemotePath, &str> {
    f.real.as_ref().ok_or(f.error.as_str())
}
