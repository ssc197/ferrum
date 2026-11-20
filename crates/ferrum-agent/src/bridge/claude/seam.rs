//! The seam for the Claude bridge: like [`crate::bridge::bridge_transport`], but with one
//! supervised `claude` child PER SESSION (Claude Code takes the session id, mode and cwd
//! as launch arguments). The ACP client sees one ordinary [`Transport`].
//!
//! * Children are started with [`crate::transport::spawn_local`] from the registry's
//!   spawn spec (resolved program, inherited environment, the Linux reaper): own process
//!   group / Job Object, killed with their tree when the connection ends.
//! * Threads: per live child one reader (`claude-read`: stdout lines into the bridge,
//!   then the exit) and one stderr drain (`claude-err`, discarded at debug level: it can
//!   contain account details). All block in the OS when idle: no wakeups.
//! * Children are started ONLY from the connection's writer thread (`acp-write`, which
//!   lives as long as the connection): on Linux `PR_SET_PDEATHSIG` fires when the
//!   SPAWNING THREAD exits, so a child started from a short-lived thread would be killed
//!   with it. For the same reason the `claude --help` feature probe runs on that thread,
//!   before the first client message is handled (never on the UI thread).
//! * The bridge is driven under one mutex; native lines are written after it is
//!   released, under the children's I/O lock taken before (lock order bridge → io), so
//!   lines reach each child in the bridge's order. Bridge calls that produce nothing send
//!   nothing to the client (no UI wake).

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use serde_json::Value;

use super::launch::CliFeatures;
use super::{ChildId, ClaudeBridge, ClaudeConfig, ClaudeOut, LaunchSpec};
use crate::jsonrpc::{self, Line, LineReader};
use crate::registry::{ProbeRunner, StdRunner};
use crate::transport::{EnvSpec, ExitInfo, SpawnSpec, Supervisor, Transport, spawn_local};
use crate::util::lock;

/// Longest accepted stream-json line from a child (tool results can be big).
pub const MAX_CHILD_LINE: usize = 32 << 20;
const TO_CLIENT_CAP: usize = 256;

/// Counters of one Claude connection (tests, diagnostics).
#[derive(Debug, Default)]
pub struct SeamStats {
    pub spawns: AtomicU64,
    pub child_lines: AtomicU64,
    pub child_lines_too_long: AtomicU64,
    pub client_messages: AtomicU64,
    pub to_client: AtomicU64,
    /// Bridge calls that produced output.
    pub busy_calls: AtomicU64,
}

enum IoOp {
    Write(ChildId, String),
    Close(ChildId),
}

struct Kid {
    stdin: Option<Box<dyn Write + Send>>,
    sup: Option<Arc<dyn Supervisor>>,
}

#[derive(Default)]
struct Life {
    closed: bool,
    live: usize,
}

struct Inner {
    bridge: Mutex<ClaudeBridge>,
    io: Mutex<HashMap<ChildId, Kid>>,
    to_client: Mutex<Option<Sender<Vec<u8>>>>,
    template: SpawnSpec,
    max_line: usize,
    life: Mutex<Life>,
    life_cv: Condvar,
    stats: Arc<SeamStats>,
    /// Conformance checks only: every native line in both directions (can contain
    /// account details: never enabled by the app).
    capture: Option<Mutex<std::fs::File>>,
    /// The feature probe still to run (program, its leading args).
    probe: Mutex<Option<(std::path::PathBuf, Vec<String>)>>,
}

impl Inner {
    fn drive(self: &Arc<Self>, f: impl FnOnce(&mut ClaudeBridge) -> Vec<ClaudeOut>) {
        let mut b = lock(&self.bridge);
        let mut queue: VecDeque<ClaudeOut> = f(&mut b).into();
        if !queue.is_empty() {
            self.stats.busy_calls.fetch_add(1, Ordering::Relaxed);
        }
        let mut ops: Vec<IoOp> = Vec::new();
        while let Some(o) = queue.pop_front() {
            match o {
                ClaudeOut::ToClient(v) => {
                    let tx = lock(&self.to_client).clone();
                    if let Some(tx) = tx
                        && tx.send(jsonrpc::encode(&v)).is_ok()
                    {
                        self.stats.to_client.fetch_add(1, Ordering::Relaxed);
                    }
                }
                ClaudeOut::Spawn { child, spec } => {
                    if let Err(e) = self.start_child(child, spec) {
                        queue.extend(b.on_child_spawn_failed(child, e));
                    }
                }
                ClaudeOut::ToChild { child, line } => ops.push(IoOp::Write(child, line)),
                ClaudeOut::CloseChild { child } => ops.push(IoOp::Close(child)),
            }
        }
        if ops.is_empty() {
            return;
        }
        let mut io = lock(&self.io);
        drop(b);
        for op in ops {
            match op {
                IoOp::Write(c, mut l) => {
                    self.record(c, "in", &l);
                    if let Some(w) = io.get_mut(&c).and_then(|k| k.stdin.as_mut()) {
                        l.retain(|ch| ch != '\n' && ch != '\r');
                        l.push('\n');
                        if w.write_all(l.as_bytes()).and_then(|_| w.flush()).is_err() {
                            log::debug!("claude bridge: stdin of child {c} closed");
                        }
                    }
                }
                IoOp::Close(c) => {
                    if let Some(k) = io.get_mut(&c) {
                        k.stdin = None;
                    }
                }
            }
        }
    }

    /// Start one child (called with the bridge lock held; takes the io lock briefly).
    fn start_child(self: &Arc<Self>, child: ChildId, l: LaunchSpec) -> Result<(), String> {
        if lock(&self.life).closed {
            return Err("the connection is closing".into());
        }
        let mut env = self.template.env.clone();
        env.set.extend(l.env);
        // The template's own args come first (e.g. the script an interpreter runs).
        let mut args = self.template.args.clone();
        args.extend(l.args);
        let spec = SpawnSpec {
            program: l.program,
            args,
            env: EnvSpec { inherit: env.inherit, set: env.set, remove: env.remove },
            cwd: l.cwd.unwrap_or_else(|| self.template.cwd.clone()),
            target: self.template.target.clone(),
            reaper: self.template.reaper.clone(),
        };
        let t = spawn_local(&spec).map_err(|e| format!("{e:#}"))?;
        self.stats.spawns.fetch_add(1, Ordering::Relaxed);
        let Transport { reader, writer, stderr, supervisor } = t;
        lock(&self.io).insert(child, Kid { stdin: Some(writer), sup: supervisor.clone() });
        lock(&self.life).live += 1;
        if let Some(err) = stderr {
            let _ = std::thread::Builder::new().name("claude-err".into()).spawn(move || {
                let mut r = LineReader::new(err, 8 * 1024);
                while let Ok(Some(l)) = r.next_line() {
                    if let Line::Message(b) = l {
                        log::debug!("claude stderr: {} bytes", b.len());
                    }
                }
            });
        }
        let me = self.clone();
        let sup = supervisor.clone();
        let spawned = std::thread::Builder::new().name("claude-read".into()).spawn(move || {
            let mut r = LineReader::new(reader, me.max_line);
            loop {
                match r.next_line() {
                    Ok(Some(Line::Message(bytes))) => {
                        me.stats.child_lines.fetch_add(1, Ordering::Relaxed);
                        let line = String::from_utf8_lossy(&bytes);
                        me.record(child, "out", &line);
                        me.drive(|b| b.on_child_line(child, &line));
                    }
                    Ok(Some(Line::TooLong(n))) => {
                        me.stats.child_lines_too_long.fetch_add(1, Ordering::Relaxed);
                        log::warn!("claude bridge: a line of {n} bytes exceeds the {} byte limit; dropped", me.max_line);
                    }
                    Ok(None) | Err(_) => break,
                }
            }
            let code = match &sup {
                Some(s) => {
                    s.wait_exit();
                    s.reap().code
                }
                None => None,
            };
            me.drive(|b| b.on_child_exit(child, code));
            lock(&me.io).remove(&child);
            let mut life = lock(&me.life);
            life.live = life.live.saturating_sub(1);
            if life.closed && life.live == 0 {
                *lock(&me.to_client) = None;
            }
            me.life_cv.notify_all();
        });
        if let Err(e) = spawned {
            if let Some(s) = supervisor {
                s.kill();
            }
            lock(&self.io).remove(&child);
            let mut life = lock(&self.life);
            life.live = life.live.saturating_sub(1);
            return Err(e.to_string());
        }
        Ok(())
    }

    fn record(&self, child: ChildId, dir: &str, line: &str) {
        if let Some(f) = &self.capture {
            let _ = writeln!(lock(f), "{}", serde_json::json!({ "child": child, dir: line }));
        }
    }

    /// The client is gone: close every child's stdin (Claude Code exits on EOF).
    fn close(&self) {
        let mut life = lock(&self.life);
        life.closed = true;
        for k in lock(&self.io).values_mut() {
            k.stdin = None;
        }
        if life.live == 0 {
            *lock(&self.to_client) = None;
        }
        self.life_cv.notify_all();
    }

    fn kill_all(&self) {
        let sups: Vec<Arc<dyn Supervisor>> = lock(&self.io).values_mut().filter_map(|k| {
            k.stdin = None;
            k.sup.clone()
        }).collect();
        for s in sups {
            s.kill();
        }
    }
}

struct ClientWriter {
    inner: Arc<Inner>,
    buf: Vec<u8>,
}

impl Write for ClientWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        while let Some(i) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=i).collect();
            let line = &line[..line.len() - 1];
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let probe = lock(&self.inner.probe).take();
            if let Some((program, pre)) = probe {
                let f = probe_features(&program, &pre, &StdRunner);
                self.inner.drive(|b| b.set_features(f));
            }
            match serde_json::from_slice::<Value>(line) {
                Ok(v) => {
                    self.inner.stats.client_messages.fetch_add(1, Ordering::Relaxed);
                    self.inner.drive(|b| b.on_client(v));
                }
                Err(e) => log::warn!("claude bridge: unparseable line from the ACP client: {e}"),
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for ClientWriter {
    fn drop(&mut self) {
        self.inner.close();
    }
}

struct ClientReader {
    rx: Receiver<Vec<u8>>,
    cur: Vec<u8>,
    pos: usize,
}

impl Read for ClientReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.cur.len() {
            match self.rx.recv() {
                Ok(b) => {
                    self.cur = b;
                    self.pos = 0;
                }
                Err(_) => return Ok(0),
            }
        }
        let n = out.len().min(self.cur.len() - self.pos);
        out[..n].copy_from_slice(&self.cur[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// The connection's supervisor: "exited" = the client closed and every child is gone.
struct ChildrenSupervisor {
    inner: Arc<Inner>,
}

impl Supervisor for ChildrenSupervisor {
    fn wait_exit(&self) {
        let mut life = lock(&self.inner.life);
        while !(life.closed && life.live == 0) {
            life = self.inner.life_cv.wait(life).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn reap(&self) -> ExitInfo {
        self.inner.kill_all();
        ExitInfo::default()
    }

    fn kill(&self) {
        self.inner.close();
        self.inner.kill_all();
    }

    fn pid(&self) -> Option<u32> {
        None
    }
}

/// Run `claude --help` / `claude auth --help` (bounded, with a deadline) and read the
/// features. Never on the UI thread.
pub fn probe_features(program: &std::path::Path, pre: &[String], runner: &dyn ProbeRunner) -> Option<CliFeatures> {
    let with = |a: &[&str]| pre.iter().cloned().chain(a.iter().map(|s| s.to_string())).collect::<Vec<String>>();
    let (_, help) = runner.run(program, &with(&["--help"]), Duration::from_secs(10))?;
    if !help.contains("--output-format") {
        return None;
    }
    let auth = runner.run(program, &with(&["auth", "--help"]), Duration::from_secs(10)).map(|(_, t)| t);
    Some(CliFeatures::from_help(&help, auth.as_deref()))
}

/// Start a Claude connection: the ACP client talks to the returned transport; a `claude`
/// child is started from `template` (the registry's spawn spec for the user's `claude`)
/// per session. `probe`: detect the CLI's features with `claude --help` first (on the
/// connection's writer thread, before the first message); otherwise `cfg.features` is
/// used as given.
pub fn transport(template: SpawnSpec, cfg: ClaudeConfig, probe: bool, max_line: usize) -> std::io::Result<(Transport, Arc<SeamStats>)> {
    transport_with_capture(template, cfg, probe, max_line, None)
}

/// [`transport`] that also writes every native line to `capture` (live conformance
/// checks; the file can contain account details).
pub fn transport_with_capture(
    template: SpawnSpec,
    cfg: ClaudeConfig,
    probe: bool,
    max_line: usize,
    capture: Option<std::fs::File>,
) -> std::io::Result<(Transport, Arc<SeamStats>)> {
    let program = cfg.program.clone();
    let pre: Vec<String> = template.args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    let bridge = if probe { ClaudeBridge::awaiting_features(cfg) } else { ClaudeBridge::new(cfg) };
    let (tx, rx) = crossbeam_channel::bounded::<Vec<u8>>(TO_CLIENT_CAP);
    let stats = Arc::new(SeamStats::default());
    let inner = Arc::new(Inner {
        bridge: Mutex::new(bridge),
        io: Mutex::new(HashMap::new()),
        to_client: Mutex::new(Some(tx)),
        template,
        max_line,
        life: Mutex::new(Life::default()),
        life_cv: Condvar::new(),
        stats: stats.clone(),
        capture: capture.map(Mutex::new),
        probe: Mutex::new(probe.then_some((program, pre))),
    });
    let sup: Arc<dyn Supervisor> = Arc::new(ChildrenSupervisor { inner: inner.clone() });
    Ok((
        Transport {
            reader: Box::new(ClientReader { rx, cur: Vec::new(), pos: 0 }),
            writer: Box::new(ClientWriter { inner, buf: Vec::new() }),
            stderr: None,
            supervisor: Some(sup),
        },
        stats,
    ))
}

/// A seed for session ids (not a secret: ids only need to be unique).
pub fn seed() -> u64 {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    t ^ ((std::process::id() as u64) << 32) ^ (&t as *const u64 as u64)
}
