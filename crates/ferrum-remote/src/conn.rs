//! The connection to one `ferrum-server`: child process, link threads, handshake, request
//! deadlines, disconnect reporting. [`Connection::over_stream`] makes the same connection
//! over a stream the caller already holds (a collaboration guest's secure stream to the
//! host): no child process, and it cannot be reconnected.

use crate::Waker;
use ferrum_remote_proto::frame::{CONTROL, DEFAULT_WINDOW, SERVER_CHAN_BIT};
use ferrum_remote_proto::msg::{self, Msg, code};
use ferrum_remote_proto::version::{MIN_COMPATIBLE, PROTOCOL_VERSION};
use ferrum_remote_proto::{Handler, Link, LinkOptions};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::OsString;
use std::io::BufRead;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How to start the server. `direct` runs a Linux binary as a child process (tests, and
/// a Linux client); `wsl` goes through `wsl.exe` on Windows.
#[derive(Clone, Debug)]
pub struct SpawnSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
    pub cwd: Option<PathBuf>,
    /// Windows: pass `args` verbatim with `raw_arg` (already quoted by
    /// `ferrum_platform::quote::msvcrt_arg`) instead of letting std quote them.
    pub raw_windows_args: bool,
}

/// The `wsl.exe` arguments that start the server (pure; tested everywhere).
pub fn wsl_args(distro: &str, server_linux_path: &str) -> Vec<String> {
    vec!["-d".into(), distro.into(), "--cd".into(), "~".into(), "-e".into(), server_linux_path.into(), "--stdio".into()]
}

/// `%SystemRoot%\System32\wsl.exe` (never a `wsl.exe` found through `PATH` or the current
/// directory: the program-resolution rule for system tools).
pub fn wsl_exe() -> PathBuf {
    let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32").join("wsl.exe")
}

impl SpawnSpec {
    pub fn direct(server: impl Into<PathBuf>) -> SpawnSpec {
        SpawnSpec { program: server.into(), args: vec!["--stdio".into()], env: Vec::new(), cwd: None, raw_windows_args: false }
    }

    /// `wsl.exe -d <distro> --cd ~ -e <server> --stdio`, every argument quoted with the
    /// Windows quoting helper (no shell anywhere: `-e` executes the program directly).
    pub fn wsl(distro: &str, server_linux_path: &str) -> SpawnSpec {
        let args = wsl_args(distro, server_linux_path).iter().map(|a| OsString::from(ferrum_platform::quote::msvcrt_arg(a))).collect();
        SpawnSpec { program: wsl_exe(), args, env: Vec::new(), cwd: None, raw_windows_args: true }
    }

    pub fn with_env(mut self, k: impl Into<OsString>, v: impl Into<OsString>) -> SpawnSpec {
        self.env.push((k.into(), v.into()));
        self
    }

    pub(crate) fn command(&self) -> Command {
        let mut c = Command::new(&self.program);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            if self.raw_windows_args {
                for a in &self.args {
                    c.raw_arg(a);
                }
            } else {
                c.args(&self.args);
            }
        }
        #[cfg(not(windows))]
        c.args(&self.args);
        for (k, v) in &self.env {
            c.env(k, v);
        }
        if let Some(d) = &self.cwd {
            c.current_dir(d);
        }
        c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        ferrum_platform::process::harden(&mut c);
        c
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ServerInfo {
    pub proto: u16,
    pub min_compat: u16,
    pub build_id: String,
    pub version: String,
    pub caps: Vec<String>,
    pub pid: u32,
    pub arch: String,
    pub os: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ConnState {
    Connecting,
    Connected(ServerInfo),
    Disconnected(String),
}

#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)] // few, short-lived
pub enum ConnEvent {
    /// Handshake done.
    Connected(ServerInfo),
    /// The server is gone (or refused). Reported once per connection; nothing reconnects
    /// by itself: see [`Connection::reconnect`].
    Disconnected { reason: String },
    /// Answer to a control request made with [`Connection::request`].
    Reply { id: u64, msg: Msg },
}

/// A channel's receiving side as the connection sees it.
pub(crate) trait Sink: Send + Sync {
    fn deliver(&self, link: &Link, chan: u32, m: Msg, size: u32);
    fn disconnect(&self, reason: &str);
}

enum Pend {
    Event,
    Oneshot(crossbeam_channel::Sender<Msg>),
}

struct Deadlines {
    /// (deadline, request id) -> channel.
    by_time: BTreeMap<(Instant, u64), u32>,
    by_id: HashMap<u64, Instant>,
    running: bool,
    stop: bool,
}

pub(crate) struct Conn {
    /// `None` for a connection over a caller's stream ([`Connection::over_stream`]).
    spec: Option<SpawnSpec>,
    label: String,
    waker: Waker,
    link: Mutex<Option<Link>>,
    child: Mutex<Option<Child>>,
    tree: Mutex<Option<ferrum_platform::process::ProcessTree>>,
    pub(crate) generation: AtomicU64,
    pub(crate) sinks: Mutex<HashMap<u32, Arc<dyn Sink>>>,
    /// Where the Vault relay's accepted connections go (protocol 17); `None`: every relay
    /// channel the server opens is closed at once.
    pub(crate) relay_accept: Mutex<Option<crate::vault_relay::Acceptor>>,
    /// Relay channels closed at once because too many streams were waiting.
    pub(crate) relay_overflow: std::sync::atomic::AtomicU64,
    /// Where the connections of each Vault terminal go (protocol 24), by the terminal's
    /// channel: in place before the terminal opens, gone with its channel, with its address
    /// ([`crate::vault_relay::VaultTermCloser`]) and with the connection. A relay channel that
    /// names any other terminal is closed at once.
    pub(crate) term_accept: Mutex<HashMap<u32, crate::vault_relay::TermAcceptor>>,
    next_chan: AtomicU32,
    next_id: AtomicU64,
    state: Mutex<ConnState>,
    events: Mutex<VecDeque<ConnEvent>>,
    pending: Mutex<HashMap<u64, Pend>>,
    deadlines: Arc<DeadlineState>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    pub(crate) timeout: Mutex<Duration>,
    spawned_at: Mutex<Instant>,
    ready_after: Mutex<Option<Duration>>,
}

/// Cheap to clone handle to one server connection.
#[derive(Clone)]
pub struct Connection {
    pub(crate) inner: Arc<Conn>,
}

struct ConnHandler {
    conn: Weak<Conn>,
    generation: u64,
}

impl Handler for ConnHandler {
    fn message(&self, link: &Link, chan: u32, m: Msg, size: u32) {
        let Some(c) = self.conn.upgrade() else { return };
        if c.generation.load(Ordering::SeqCst) != self.generation {
            return;
        }
        if chan == CONTROL {
            link.consumed(chan, size);
            c.control(m);
            return;
        }
        let sink = lock(&c.sinks).get(&chan).cloned();
        match sink {
            Some(s) => s.deliver(link, chan, m, size),
            // the channel kinds the server opens (protocols 17 and 24), on its own id space
            None if chan & SERVER_CHAN_BIT != 0 && matches!(m, Msg::OpenVaultRelay(_)) => c.open_vault_relay(link, chan, size),
            None if chan & SERVER_CHAN_BIT != 0
                && let Msg::OpenVaultTermRelay(o) = &m =>
            {
                c.open_term_relay(link, chan, o, size)
            }
            None => link.consumed(chan, size),
        }
    }

    fn closed(&self, reason: &str) {
        let Some(c) = self.conn.upgrade() else { return };
        if c.generation.load(Ordering::SeqCst) != self.generation {
            return;
        }
        c.disconnected(reason);
    }
}

impl Conn {
    fn control(&self, m: Msg) {
        match m {
            Msg::Welcome(w) => {
                let info = ServerInfo {
                    proto: w.proto,
                    min_compat: w.min_compat,
                    build_id: w.build_id,
                    version: w.version,
                    caps: w.caps,
                    pid: w.pid,
                    arch: w.arch,
                    os: w.os,
                };
                if let Err(e) = ferrum_remote_proto::version::check((PROTOCOL_VERSION, MIN_COMPATIBLE), (info.proto, info.min_compat)) {
                    let reason = format!("incompatible server {} ({}): {e}", info.version, info.build_id);
                    if let Some(l) = lock(&self.link).clone() {
                        l.close(&reason);
                    }
                    return;
                }
                *lock(&self.ready_after) = Some(lock(&self.spawned_at).elapsed());
                *lock(&self.state) = ConnState::Connected(info.clone());
                lock(&self.events).push_back(ConnEvent::Connected(info));
                (self.waker)();
            }
            other => {
                let id = match &other {
                    Msg::Pong(p) => Some(p.id),
                    Msg::EnvInfo(e) => Some(e.id),
                    Msg::PathInfo(p) => Some(p.id),
                    Msg::SettingsLayer(s) => Some(s.id),
                    Msg::Done(d) => Some(d.id),
                    Msg::PathProbed(a) => Some(a.id),
                    Msg::ScratchMade(a) => Some(a.id),
                    Msg::AgentFound(a) => Some(a.id),
                    Msg::VaultRelayListening(a) => Some(a.id),
                    Msg::Error(e) => Some(e.id),
                    _ => None,
                };
                let Some(id) = id else { return };
                self.clear_deadline(id);
                match lock(&self.pending).remove(&id) {
                    Some(Pend::Oneshot(tx)) => {
                        let _ = tx.send(other);
                    }
                    Some(Pend::Event) => {
                        lock(&self.events).push_back(ConnEvent::Reply { id, msg: other });
                        (self.waker)();
                    }
                    None => {}
                }
            }
        }
    }

    fn disconnected(&self, reason: &str) {
        let mut reason = reason.to_string();
        // A dead child explains more than "end of stream".
        if let Some(ch) = lock(&self.child).as_mut() {
            let t = Instant::now();
            loop {
                match ch.try_wait() {
                    Ok(Some(st)) => {
                        reason = format!("{reason}; server exited ({st})");
                        break;
                    }
                    Ok(None) if t.elapsed() < Duration::from_millis(300) => std::thread::sleep(Duration::from_millis(10)),
                    _ => break,
                }
            }
        }
        let tail: Vec<String> = lock(&self.stderr_tail).iter().rev().take(3).rev().cloned().collect();
        if !tail.is_empty() {
            reason = format!("{reason}; last server output: {}", tail.join(" | "));
        }
        {
            let mut st = lock(&self.state);
            if matches!(*st, ConnState::Disconnected(_)) {
                return;
            }
            *st = ConnState::Disconnected(reason.clone());
        }
        let sinks: Vec<Arc<dyn Sink>> = lock(&self.sinks).drain().map(|(_, s)| s).collect();
        for s in sinks {
            s.disconnect(&reason);
        }
        lock(&self.term_accept).clear();
        for (id, p) in lock(&self.pending).drain() {
            let e = Msg::Error(msg::Error { id, code: code::DISCONNECTED, message: reason.clone() });
            match p {
                Pend::Oneshot(tx) => {
                    let _ = tx.send(e);
                }
                Pend::Event => lock(&self.events).push_back(ConnEvent::Reply { id, msg: e }),
            }
        }
        lock(&self.events).push_back(ConnEvent::Disconnected { reason });
        (self.waker)();
    }

    fn clear_deadline(&self, id: u64) {
        let mut d = lock(&self.deadlines.m);
        if let Some(t) = d.by_id.remove(&id) {
            d.by_time.remove(&(t, id));
        }
    }
}

struct DeadlineState {
    m: Mutex<Deadlines>,
    cv: Condvar,
}

/// Fires request deadlines. Holds no strong reference to the connection while waiting, and
/// with no request pending it waits without a timeout (no idle wakeups).
fn deadline_thread(ds: Arc<DeadlineState>, conn: Weak<Conn>) {
    let mut d = lock(&ds.m);
    loop {
        if d.stop {
            return;
        }
        let now = Instant::now();
        let due: Vec<((Instant, u64), u32)> = d.by_time.range(..=(now, u64::MAX)).map(|(k, v)| (*k, *v)).collect();
        if !due.is_empty() {
            for (k, _) in &due {
                d.by_time.remove(k);
                d.by_id.remove(&k.1);
            }
            drop(d);
            match conn.upgrade() {
                Some(c) => {
                    for ((_, id), chan) in due {
                        c.expire(id, chan);
                    }
                }
                None => return,
            }
            d = lock(&ds.m);
            continue;
        }
        d = match d.by_time.keys().next().map(|k| k.0) {
            Some(t) => ds.cv.wait_timeout(d, t.saturating_duration_since(now)).map(|r| r.0).unwrap_or_else(|e| e.into_inner().0),
            None => ds.cv.wait(d).unwrap_or_else(|e| e.into_inner()),
        };
    }
}

impl Conn {
    fn expire(&self, id: u64, chan: u32) {
        let err = Msg::Error(msg::Error { id, code: code::TIMEOUT, message: "the server did not answer in time".into() });
        if let Some(l) = lock(&self.link).clone() {
            l.send(chan, &Msg::Cancel(msg::Cancel { id }));
        }
        if chan == CONTROL {
            self.control(err);
        } else if let Some(s) = lock(&self.sinks).get(&chan).cloned()
            && let Some(l) = lock(&self.link).clone()
        {
            // Synthetic: size 0, nothing to give back.
            s.deliver(&l, chan, err, 0);
        }
    }
}

impl Connection {
    /// Start the server and the handshake. Returns at once (spawning a process is quick;
    /// the handshake completes in the background: [`ConnEvent::Connected`]).
    pub fn spawn(spec: SpawnSpec, waker: Waker) -> anyhow::Result<Connection> {
        let label = spec.program.display().to_string();
        let c = Self::new(Some(spec), label, waker);
        c.start()?;
        Ok(c)
    }

    /// A connection over a stream the caller already has (a collaboration guest's secure
    /// stream). The handshake runs as for a spawned server (`Hello`,
    /// then [`ConnEvent::Connected`] on `Welcome`); the peer's preamble must come first.
    /// There is no child process: [`Connection::reconnect`] returns an error, `kill` and
    /// `shutdown` only close the link. The stream ends when the link's writer thread ends
    /// (the connection dropped or the link closed): a `writer` that shuts its socket down
    /// on drop ends both directions. `label` names the peer in logs and errors.
    pub fn over_stream<R, W>(reader: R, writer: W, waker: Waker, label: &str) -> anyhow::Result<Connection>
    where
        R: std::io::Read + Send + 'static,
        W: std::io::Write + Send + 'static,
    {
        let c = Self::new(None, label.to_string(), waker);
        *lock(&c.inner.spawned_at) = Instant::now();
        let generation = c.inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
        c.start_link(reader, writer, generation, LinkOptions::default())?;
        Ok(c)
    }

    /// What the connection is to: the server program, or the `label` of
    /// [`Connection::over_stream`].
    pub fn label(&self) -> &str {
        &self.inner.label
    }

    fn new(spec: Option<SpawnSpec>, label: String, waker: Waker) -> Connection {
        let inner = Arc::new(Conn {
            spec,
            label,
            waker,
            link: Mutex::new(None),
            child: Mutex::new(None),
            tree: Mutex::new(None),
            generation: AtomicU64::new(0),
            sinks: Mutex::new(HashMap::new()),
            relay_accept: Mutex::new(None),
            relay_overflow: std::sync::atomic::AtomicU64::new(0),
            term_accept: Mutex::new(HashMap::new()),
            next_chan: AtomicU32::new(1),
            next_id: AtomicU64::new(1),
            state: Mutex::new(ConnState::Connecting),
            events: Mutex::new(VecDeque::new()),
            pending: Mutex::new(HashMap::new()),
            deadlines: Arc::new(DeadlineState {
                m: Mutex::new(Deadlines { by_time: BTreeMap::new(), by_id: HashMap::new(), running: false, stop: false }),
                cv: Condvar::new(),
            }),
            stderr_tail: Arc::new(Mutex::new(VecDeque::new())),
            timeout: Mutex::new(Duration::from_secs(30)),
            spawned_at: Mutex::new(Instant::now()),
            ready_after: Mutex::new(None),
        });
        Connection { inner }
    }

    fn start(&self) -> anyhow::Result<()> {
        let c = &self.inner;
        let Some(spec) = c.spec.as_ref() else {
            anyhow::bail!("the connection to {} cannot be reconnected (it has no server process); connect again", c.label);
        };
        let generation = c.generation.fetch_add(1, Ordering::SeqCst) + 1;
        *lock(&c.spawned_at) = Instant::now();
        *lock(&c.ready_after) = None;
        let mut cmd = spec.command();
        let (mut child, _tree) = ferrum_platform::process::spawn_contained(&mut cmd)
            .map_err(|e| anyhow::anyhow!("cannot start {}: {e}", spec.program.display()))?;
        let stdin = child.stdin.take().ok_or_else(|| anyhow::anyhow!("no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow::anyhow!("no stdout"))?;
        if let Some(err) = child.stderr.take() {
            let tail = c.stderr_tail.clone();
            let _ = std::thread::Builder::new().name("ferrum-remote-stderr".into()).spawn(move || {
                let r = std::io::BufReader::new(err);
                for line in r.split(b'\n').map_while(Result::ok) {
                    let l = String::from_utf8_lossy(&line).trim_end().to_string();
                    if l.is_empty() {
                        continue;
                    }
                    log::info!("server: {l}");
                    let mut t = lock(&tail);
                    if t.len() >= 50 {
                        t.pop_front();
                    }
                    t.push_back(l);
                }
            });
        }
        // Keep the Job Object (Windows) as long as the child: closing it kills wsl.exe's
        // tree, so the server sees EOF even if this process dies.
        *lock(&c.tree) = Some(_tree);
        *lock(&c.child) = Some(child);
        // A `wsl.exe` warning or a login banner may precede the server's preamble.
        self.start_link(stdout, stdin, generation, LinkOptions { preamble_scan: 64 * 1024, ..Default::default() })
    }

    /// Start the link threads on `reader` / `writer`, send `Hello`, make sure the deadline
    /// thread runs.
    fn start_link<R, W>(&self, reader: R, writer: W, generation: u64, opts: LinkOptions) -> anyhow::Result<()>
    where
        R: std::io::Read + Send + 'static,
        W: std::io::Write + Send + 'static,
    {
        let c = &self.inner;
        lock(&c.stderr_tail).clear();
        *lock(&c.state) = ConnState::Connecting;
        let handler = Arc::new(ConnHandler { conn: Arc::downgrade(c), generation });
        let link = Link::start(reader, writer, handler, opts)?;
        *lock(&c.link) = Some(link.clone());
        link.send(
            CONTROL,
            &Msg::Hello(msg::Hello {
                proto: PROTOCOL_VERSION,
                min_compat: MIN_COMPATIBLE,
                build_id: format!("client-{}", env!("CARGO_PKG_VERSION")),
                version: env!("CARGO_PKG_VERSION").into(),
                caps: Vec::new(),
            }),
        );
        let mut d = lock(&c.deadlines.m);
        if !d.running {
            d.running = true;
            let (w, ds) = (Arc::downgrade(c), c.deadlines.clone());
            let _ = std::thread::Builder::new().name("ferrum-remote-deadlines".into()).spawn(move || deadline_thread(ds, w));
        }
        Ok(())
    }

    /// Start a fresh server process after a disconnect. Proxies made on the old process
    /// are dead (their events said so); create new ones. Nothing is replayed implicitly.
    /// A connection made with [`Connection::over_stream`] cannot be reconnected: this returns
    /// an error and leaves it as it is.
    pub fn reconnect(&self) -> anyhow::Result<()> {
        if self.inner.spec.is_none() {
            return self.start();
        }
        self.kill();
        lock(&self.inner.sinks).clear();
        lock(&self.inner.term_accept).clear();
        self.start()
    }

    pub fn state(&self) -> ConnState {
        lock(&self.inner.state).clone()
    }

    pub fn is_connected(&self) -> bool {
        matches!(self.state(), ConnState::Connected(_))
    }

    /// Spawn-to-`Welcome` time of the current process.
    pub fn ready_after(&self) -> Option<Duration> {
        *lock(&self.inner.ready_after)
    }

    pub fn poll(&self) -> Vec<ConnEvent> {
        lock(&self.inner.events).drain(..).collect()
    }

    /// Default deadline of every request made through this connection and its proxies.
    pub fn set_request_timeout(&self, d: Duration) {
        *lock(&self.inner.timeout) = d;
    }

    pub fn request_timeout(&self) -> Duration {
        *lock(&self.inner.timeout)
    }

    pub(crate) fn link(&self) -> Option<Link> {
        lock(&self.inner.link).clone()
    }

    pub fn next_id(&self) -> u64 {
        self.inner.next_id.fetch_add(1, Ordering::SeqCst)
    }

    pub(crate) fn register(&self, sink: Arc<dyn Sink>, window: Option<u32>) -> (u32, Option<Link>) {
        let chan = self.inner.next_chan.fetch_add(1, Ordering::SeqCst);
        let link = self.link();
        // the server's id space (protocol 17): never reached in practice (2^31 channels), and
        // never used
        if chan & SERVER_CHAN_BIT != 0 {
            sink.disconnect("no channel id left on this connection; reconnect");
            return (chan, None);
        }
        if let ConnState::Disconnected(r) = self.state() {
            sink.disconnect(&r);
            return (chan, None);
        }
        lock(&self.inner.sinks).insert(chan, sink);
        // `disconnected` (the link's reader thread) sets the state before it drains the
        // sinks: a sink inserted after that drain is found here and told once.
        if let ConnState::Disconnected(r) = self.state() {
            if let Some(s) = lock(&self.inner.sinks).remove(&chan) {
                s.disconnect(&r);
            }
            return (chan, None);
        }
        if let (Some(l), Some(w)) = (&link, window)
            && w > DEFAULT_WINDOW
        {
            l.set_recv_window(chan, w);
        }
        (chan, link)
    }

    pub(crate) fn unregister(&self, chan: u32) {
        lock(&self.inner.sinks).remove(&chan);
        lock(&self.inner.term_accept).remove(&chan);
        self.clear_chan_deadlines(chan);
        if let Some(l) = self.link() {
            l.forget(chan);
        }
    }

    fn clear_chan_deadlines(&self, chan: u32) {
        let mut d = lock(&self.inner.deadlines.m);
        let ids: Vec<(Instant, u64)> = d.by_time.iter().filter(|(_, c)| **c == chan).map(|(k, _)| *k).collect();
        for k in ids {
            d.by_time.remove(&k);
            d.by_id.remove(&k.1);
        }
    }

    pub(crate) fn add_deadline(&self, id: u64, chan: u32, timeout: Duration) {
        let t = Instant::now() + timeout;
        let mut d = lock(&self.inner.deadlines.m);
        if let Some(old) = d.by_id.remove(&id) {
            d.by_time.remove(&(old, id));
        }
        d.by_time.insert((t, id), chan);
        d.by_id.insert(id, t);
        drop(d);
        self.inner.deadlines.cv.notify_all();
    }

    pub(crate) fn clear_deadline(&self, id: u64) {
        self.inner.clear_deadline(id);
    }

    /// Send a control request (`Ping`, `EnvQuery`, `PathQuery`, `SettingsQuery`, `MkTemp`,
    /// `RemoveTemp`; its `id` must come from [`Connection::next_id`]). The answer arrives as
    /// [`ConnEvent::Reply`] (an `Error` with `code::TIMEOUT` after the deadline).
    pub fn request(&self, id: u64, m: Msg) -> u64 {
        lock(&self.inner.pending).insert(id, Pend::Event);
        self.send_control(id, m);
        id
    }

    fn send_control(&self, id: u64, m: Msg) {
        let t = self.request_timeout();
        self.add_deadline(id, CONTROL, t);
        match self.link() {
            Some(l) if l.send(CONTROL, &m) => {}
            _ => self.inner.control(Msg::Error(msg::Error { id, code: code::DISCONNECTED, message: "not connected".into() })),
        }
    }

    /// Blocking control request for tools, tests and the bootstrap. Never call it on the UI
    /// thread.
    pub fn call_blocking(&self, id: u64, m: Msg, timeout: Duration) -> Msg {
        let (tx, rx) = crossbeam_channel::bounded(1);
        lock(&self.inner.pending).insert(id, Pend::Oneshot(tx));
        self.send_control(id, m);
        rx.recv_timeout(timeout)
            .unwrap_or_else(|_| Msg::Error(msg::Error { id, code: code::TIMEOUT, message: "no answer".into() }))
    }

    /// Round trip on the control channel (blocking; measurements and tools).
    pub fn ping_blocking(&self, payload: usize, timeout: Duration) -> Option<Duration> {
        let id = self.next_id();
        let t = Instant::now();
        match self.call_blocking(id, Msg::Ping(msg::Ping { id, payload: ferrum_remote_proto::wire::Bytes(vec![0x5a; payload]) }), timeout) {
            Msg::Pong(_) => Some(t.elapsed()),
            _ => None,
        }
    }

    /// Ask the server to stop, close its stdin and let it exit (it kills its children).
    /// Non-blocking; a background thread kills the process if it lingers.
    pub fn shutdown(&self) {
        let link = self.link();
        if let Some(l) = &link {
            l.send(CONTROL, &Msg::Shutdown(msg::Shutdown {}));
        }
        // The child stays in the connection (so `wait_exit` sees it); a weak handle lets the
        // connection go away meanwhile.
        let conn = Arc::downgrade(&self.inner);
        let _ = std::thread::Builder::new().name("ferrum-remote-shutdown".into()).spawn(move || {
            if let Some(l) = link {
                l.flush_and_close(Duration::from_millis(300), "client shut down");
            }
            let t = Instant::now();
            while t.elapsed() < Duration::from_secs(8) {
                let Some(c) = conn.upgrade() else { return };
                let exited = match lock(&c.child).as_mut() {
                    Some(ch) => matches!(ch.try_wait(), Ok(Some(_))),
                    None => true,
                };
                if exited {
                    return;
                }
                drop(c);
                std::thread::sleep(Duration::from_millis(20));
            }
            if let Some(c) = conn.upgrade()
                && let Some(ch) = lock(&c.child).as_mut()
            {
                let _ = ch.kill();
                let _ = ch.wait();
            }
        });
    }

    /// Wait (blocking; tests and app exit) until the server process has exited.
    pub fn wait_exit(&self, timeout: Duration) -> bool {
        let t = Instant::now();
        loop {
            let done = match lock(&self.inner.child).as_mut() {
                Some(ch) => matches!(ch.try_wait(), Ok(Some(_))),
                None => true,
            };
            if done {
                return true;
            }
            if t.elapsed() > timeout {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Kill the server process (tests: simulate a crash).
    pub fn kill(&self) {
        if let Some(t) = lock(&self.inner.tree).take() {
            t.kill();
        }
        if let Some(ch) = lock(&self.inner.child).as_mut() {
            let _ = ch.kill();
            let _ = ch.wait();
        }
    }

    /// The child process id (of `wsl.exe` on Windows, of the server when spawned directly).
    pub fn child_pid(&self) -> Option<u32> {
        lock(&self.inner.child).as_ref().map(|c| c.id())
    }

    /// Link byte counters (sent, received).
    pub fn traffic(&self) -> (u64, u64) {
        self.link().map_or((0, 0), |l| (l.bytes_sent(), l.bytes_received()))
    }

    /// One `PathProbe` round trip (protocol 14): blocking, so never on the UI thread.
    /// `None`: the server does not answer it (no `path-probe`, an error, a timeout).
    pub fn path_probe_blocking(&self, paths: Vec<ferrum_remote_proto::RemotePath>, read: Vec<ferrum_remote_proto::RemotePath>, contains: &str, list: Vec<ferrum_remote_proto::RemotePath>, timeout: Duration) -> Option<msg::PathProbed> {
        if !self.server_has(ferrum_remote_proto::version::CAP_PATH_PROBE) {
            return None;
        }
        let id = self.next_id();
        match self.call_blocking(id, Msg::PathProbe(msg::PathProbe { id, paths, read, contains: contains.to_string(), list }), timeout) {
            Msg::PathProbed(a) if a.id == id => Some(a),
            _ => None,
        }
    }

    /// Whether the connected server lists capability `cap` in its `Welcome`
    /// (`ferrum_remote_proto::version::CAP_*`); `false` before the handshake completed.
    pub fn server_has(&self, cap: &str) -> bool {
        matches!(self.state(), ConnState::Connected(info) if info.caps.iter().any(|c| c == cap))
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        lock(&self.deadlines.m).stop = true;
        self.deadlines.cv.notify_all();
        if let Some(l) = lock(&self.link).take() {
            l.send(CONTROL, &Msg::Shutdown(msg::Shutdown {}));
            l.close("client dropped");
        }
        if let Some(mut ch) = lock(&self.child).take() {
            // Do not block the dropping thread: reap in the background.
            let _ = std::thread::Builder::new().name("ferrum-remote-reap".into()).spawn(move || {
                let t = Instant::now();
                while t.elapsed() < Duration::from_secs(8) {
                    if let Ok(Some(_)) = ch.try_wait() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                let _ = ch.kill();
                let _ = ch.wait();
            });
        }
    }
}

/// Every open message of a proxy goes through here: the receive queue of one channel.
pub(crate) struct ChanQueue {
    q: Mutex<QState>,
    waker: Waker,
}

#[derive(Default)]
struct QState {
    msgs: VecDeque<(Msg, u32)>,
    dead: Option<String>,
}

impl Sink for ChanQueue {
    fn deliver(&self, _link: &Link, _chan: u32, m: Msg, size: u32) {
        let mut q = lock(&self.q);
        // The server gave up on this channel (open failed, service panicked): the proxy is
        // dead from now on, whatever the connection does.
        match &m {
            Msg::ChannelError(e) => q.dead = Some(e.message.clone()),
            Msg::Closed(c) if q.dead.is_none() => q.dead = Some(format!("closed by the server: {}", c.reason)),
            _ => {}
        }
        q.msgs.push_back((m, size));
        drop(q);
        (self.waker)();
    }
    fn disconnect(&self, reason: &str) {
        lock(&self.q).dead = Some(reason.to_string());
        (self.waker)();
    }
}

/// One open channel of a proxy. Dropping it closes the channel on the server.
pub(crate) struct Chan {
    pub conn: Connection,
    pub id: u32,
    link: Option<Link>,
    q: Arc<ChanQueue>,
    closed: AtomicBool,
    /// Messages this proxy sent on the channel after the open message.
    sent: AtomicU64,
}

impl Chan {
    pub fn open(conn: &Connection, open: Msg, waker: Waker, window: Option<u32>) -> Chan {
        let q = Arc::new(ChanQueue { q: Mutex::new(QState::default()), waker });
        Self::open_with(conn, open, q.clone(), q, window)
    }

    /// [`Chan::open`] of a Vault terminal: `accept` takes its connections, in place before the
    /// server knows of the terminal.
    pub fn open_vault_terminal(conn: &Connection, open: Msg, waker: Waker, accept: crate::vault_relay::TermAcceptor) -> Chan {
        let q = Self::new_queue(waker);
        let (id, link) = conn.register(q.clone(), None);
        if let Some(l) = &link {
            lock(&conn.inner.term_accept).insert(id, accept);
            l.send(id, &open);
            // `disconnected` clears the map after it set the state: one of the two sees this one
            if matches!(conn.state(), ConnState::Disconnected(_)) {
                lock(&conn.inner.term_accept).remove(&id);
            }
        }
        Chan { conn: conn.clone(), id, link, q, closed: AtomicBool::new(false), sent: AtomicU64::new(0) }
    }

    pub fn open_with(conn: &Connection, open: Msg, q: Arc<ChanQueue>, sink: Arc<dyn Sink>, window: Option<u32>) -> Chan {
        let (id, link) = conn.register(sink, window);
        if let Some(l) = &link {
            l.send(id, &open);
        }
        Chan { conn: conn.clone(), id, link, q, closed: AtomicBool::new(false), sent: AtomicU64::new(0) }
    }

    /// A channel that was never opened (nothing is sent, nothing registered, nothing
    /// arrives): for a proxy that refuses to open on this server.
    pub fn detached(conn: &Connection, waker: Waker) -> Chan {
        let q = Arc::new(ChanQueue { q: Mutex::new(QState::default()), waker });
        Chan { conn: conn.clone(), id: u32::MAX, link: None, q, closed: AtomicBool::new(true), sent: AtomicU64::new(0) }
    }

    pub fn is_detached(&self) -> bool {
        self.id == u32::MAX && self.link.is_none()
    }

    pub fn new_queue(waker: Waker) -> Arc<ChanQueue> {
        Arc::new(ChanQueue { q: Mutex::new(QState::default()), waker })
    }

    pub fn send(&self, m: impl Into<Msg>) -> bool {
        match &self.link {
            Some(l) => {
                self.sent.fetch_add(1, Ordering::Relaxed);
                l.send(self.id, &m.into())
            }
            None => false,
        }
    }

    /// The link the channel is open on, for a thread that sends on it by itself (`self.id`).
    pub fn link(&self) -> Option<Link> {
        self.link.clone()
    }

    /// Messages sent on this channel after the open message.
    pub fn sent(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
    }

    /// Send a request and arm its deadline.
    pub fn request(&self, id: u64, m: impl Into<Msg>) -> bool {
        self.conn.add_deadline(id, self.id, self.conn.request_timeout());
        self.send(m)
    }

    pub fn done(&self, id: u64) {
        self.conn.clear_deadline(id);
    }

    pub fn queued(&self) -> usize {
        self.link.as_ref().map_or(0, |l| l.queued(self.id))
    }

    /// Take every received message (credit is returned for each).
    pub fn drain(&self) -> Vec<Msg> {
        let v: Vec<(Msg, u32)> = lock(&self.q.q).msgs.drain(..).collect();
        if let Some(l) = &self.link {
            for (_, size) in &v {
                if *size > 0 {
                    l.consumed(self.id, *size);
                }
            }
        }
        v.into_iter().map(|(m, _)| m).collect()
    }

    /// Why the channel is dead (connection lost), if it is.
    pub fn dead(&self) -> Option<String> {
        if self.link.is_none() {
            return Some(match self.conn.state() {
                ConnState::Disconnected(r) => r,
                _ => "not connected".into(),
            });
        }
        lock(&self.q.q).dead.clone()
    }

    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            self.send(msg::Close {});
            self.conn.unregister(self.id);
        }
    }
}

impl Drop for Chan {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    struct Silent;
    impl Handler for Silent {
        fn message(&self, link: &Link, chan: u32, _m: Msg, size: u32) {
            link.consumed(chan, size);
        }
        fn closed(&self, _reason: &str) {}
    }

    struct Count(std::sync::atomic::AtomicUsize);
    impl Sink for Count {
        fn deliver(&self, link: &Link, chan: u32, _m: Msg, size: u32) {
            link.consumed(chan, size);
        }
        fn disconnect(&self, _reason: &str) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn assert_send_sync<T: Send + Sync>() {}

    /// Whether channels can be opened from any thread (the
    /// collaboration gateway's relay workers): `Connection` and `Chan` are `Send + Sync`,
    /// ids come from an atomic counter, the sink map and the link are behind mutexes.
    #[test]
    fn channels_open_from_many_threads() {
        assert_send_sync::<Connection>();
        assert_send_sync::<Chan>();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (s, _) = l.accept().unwrap();
        let _server = Link::start(s.try_clone().unwrap(), s, Arc::new(Silent), LinkOptions::default()).unwrap();
        let conn = Connection::over_stream(c.try_clone().unwrap(), c, Arc::new(|| {}), "t").unwrap();
        let chans: Vec<Vec<Chan>> = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..8)
                .map(|_| {
                    let conn = conn.clone();
                    sc.spawn(move || (0..50).map(|_| Chan::open(&conn, Msg::Close(msg::Close {}), Arc::new(|| {}), None)).collect::<Vec<_>>())
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let mut ids: Vec<u32> = chans.iter().flatten().map(|c| c.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 400);
        assert_eq!(lock(&conn.inner.sinks).len(), 400);
    }

    /// A channel registered while the connection is going down is told so exactly once,
    /// whichever of the two threads gets there first.
    #[test]
    fn register_racing_a_disconnect_reports_it_once() {
        for _ in 0..200 {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
            let (s, _) = l.accept().unwrap();
            let conn = Connection::over_stream(c.try_clone().unwrap(), c, Arc::new(|| {}), "t").unwrap();
            let sinks: Vec<Arc<Count>> = (0..20).map(|_| Arc::new(Count(Default::default()))).collect();
            std::thread::scope(|sc| {
                let conn2 = conn.clone();
                sc.spawn(move || conn2.inner.disconnected("gone"));
                for k in &sinks {
                    conn.register(k.clone(), None);
                }
            });
            drop(s);
            for k in &sinks {
                assert_eq!(k.0.load(Ordering::SeqCst), 1, "a sink must hear of the disconnect exactly once");
            }
        }
    }
}
