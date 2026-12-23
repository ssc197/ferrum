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
//! * Children are started ONLY on the seam's `claude-spawn` thread, which lives until the
//!   client closed and every child is gone: on Linux `PR_SET_PDEATHSIG` fires when the
//!   SPAWNING THREAD exits, so a child started from a short-lived thread (a closed child's
//!   reader, which used to start the session that waited for its slot) is killed with it.
//!   Lines for a child that is not started yet wait in order and are written first.
//! * **The project-configuration gate before EVERY spawn**:
//!   [`crate::project_config::SpawnGate::check`] runs on `claude-spawn` right before
//!   each `spawn_local` (a fresh bounded scan, no lock held: the other sessions carry on).
//!   A refused spawn does not happen; the session's `session/new` / prompt fails with an
//!   error that contains [`crate::project_config::GATE_CHANGED`], and the app asks again.
//! * The `claude --help` feature probe runs on the connection's writer thread before the
//!   first client message is handled (never on the UI thread), unless the probe result is
//!   already in [`probe_cached`]'s cache.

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
use crate::project_config::SpawnGate;
use crate::hostops::{SpawnError, Spawner};
use crate::registry::ProbeRunner;
use crate::transport::{EnvSpec, ExitInfo, SpawnSpec, Supervisor, Transport};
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
    /// Project-configuration checks right before a spawn, and the spawns they refused.
    pub gate_checks: AtomicU64,
    pub gate_refused: AtomicU64,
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
    /// Not started yet (the spawner has it): lines for it wait here, in order.
    pending: Option<Vec<String>>,
    /// Closed or killed before it was started: the spawner does not start it.
    cancelled: bool,
}

/// Lines kept for a child that is not started yet (the `initialize` control request, a
/// queued prompt): more means something is wrong; it is treated like a full input queue.
const PENDING_CAP: usize = 64;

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
    /// The program and its leading arguments, to read its version at each start (`None`: the
    /// features were given, nothing is probed).
    program: Option<(PathBuf, Vec<String>)>,
    /// The feature probe still to run (program, its leading args).
    probe: Mutex<Option<(PathBuf, Vec<String>)>>,
    /// The project-configuration gate checked right before every spawn.
    gate: Option<Arc<SpawnGate>>,
    /// Where the children run: this machine, or a remote host (gate check and spawn are one
    /// step there).
    spawner: Arc<dyn Spawner>,
    /// Runs the feature probe on the children's host.
    runner: Arc<dyn ProbeRunner + Send + Sync>,
    /// To the `claude-spawn` thread: the children to start, in order. Dropped (the thread
    /// ends) once the client closed and every child is gone.
    spawn_tx: Mutex<Option<Sender<(ChildId, LaunchSpec)>>>,
    /// The MCP servers of new processes (`--mcp-config`).
    mcp: super::launch::McpCell,
    /// The `--settings` document of new processes (Ferrum's switches, see
    /// `customize::control`).
    settings: super::launch::McpCell,
    /// The project's instructions of new processes (`--append-system-prompt-file`).
    instructions: super::launch::McpCell,
    /// Private launch files written for this connection (removed when it closes).
    private_files: Mutex<Vec<String>>,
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
                    if let Err(e) = self.request_spawn(child, spec) {
                        queue.extend(b.on_child_spawn_failed(child, e));
                    }
                }
                ClaudeOut::ToChild { child, line } => {
                    self.record(child, "in", &line);
                    let pushed = {
                        let mut kids = lock(&self.kids);
                        match kids.get_mut(&child) {
                            Some(Kid { pending: Some(p), .. }) if p.len() >= PENDING_CAP => Some(Push::Full),
                            Some(Kid { pending: Some(p), .. }) => {
                                p.push(line);
                                Some(Push::Queued)
                            }
                            Some(k) => k.stdin.as_ref().map(|w| w.push(line)),
                            None => None,
                        }
                    };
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

    /// Hand a child to the `claude-spawn` thread (never blocks; called with the bridge
    /// lock held). Its slot counts as live from now on, so the connection does not end
    /// while a start is pending.
    fn request_spawn(&self, child: ChildId, l: LaunchSpec) -> Result<(), String> {
        {
            let mut life = lock(&self.life);
            if life.closed {
                return Err("the connection is closing".into());
            }
            life.live += 1;
        }
        lock(&self.kids).insert(child, Kid { stdin: None, sup: None, exited: Arc::new(Exited::default()), pending: Some(Vec::new()), cancelled: false });
        let sent = lock(&self.spawn_tx).as_ref().is_some_and(|tx| tx.send((child, l)).is_ok());
        if !sent {
            lock(&self.kids).remove(&child);
            self.release_slot();
            return Err("the connection is closing".into());
        }
        Ok(())
    }

    /// A reserved or live slot is free again.
    fn release_slot(&self) {
        let mut life = lock(&self.life);
        life.live = life.live.saturating_sub(1);
        if life.closed && life.live == 0 {
            *lock(&self.to_client) = None;
            *lock(&self.spawn_tx) = None;
        }
        self.life_cv.notify_all();
    }

    /// On the `claude-spawn` thread: the project-configuration gate, then the spawn. No
    /// lock is held during the gate's scan or the spawn (other sessions carry on).
    fn spawn_one(self: &Arc<Self>, child: ChildId, l: LaunchSpec) {
        let cancelled = lock(&self.kids).get(&child).is_none_or(|k| k.cancelled);
        let closed = lock(&self.life).closed;
        let r = if cancelled {
            Err(None)
        } else if closed {
            Err(Some("the connection is closing".to_string()))
        } else {
            if self.gate.is_some() {
                self.stats.gate_checks.fetch_add(1, Ordering::Relaxed);
            }
            // closed / killed during the gate's scan: not started
            let gone = || lock(&self.kids).get(&child).is_none_or(|k| k.cancelled) || lock(&self.life).closed;
            match self.start_child(child, l, &gone) {
                Ok(()) => {
                    // a file check only, unless the program was updated since it was last read
                    if let Some(v) = self.program.as_ref().and_then(|(p, pre)| probe_cached(p, pre, &*self.runner)).and_then(|f| f.version) {
                        self.drive(|b| b.on_child_version(child, v));
                    }
                    Ok(())
                }
                Err(SpawnError::Gate(e)) => {
                    self.stats.gate_refused.fetch_add(1, Ordering::Relaxed);
                    log::warn!("claude bridge: not starting claude: {e}");
                    Err(Some(e))
                }
                Err(SpawnError::Cancelled) if lock(&self.life).closed => Err(Some("the connection is closing".to_string())),
                Err(SpawnError::Cancelled) => Err(None),
                Err(SpawnError::Failed(e)) => Err(Some(e)),
            }
        };
        if let Err(why) = r {
            lock(&self.kids).remove(&child);
            self.release_slot();
            match why {
                // closed before it started: for the bridge it is a closed child that is gone
                None => self.drive(|b| b.on_child_exit(child, None)),
                Some(e) => self.drive(|b| b.on_child_spawn_failed(child, e)),
            }
        }
    }

    /// Fill the `--mcp-config` slot of a plan: the servers of [`super::launch::McpCell`]
    /// (without the reserved name: [`super::hub::strip_reserved`]) in a file only this user
    /// can read (on the children's host; never on the command line, where other users could
    /// read env values), or no `--mcp-config` at all.
    fn mcp_args(&self, args: Vec<std::ffi::OsString>) -> Vec<std::ffi::OsString> {
        let slot = std::ffi::OsStr::new(super::launch::MCP_CONFIG_SLOT);
        let Some(i) = args.iter().position(|a| a == slot) else { return args };
        let mut args = args;
        let sid = args.iter().position(|a| a == "--session-id" || a == "--resume").and_then(|j| args.get(j + 1)).map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let name: String = format!("mcp-{sid}.json").chars().filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c)).collect();
        // the name `ferrum` and SDK-type entries are Ferrum's own: never in this document
        match self.mcp.get().map(|json| self.spawner.write_private(&name, &super::hub::strip_reserved(&json))) {
            Some(Ok(path)) => {
                args[i] = path.into_os_string();
                let mut f = lock(&self.private_files);
                if !f.contains(&name) {
                    f.push(name);
                }
            }
            other => {
                if let Some(Err(e)) = other {
                    log::warn!("claude bridge: the MCP servers could not be passed ({e}); starting without any");
                }
                args.drain(i - 1..=i);
            }
        }
        args
    }

    /// The `--settings` of a plan: the app's document (Ferrum's switches: skills, subagents,
    /// plugins turned off, the hooks the user turned on) replaces the safe launch's
    /// `{"disableAllHooks":true}` — in a file only this user can read. Without a document,
    /// or when the file cannot be written, the safe value stays (fail closed: no hook runs).
    /// With the project's settings loaded (no `--settings` in the plan) a non-empty document
    /// is added.
    fn settings_args(&self, mut args: Vec<std::ffi::OsString>) -> Vec<std::ffi::OsString> {
        const SAFE: &str = r#"{"disableAllHooks":true}"#;
        let Some(doc) = self.settings.get() else { return args };
        let at = args.iter().position(|a| a == "--settings");
        let safe_slot = at.is_some_and(|i| args.get(i + 1).is_some_and(|v| v == SAFE));
        if at.is_some() && !safe_slot {
            return args;
        }
        let plain: serde_json::Value = serde_json::from_str(&doc).unwrap_or(serde_json::Value::Null);
        if !plain.is_object() || doc == SAFE || (at.is_none() && plain.as_object().is_some_and(|o| o.is_empty())) {
            return args;
        }
        if at.is_none() && !lock(&self.bridge).cfg.features.settings {
            return args;
        }
        let sid = args.iter().position(|a| a == "--session-id" || a == "--resume").and_then(|j| args.get(j + 1)).map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let name: String = format!("settings-{sid}.json").chars().filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c)).collect();
        match self.spawner.write_private(&name, &doc) {
            Ok(path) => {
                match at {
                    Some(i) => args[i + 1] = path.into_os_string(),
                    None => args.extend(["--settings".into(), path.into_os_string()]),
                }
                let mut f = lock(&self.private_files);
                if !f.contains(&name) {
                    f.push(name);
                }
            }
            Err(e) => log::warn!("claude bridge: Ferrum's launch settings could not be passed ({e}); starting with every hook off and nothing else switched"),
        }
        args
    }

    /// "Load this project's instructions": the app's document (the project's CLAUDE.md,
    /// rules, CLAUDE.local.md, computed from the files right before this start) goes in a
    /// file only this user can read and is passed as `--append-system-prompt-file <file>`
    /// (instruction text can be long and other users can read command lines). An
    /// `--append-system-prompt=<text>` of the session is moved into the same file (first),
    /// so exactly one append source is passed. No document, no flag, or a file that cannot
    /// be written: the plan stays as it is (the instructions are not loaded).
    fn instructions_args(&self, mut args: Vec<std::ffi::OsString>) -> Vec<std::ffi::OsString> {
        if !lock(&self.bridge).cfg.features.append_system_prompt_file {
            return args;
        }
        let Some(doc) = self.instructions.get().filter(|d| !d.trim().is_empty()) else { return args };
        let at = args.iter().position(|a| a.to_string_lossy().starts_with("--append-system-prompt="));
        let mut text = String::new();
        if let Some(i) = at {
            text.push_str(args[i].to_string_lossy().trim_start_matches("--append-system-prompt="));
            text.push_str("\n\n");
        }
        text.push_str(&doc);
        let sid = args.iter().position(|a| a == "--session-id" || a == "--resume").and_then(|j| args.get(j + 1)).map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let name: String = format!("instructions-{sid}.md").chars().filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c)).collect();
        match self.spawner.write_private(&name, &text) {
            Ok(path) => {
                if let Some(i) = at {
                    args.remove(i);
                }
                args.extend(["--append-system-prompt-file".into(), path.into_os_string()]);
                // the spawn's gate check builds the document again from the files and
                // refuses when it is not exactly this text (same step as the write)
                if let Some(g) = &self.gate {
                    g.set_document(Some(crate::project_config::document_sha(&doc)));
                }
                let mut f = lock(&self.private_files);
                if !f.contains(&name) {
                    f.push(name);
                }
            }
            Err(e) => log::warn!("claude bridge: the project's instructions could not be passed ({e}); starting without them"),
        }
        args
    }

    /// Start one child whose slot is reserved (on the `claude-spawn` thread, no lock held
    /// across the spawn): then the lines that waited for it, then its reader thread.
    fn start_child(self: &Arc<Self>, child: ChildId, l: LaunchSpec, gone: &dyn Fn() -> bool) -> Result<(), SpawnError> {
        let mut env = self.template.env.clone();
        // `FERRUM_VAULT_URL` only as the session's own (`transport::spawn_local` removes an
        // inherited one). On a remote host the
        // spawner passes it only for the port that host's server reported for its relay, and the
        // server only for its own relay's port.
        env.set.retain(|(k, _)| !crate::launchguard::is_vault_url_var(k));
        env.set.extend(l.env);
        // The template's own args come first (e.g. the script an interpreter runs).
        let mut args = self.template.args.clone();
        if let Some(g) = &self.gate {
            g.set_document(None);
        }
        let a = self.mcp_args(l.args);
        let a = self.settings_args(a);
        args.extend(self.instructions_args(a));
        let spec = SpawnSpec {
            program: l.program,
            args,
            env: EnvSpec { inherit: env.inherit, set: env.set, remove: env.remove },
            cwd: l.cwd.unwrap_or_else(|| self.template.cwd.clone()),
            target: self.template.target.clone(),
            reaper: self.template.reaper.clone(),
            chosen_modes: l.chosen_modes,
        };
        // The gate (a fresh scan compared with what the user accepted) and the spawn are the
        // spawner's ONE step: on a remote host both happen there, in one request.
        let t = self.spawner.spawn(&spec, self.gate.as_deref(), gone);
        if let Some(g) = &self.gate {
            g.set_document(None);
        }
        let t = t?;
        self.stats.spawns.fetch_add(1, Ordering::Relaxed);
        let Transport { reader, writer, stderr, supervisor } = t;
        let stdin = match child_writer("claude-write", writer, NATIVE_QUEUE) {
            Ok(w) => w,
            Err(e) => {
                if let Some(s) = &supervisor {
                    s.kill();
                }
                return Err(SpawnError::Failed(e.to_string()));
            }
        };
        // The lines that waited go first (in order); a child closed meanwhile gets EOF at
        // once (after them) and the close grace applies; the connection closed meanwhile:
        // EOF too (it exits like its siblings).
        let (exited, close_now) = {
            // the same lock order as `close` (life, then kids)
            let life = lock(&self.life);
            let closed = life.closed;
            let mut kids = lock(&self.kids);
            let Some(k) = kids.get_mut(&child) else {
                drop(kids);
                drop(life);
                if let Some(s) = &supervisor {
                    s.kill();
                }
                return Err(SpawnError::Failed("the child was dropped before it started".into()));
            };
            for line in k.pending.take().unwrap_or_default() {
                let _ = stdin.push(line);
            }
            let close_now = k.cancelled;
            k.stdin = (!close_now && !closed).then_some(stdin);
            k.sup = supervisor.clone();
            (k.exited.clone(), close_now)
        };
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
            me.release_slot();
        });
        if let Err(e) = spawned {
            if let Some(s) = supervisor {
                s.kill();
            }
            return Err(SpawnError::Failed(e.to_string()));
        }
        if close_now {
            self.close_child(child);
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
            if k.pending.is_some() {
                // not started yet: the spawner does not start it (and reports it gone)
                k.cancelled = true;
                return;
            }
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
            k.cancelled = true;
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
            *lock(&self.spawn_tx) = None;
        }
        self.life_cv.notify_all();
    }

    fn kill_all(&self) {
        let sups: Vec<Arc<dyn Supervisor>> = lock(&self.kids)
            .values_mut()
            .filter_map(|k| {
                k.stdin = None;
                k.cancelled = true;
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
                let f = probe_cached(&program, &pre, &*self.inner.runner);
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

/// (host, program, leading args, the binary's length and modification time).
type ProbeKey = (String, PathBuf, Vec<String>, Option<(u64, std::time::SystemTime)>);

fn probe_cache() -> &'static Mutex<HashMap<ProbeKey, Option<CliFeatures>>> {
    static C: OnceLock<Mutex<HashMap<ProbeKey, Option<CliFeatures>>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn probe_key(program: &Path, pre: &[String], runner: &dyn ProbeRunner) -> ProbeKey {
    (runner.host_key(), program.to_path_buf(), pre.to_vec(), runner.stamp(program))
}

/// The probe result for this exact `claude` binary (path, size, modification time), if one
/// ran in this process. Never blocks on a process (the gate dialog can call it).
pub fn probe_result(program: &Path, pre: &[String]) -> Option<Option<CliFeatures>> {
    probe_result_on(program, pre, &crate::registry::StdRunner)
}

/// [`probe_result`] for a `claude` on `runner`'s host (its cached identity of the binary:
/// never a request).
pub fn probe_result_on(program: &Path, pre: &[String], runner: &dyn ProbeRunner) -> Option<Option<CliFeatures>> {
    lock(probe_cache()).get(&probe_key(program, pre, runner)).cloned()
}

/// [`probe_features`] through the process-wide cache (keyed by the binary's path, size and
/// modification time). Blocking: never on the UI thread.
pub fn probe_cached(program: &Path, pre: &[String], runner: &dyn ProbeRunner) -> Option<CliFeatures> {
    let key = probe_key(program, pre, runner);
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
    let gate = cfg.gate.clone();
    let (spawner, runner) = (cfg.spawner.clone(), cfg.runner.clone());
    let mcp = cfg.mcp.clone();
    let settings = cfg.settings.clone();
    let instructions = cfg.instructions.clone();
    let pre: Vec<String> = template.args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    let bridge = if probe { ClaudeBridge::awaiting_features(cfg) } else { ClaudeBridge::new(cfg) };
    let (tx, rx) = crossbeam_channel::bounded::<Vec<u8>>(TO_CLIENT_CAP);
    let (spawn_tx, spawn_rx) = crossbeam_channel::unbounded::<(ChildId, LaunchSpec)>();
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
        program: probe.then(|| (program.clone(), pre.clone())),
        probe: Mutex::new(probe.then_some((program, pre))),
        gate,
        spawner,
        runner,
        spawn_tx: Mutex::new(Some(spawn_tx)),
        mcp,
        settings,
        instructions,
        private_files: Mutex::new(Vec::new()),
    });
    // Every `claude` is started on this thread: it lives until the client closed and every
    // child is gone (on Linux a child dies with the thread that spawned it), blocks on its
    // queue when idle (no wakeups), and the gate's scan here holds no lock.
    let me = inner.clone();
    std::thread::Builder::new().name("claude-spawn".into()).spawn(move || {
        while let Ok((child, spec)) = spawn_rx.recv() {
            me.spawn_one(child, spec);
        }
        // every child is gone: their launch files go too
        for name in std::mem::take(&mut *lock(&me.private_files)) {
            me.spawner.remove_private(&name);
        }
    })?;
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
