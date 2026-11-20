//! The seam for the Claude bridge: like [`crate::bridge::bridge_transport`], but with one
//! supervised `claude` child PER SESSION (Claude Code takes the session id, mode and cwd
//! as launch arguments). The ACP client sees one ordinary [`Transport`].
//!
//! * Children are started with [`crate::transport::spawn_local`] from the registry's
//!   spawn spec (resolved program, inherited environment, the Linux reaper): own process
//!   group / Job Object, killed with their tree when the connection ends.
//! * Threads per live child: `claude-read` (stdout lines into the bridge, then the exit),
//!   `claude-write` (its stdin, from a bounded queue: [`crate::bridge::ChildWriter`]) and
//!   `claude-err` (stderr drained: a byte count at debug level). All block in the OS or on
//!   a channel when idle: no wakeups. A session close / eviction adds a short-lived
//!   `claude-close` (EOF, then the tree is killed if the child is still there after
//!   [`CLOSE_GRACE`]).
//! * **Killing never waits on a child.** No lock is held across a write to or a read from
//!   a child: the bridge pushes lines into each child's queue (never blocking); a full
//!   queue = that child stopped reading: its session fails ("Claude Code stopped
//!   responding") and its tree is killed, the other sessions carry on. Kill / close take
//!   only locks that no I/O holds.
//! * Children are started ONLY from the connection's writer thread (`acp-write`, which
//!   lives as long as the connection): on Linux `PR_SET_PDEATHSIG` fires when the
//!   SPAWNING THREAD exits, so a child started from a short-lived thread would be killed
//!   with it. For the same reason the `claude --help` feature probe runs on that thread,
//!   before the first client message is handled (never on the UI thread), unless the probe
//!   result is already in [`probe_cached`]'s cache.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use serde_json::Value;

use super::launch::CliFeatures;
use super::{ChildId, ClaudeBridge, ClaudeConfig, ClaudeOut, LaunchSpec};
use crate::bridge::{ChildWriter, NATIVE_QUEUE, Push, child_writer, drain_stderr};
use crate::jsonrpc::{self, Line, LineReader};
use crate::registry::{ProbeRunner, StdRunner};
use crate::transport::{EnvSpec, ExitInfo, SpawnSpec, Supervisor, Transport, spawn_local};
use crate::util::lock;

/// Longest accepted stream-json line from a child (tool results can be big).
pub const MAX_CHILD_LINE: usize = 32 << 20;
const TO_CLIENT_CAP: usize = 256;
/// How long a closed child (session close, eviction) gets after its stdin closed before
/// its tree is killed. The same as the connection's stop bound.
pub const CLOSE_GRACE: Duration = crate::connection::STOP_BOUND;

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
    /// Children whose input queue filled up (killed).
    pub stalled: AtomicU64,
    /// Closed children that had to be killed after the grace period.
    pub close_kills: AtomicU64,
}

/// Set when a child's `claude-read` thread saw its exit.
#[derive(Default)]
struct Exited {
    done: Mutex<bool>,
    cv: Condvar,
}

impl Exited {
    fn set(&self) {
        *lock(&self.done) = true;
        self.cv.notify_all();
    }
    /// Wait until set or `d` passed; true when set.
    fn wait(&self, d: Duration) -> bool {
        let end = Instant::now() + d;
        let mut g = lock(&self.done);
        while !*g {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            g = self.cv.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        true
    }
}

struct Kid {
    stdin: Option<ChildWriter>,
    sup: Option<Arc<dyn Supervisor>>,
    exited: Arc<Exited>,
}

#[derive(Default)]
struct Life {
    closed: bool,
    live: usize,
}

struct Inner {
    bridge: Mutex<ClaudeBridge>,
    /// Locked only for map updates and non-blocking pushes; never across I/O.
    kids: Mutex<HashMap<ChildId, Kid>>,
    to_client: Mutex<Option<Sender<Vec<u8>>>>,
    template: SpawnSpec,
    max_line: usize,
    life: Mutex<Life>,
    life_cv: Condvar,
    stats: Arc<SeamStats>,
    /// Conformance checks only: every native line in both directions (can contain
    /// account details: written with account fields removed; never enabled by the app).
    capture: Option<Mutex<std::fs::File>>,
    /// The feature probe still to run (program, its leading args).
    probe: Mutex<Option<(PathBuf, Vec<String>)>>,
}

impl Inner {
    fn drive(self: &Arc<Self>, f: impl FnOnce(&mut ClaudeBridge) -> Vec<ClaudeOut>) {
        let mut b = lock(&self.bridge);
        let mut queue: VecDeque<ClaudeOut> = f(&mut b).into();
        if !queue.is_empty() {
            self.stats.busy_calls.fetch_add(1, Ordering::Relaxed);
        }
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
                ClaudeOut::ToChild { child, line } => {
                    self.record(child, "in", &line);
                    let pushed = lock(&self.kids).get(&child).and_then(|k| k.stdin.as_ref()).map(|w| w.push(line));
                    if pushed == Some(Push::Full) {
                        self.stats.stalled.fetch_add(1, Ordering::Relaxed);
                        log::warn!("claude bridge: child {child} stopped reading its input; stopping it");
                        self.kill_child(child);
                        queue.extend(b.on_child_stalled(child));
                    }
                }
                ClaudeOut::CloseChild { child } => self.close_child(child),
            }
        }
    }

    /// Start one child (called with the bridge lock held; takes the kids lock briefly).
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
        let stdin = match child_writer("claude-write", writer, NATIVE_QUEUE) {
            Ok(w) => w,
            Err(e) => {
                if let Some(s) = &supervisor {
                    s.kill();
                }
                return Err(e.to_string());
            }
        };
        let exited = Arc::new(Exited::default());
        lock(&self.kids).insert(child, Kid { stdin: Some(stdin), sup: supervisor.clone(), exited: exited.clone() });
        lock(&self.life).live += 1;
        if let Some(err) = stderr {
            drain_stderr("claude-err", "claude", err);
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
            exited.set();
            me.drive(|b| b.on_child_exit(child, code));
            lock(&me.kids).remove(&child);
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
            lock(&self.kids).remove(&child);
            let mut life = lock(&self.life);
            life.live = life.live.saturating_sub(1);
            return Err(e.to_string());
        }
        Ok(())
    }

    /// Capture one native line with its account fields removed (never written).
    fn record(&self, child: ChildId, dir: &str, line: &str) {
        if let Some(f) = &self.capture {
            let mut v: Value = serde_json::from_str(line).unwrap_or_else(|_| Value::String("(not JSON)".into()));
            crate::bridge::redact_account(&mut v);
            let _ = writeln!(lock(f), "{}", serde_json::json!({ "child": child, dir: v }));
        }
    }

    /// Close one child: EOF now (after its queued lines), its tree killed if it is still
    /// there after [`CLOSE_GRACE`]. Never waits here.
    fn close_child(&self, child: ChildId) {
        let (sup, exited) = {
            let mut kids = lock(&self.kids);
            let Some(k) = kids.get_mut(&child) else { return };
            k.stdin = None;
            (k.sup.clone(), k.exited.clone())
        };
        let Some(sup) = sup else { return };
        let stats = self.stats.clone();
        let spawned = std::thread::Builder::new().name("claude-close".into()).spawn(move || {
            if !exited.wait(CLOSE_GRACE) {
                stats.close_kills.fetch_add(1, Ordering::Relaxed);
                sup.kill();
            }
        });
        if spawned.is_err() {
            // no thread: no grace either
            if let Some(s) = lock(&self.kids).get(&child).and_then(|k| k.sup.clone()) {
                s.kill();
            }
        }
    }

    /// Kill one child's tree now.
    fn kill_child(&self, child: ChildId) {
        let sup = {
            let mut kids = lock(&self.kids);
            let Some(k) = kids.get_mut(&child) else { return };
            k.stdin = None;
            k.sup.clone()
        };
        if let Some(s) = sup {
            s.kill();
        }
    }

    /// The client is gone: close every child's stdin (Claude Code exits on EOF).
    fn close(&self) {
        let mut life = lock(&self.life);
        life.closed = true;
        for k in lock(&self.kids).values_mut() {
            k.stdin = None;
        }
        if life.live == 0 {
            *lock(&self.to_client) = None;
        }
        self.life_cv.notify_all();
    }

    fn kill_all(&self) {
        let sups: Vec<Arc<dyn Supervisor>> = lock(&self.kids)
            .values_mut()
            .filter_map(|k| {
                k.stdin = None;
                k.sup.clone()
            })
            .collect();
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
                let f = probe_cached(&program, &pre, &StdRunner);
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

/// Run `claude --version`, `claude --help` and `claude auth --help` (bounded, with a
/// deadline) and read the features. Never on the UI thread.
///
/// Note (checked with 2.1.329): `--help` and `--version` short-circuit option parsing:
/// `claude --no-such-flag --help` exits 0. So no help/version-type invocation can prove
/// that an option is accepted; the options are read from their DEFINITION lines in the
/// help text (an option at the start of a line, not a mention in prose), and the version
/// is checked against the tested range ([`super::launch::TESTED_MIN`]).
pub fn probe_features(program: &Path, pre: &[String], runner: &dyn ProbeRunner) -> Option<CliFeatures> {
    let with = |a: &[&str]| pre.iter().cloned().chain(a.iter().map(|s| s.to_string())).collect::<Vec<String>>();
    let (_, help) = runner.run(program, &with(&["--help"]), Duration::from_secs(10))?;
    if !help.contains("--output-format") {
        return None;
    }
    let auth = runner.run(program, &with(&["auth", "--help"]), Duration::from_secs(10)).map(|(_, t)| t);
    let version = runner.run(program, &with(&["--version"]), Duration::from_secs(10)).map(|(_, t)| t);
    let mut f = CliFeatures::from_help(&help, auth.as_deref());
    f.version = version.as_deref().and_then(super::launch::version_from_output);
    Some(f)
}

type ProbeKey = (PathBuf, Vec<String>, Option<(u64, std::time::SystemTime)>);

fn probe_cache() -> &'static Mutex<HashMap<ProbeKey, Option<CliFeatures>>> {
    static C: OnceLock<Mutex<HashMap<ProbeKey, Option<CliFeatures>>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn probe_key(program: &Path, pre: &[String]) -> ProbeKey {
    let stamp = std::fs::metadata(program).ok().and_then(|m| Some((m.len(), m.modified().ok()?)));
    (program.to_path_buf(), pre.to_vec(), stamp)
}

/// The probe result for this exact `claude` binary (path, size, modification time), if one
/// ran in this process. Never blocks on a process (the gate dialog can call it).
pub fn probe_result(program: &Path, pre: &[String]) -> Option<Option<CliFeatures>> {
    lock(probe_cache()).get(&probe_key(program, pre)).cloned()
}

/// [`probe_features`] through the process-wide cache (keyed by the binary's path, size and
/// modification time). Blocking: never on the UI thread.
pub fn probe_cached(program: &Path, pre: &[String], runner: &dyn ProbeRunner) -> Option<CliFeatures> {
    let key = probe_key(program, pre);
    if let Some(f) = lock(probe_cache()).get(&key) {
        return f.clone();
    }
    let f = probe_features(program, pre, runner);
    let mut c = lock(probe_cache());
    if c.len() > 16 {
        c.clear();
    }
    c.insert(key, f.clone());
    f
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
/// checks; account fields are removed before a line is written).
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
        kids: Mutex::new(HashMap::new()),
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
