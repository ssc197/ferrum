//! The gateway: what one admitted guest's link is served by.
//!
//! The host's process answers the same `ferrum-remote-proto` messages a `ferrum-server`
//! answers, for the channels a guest may open, and nothing else. It never touches the UI
//! thread and never uses the workbench's own service instances:
//!
//! * the control channel is answered on the link's reader thread (`Hello` -> `Welcome` with
//!   the capabilities of 4.2, `Ping`, `EnvQuery` with a fixed minimal answer, `PathQuery`
//!   answered from the [`Jail`]); everything else is `Error { UNSUPPORTED }`;
//! * `OpenTree`, `OpenWatcher`, `OpenFinder` and `OpenSearch` each get one worker thread
//!   with an inbox ([`local`]: the `LocalShare` services, rooted at the shared folder, every
//!   path through the jail both ways);
//! * the two collaboration channels (`OpenCollabSession`, `OpenCollabDocs`) are handed to
//!   the app: their messages queue as [`GatewayEvent`]s and the app's [`Waker`] runs;
//! * any other channel is refused with `ChannelError { UNSUPPORTED }` (git, language
//!   servers, terminals, agents, documents of the remote protocol, replace, file system).
//!
//! when the host's window is a remote (WSL, SSH, a container), [`GatewayConfig::relay`]
//! names the host window's folder and connection, and the four services are [`relay`]'s:
//! the same channels opened on that connection, the allow-listed messages relayed with the
//! paths rewritten; a guest's `PathQuery` is answered through the server on one
//! `collab-gw-ctl` thread.
//!
//! Threads block until there is work; nothing has a timer, so an idle guest costs no
//! wakeup. Every path a guest sends is checked by [`Jail::check`]; every refusal is "not
//! found", so a guest cannot probe the host's file system.

pub mod local;
pub mod relay;

use crate::Waker;
use crate::jail::{Jail, Resolve};
use crossbeam_channel::{Receiver, Sender, unbounded};
use ferrum_remote_proto::frame::CONTROL;
use ferrum_remote_proto::msg::{self, Msg, code};
use ferrum_remote_proto::{Handler, Link, LinkOptions, RemotePath};
use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// Channels a guest may have open at once.


pub const MAX_CHANNELS: usize = 16;
/// Most bytes a worker leaves queued on the link before keeping output in its outbox.
pub const HIGH_WATER: usize = 512 * 1024;
/// The host's receive window on a guest's documents channel: the bound of a guest's input
/// waiting for the UI thread (4 MiB, then nothing more is


/// taken from the link). A larger message (a `DocOps` is at most 8 MiB) still gets through
/// alone, so at most `DOCS_WINDOW + 32 MiB` (the link's message limit) is ever held.
pub const DOCS_WINDOW: u32 = 4 << 20;

/// What a guest's `Welcome` announces. `fs-subscriptions` is not among


/// them: the guest's finder forwards watcher events itself (`FinderApply`), so no service
/// of the gateway feeds another.
pub const CAPS: &[&str] = &["tree", "watcher", "finder", "search", ferrum_remote_proto::version::CAP_COLLAB];

/// Step 4 of the jail with the routine the agent policy uses for "inside the folder"
/// (`ferrum_platform::paths::canonicalize`: links followed, Windows' verbatim prefix
/// dropped).
pub struct PlatformResolve;

impl Resolve for PlatformResolve {
    fn canonicalize(&self, p: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
        ferrum_platform::paths::canonicalize(p)
    }
}

#[derive(Clone)]
pub struct GatewayConfig {
    pub jail: Arc<Jail>,
    pub resolve: Arc<dyn Resolve + Send + Sync>,
    /// The host's Ferrum version (`Welcome.version`).
    pub version: String,
    pub max_channels: usize,
    /// The host's window is a remote: the services relay to its connection.
    pub relay: Option<Arc<relay::RelayShare>>,
}

/// One of the two collaboration channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CollabChannel {
    Session,
    Docs,
}

#[derive(Debug)]
#[allow(clippy::large_enum_variant)] // one per message, short-lived
pub enum GatewayEvent {
    /// The guest opened a collaboration channel (the app may send on it from now on).
    Opened(CollabChannel),
    /// A message of the guest on a collaboration channel, and its size on the link. A
    /// documents-channel message stays counted against the channel's window until the app
    /// calls [`Gateway::consumed`] with that size (the guest's input is bounded by what the
    /// UI thread has integrated); a session-channel message is consumed at


    /// once (size 0).
    Message(CollabChannel, Msg, u32),
    /// The link ended (the guest left, closed or the connection broke). Reported once.
    Closed(String),
}

#[allow(clippy::large_enum_variant)] // transient, one per message
pub(crate) enum Ev {
    Msg(Msg, u32),
    Wake,
    Drained,
    Stop,
}

/// A guest's finders at most (each holds its own index of the folder).
pub const MAX_FINDERS: usize = 2;
/// A guest's watcher channels at most (each holds its own OS watcher).
pub const MAX_WATCHERS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Svc {
    Tree,
    Watcher,
    Finder,
    Search,
}

enum Kind {
    Worker(Sender<Ev>, Svc),
    Collab(CollabChannel),
}

pub(crate) struct Shared {
    pub(crate) cfg: GatewayConfig,
    app_waker: Waker,
    events: Mutex<VecDeque<GatewayEvent>>,
    chans: Mutex<HashMap<u32, Kind>>,
    collab: Mutex<HashMap<CollabChannel, u32>>,
    closed: AtomicBool,
    /// Documents-channel bytes received and not yet consumed by the app, and their peak.
    pending: AtomicU64,
    peak: AtomicU64,
    /// Relay mode: the control requests answered through the server (`PathQuery`), on the
    /// `collab-gw-ctl` thread. Bounded: a guest that floods it gets `BUSY`.
    ctl: Mutex<Option<crossbeam_channel::Sender<msg::PathQuery>>>,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn push(&self, e: GatewayEvent) {
        lock(&self.events).push_back(e);
        (self.app_waker)();
    }
}

/// What a worker hands its service.
pub(crate) struct Cx {
    pub link: Link,
    pub chan: u32,
    pub waker: Waker,
    pub sh: Arc<Shared>,
}

impl Cx {
    pub fn send(&self, m: impl Into<Msg>) -> bool {
        self.link.send(self.chan, &m.into())
    }
    pub fn error(&self, id: u64, c: u16, message: impl Into<String>) {
        self.send(msg::Error { id, code: c, message: message.into() });
    }
    pub fn room(&self) -> bool {
        self.link.queued(self.chan) < HIGH_WATER
    }
    pub fn jail(&self) -> &Jail {
        &self.sh.cfg.jail
    }
    /// The real path of a guest's virtual path (all four steps), or `None` (answered "not
    /// found").
    pub fn real(&self, v: &RemotePath) -> Option<std::path::PathBuf> {
        match self.sh.cfg.jail.check(v, &*self.sh.cfg.resolve) {
            Ok(p) => Some(p),
            Err(why) => {
                log::info!("collab gateway: refused a path ({why:?})");
                None
            }
        }
    }
}

/// Output waiting for room on the link.
#[derive(Default)]
pub(crate) struct Outbox {
    q: VecDeque<Msg>,
}

impl Outbox {
    pub fn push(&mut self, m: impl Into<Msg>) {
        self.q.push_back(m.into());
    }
    pub fn flush(&mut self, cx: &Cx) {
        while cx.room() {
            let Some(m) = self.q.pop_front() else { break };
            if !cx.link.send(cx.chan, &m) {
                self.q.clear();
                return;
            }
        }
    }
}

/// A hosted service on one channel.
pub(crate) trait Service: Send {
    fn on_msg(&mut self, cx: &Cx, m: Msg);
    fn on_wake(&mut self, cx: &Cx);
    fn shutdown(&mut self, _cx: &Cx) {}
    /// The service cannot go on (the relayed channel ended): the channel closes with this
    /// error.
    fn ended(&self) -> Option<(u16, String)> {
        None
    }
}

/// One admitted guest's link.
pub struct Gateway {
    link: Link,
    sh: Arc<Shared>,
}

impl Gateway {
    /// Start the link on the guest's secure stream. `app_waker` runs whenever a
    /// [`GatewayEvent`] is queued.
    pub fn start<R, W>(reader: R, writer: W, cfg: GatewayConfig, app_waker: Waker) -> std::io::Result<Gateway>
    where
        R: std::io::Read + Send + 'static,
        W: std::io::Write + Send + 'static,
    {
        let sh = Arc::new(Shared {
            cfg,
            app_waker,
            events: Mutex::new(VecDeque::new()),
            chans: Mutex::new(HashMap::new()),
            collab: Mutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
            pending: AtomicU64::new(0),
            peak: AtomicU64::new(0),
            ctl: Mutex::new(None),
        });
        let max = sh.cfg.max_channels;
        let link = Link::start(reader, writer, Arc::new(GwHandler(sh.clone())), LinkOptions { preamble_scan: 0, max_channels: max + 4 })?;
        if let Some(share) = sh.cfg.relay.clone() {
            let (tx, rx) = crossbeam_channel::bounded::<msg::PathQuery>(64);
            let (sh2, l2) = (sh.clone(), link.clone());
            std::thread::Builder::new().name("collab-gw-ctl".into()).spawn(move || {
                while let Ok(q) = rx.recv() {
                    let m = relay::path_info(&share, &sh2.cfg.jail, q);
                    if !l2.send(CONTROL, &m) {
                        break;
                    }
                }
            })?;
            *lock(&sh.ctl) = Some(tx);
        }
        Ok(Gateway { link, sh })
    }

    /// Everything that happened since the last call.
    pub fn poll(&self) -> Vec<GatewayEvent> {
        lock(&self.sh.events).drain(..).collect()
    }

    /// Send on a collaboration channel (false: the guest has not opened it, or the link is
    /// gone). Never blocks.
    pub fn send(&self, ch: CollabChannel, m: &Msg) -> bool {
        match self.chan_of(ch) {
            Some(id) => self.link.send(id, m),
            None => false,
        }
    }

    /// Like [`Gateway::send`], but waits while the channel's queue is full (worker threads
    /// only: the snapshot streamer). The channel map is not held while it waits (it


    /// was, and a guest that stopped reading froze every other call, the UI thread's too).
    pub fn send_blocking(&self, ch: CollabChannel, m: &Msg) -> bool {
        match self.chan_of(ch) {
            Some(id) => self.link.send_blocking(id, m),
            None => false,
        }
    }

    /// The link channel of a collaboration channel (the lock ends here).
    fn chan_of(&self, ch: CollabChannel) -> Option<u32> {
        lock(&self.sh.collab).get(&ch).copied()
    }

    /// The app integrated a documents-channel message of `size` bytes: its credit goes back
    /// to the guest.
    pub fn consumed(&self, ch: CollabChannel, size: u32) {
        if size == 0 {
            return;
        }
        // (Every size handed out was added: the subtraction cannot pass zero.)
        self.sh.pending.fetch_sub(size as u64, Ordering::SeqCst);
        if let Some(id) = self.chan_of(ch) {
            self.link.consumed(id, size);
        }
    }

    /// Documents-channel bytes received and not consumed yet (now, and the peak).
    pub fn pending_input(&self) -> (u64, u64) {
        (self.sh.pending.load(Ordering::SeqCst), self.sh.peak.load(Ordering::SeqCst))
    }

    /// Is the collaboration channel open?
    pub fn has(&self, ch: CollabChannel) -> bool {
        lock(&self.sh.collab).contains_key(&ch)
    }

    pub fn is_closed(&self) -> bool {
        self.link.is_closed()
    }

    /// Bytes (sent, received) on the link.
    pub fn traffic(&self) -> (u64, u64) {
        (self.link.bytes_sent(), self.link.bytes_received())
    }

    /// End the link (the guest's connection closes; workers stop).
    pub fn close(&self, reason: &str) {
        self.link.close(reason);
    }

    /// Send what is queued (up to `timeout`), then close.
    pub fn flush_and_close(&self, timeout: std::time::Duration, reason: &str) {
        self.link.flush_and_close(timeout, reason);
    }

    pub fn link(&self) -> &Link {
        &self.link
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.link.close("the host dropped the guest");
    }
}

struct GwHandler(Arc<Shared>);

impl Handler for GwHandler {
    fn message(&self, link: &Link, chan: u32, m: Msg, size: u32) {
        let sh = &self.0;
        if chan == CONTROL {
            link.consumed(chan, size);
            control(sh, link, m);
            return;
        }
        let mut chans = lock(&sh.chans);
        match chans.get(&chan) {
            Some(Kind::Worker(tx, _)) => {
                if tx.send(Ev::Msg(m, size)).is_err() {
                    link.consumed(chan, size);
                }
                return;
            }
            Some(Kind::Collab(c)) => {
                let c = *c;
                drop(chans);
                let deferred = c == CollabChannel::Docs && !matches!(m, Msg::Close(_));
                if !deferred {
                    link.consumed(chan, size);
                }
                if let Msg::Close(_) = m {
                    lock(&sh.chans).remove(&chan);
                    lock(&sh.collab).remove(&c);
                    link.send(chan, &msg::Closed { reason: "closed by client".into() }.into());
                    link.forget(chan);
                    return;
                }
                let size = if deferred {
                    let now = sh.pending.fetch_add(size as u64, Ordering::SeqCst) + size as u64;
                    sh.peak.fetch_max(now, Ordering::SeqCst);
                    size
                } else {
                    0
                };
                sh.push(GatewayEvent::Message(c, m, size));
                return;
            }
            None => {}
        }
        link.consumed(chan, size);
        let refuse = |code: u16, why: &str| {
            link.send(chan, &msg::ChannelError { code, message: why.to_string() }.into());
            link.send(chan, &msg::Closed { reason: "refused".into() }.into());
            link.forget(chan);
        };
        if matches!(m, Msg::Close(_)) {
            link.forget(chan);
            return;
        }
        if chans.len() >= sh.cfg.max_channels {
            drop(chans);
            return refuse(code::BUSY, "too many channels");
        }
        match m {
            Msg::OpenCollabSession(_) | Msg::OpenCollabDocs(_) => {
                let c = if matches!(m, Msg::OpenCollabSession(_)) { CollabChannel::Session } else { CollabChannel::Docs };
                let mut collab = lock(&sh.collab);
                if collab.contains_key(&c) {
                    drop(collab);
                    drop(chans);
                    return refuse(code::INVALID, "already open");
                }
                collab.insert(c, chan);
                chans.insert(chan, Kind::Collab(c));
                drop(collab);
                drop(chans);
                // What the guest may have in flight towards the UI thread.
                if c == CollabChannel::Docs {
                    link.set_recv_window(chan, DOCS_WINDOW);
                }
                link.send(chan, &msg::Opened { pid: 0, info: String::new() }.into());
                sh.push(GatewayEvent::Opened(c));
            }
            Msg::OpenTree(_) | Msg::OpenWatcher(_) | Msg::OpenFinder(_) | Msg::OpenSearch(_) => {
                // Per-guest service bounds: one search running (a
                // new one ends the old), at most MAX_FINDERS finders and MAX_WATCHERS
                // watchers (each has its own index or OS watcher).
                let svc = match m {
                    Msg::OpenTree(_) => Svc::Tree,
                    Msg::OpenWatcher(_) => Svc::Watcher,
                    Msg::OpenFinder(_) => Svc::Finder,
                    _ => Svc::Search,
                };
                let count = chans.values().filter(|k| matches!(k, Kind::Worker(_, s) if *s == svc)).count();
                let max = match svc {
                    Svc::Finder => MAX_FINDERS,
                    Svc::Watcher => MAX_WATCHERS,
                    _ => usize::MAX,
                };
                if count >= max {
                    drop(chans);
                    return refuse(code::BUSY, "too many channels of this kind");
                }
                if svc == Svc::Search {
                    for k in chans.values() {
                        if let Kind::Worker(old, Svc::Search) = k {
                            let _ = old.send(Ev::Stop);
                        }
                    }
                }
                let (tx, rx) = unbounded();
                chans.insert(chan, Kind::Worker(tx.clone(), svc));
                drop(chans);
                let (sh2, link2) = (sh.clone(), link.clone());
                let spawned = std::thread::Builder::new().name("collab-gw-chan".into()).spawn(move || worker(sh2, link2, chan, m, tx, rx));
                if let Err(e) = spawned {
                    lock(&sh.chans).remove(&chan);
                    refuse(code::BUSY, &format!("cannot start a thread: {e}"));
                }
            }
            other => {
                drop(chans);
                log::info!("collab gateway: refused a {} channel", other.name());
                refuse(code::UNSUPPORTED, "not available to collaboration guests");
            }
        }
    }

    fn closed(&self, reason: &str) {
        let sh = &self.0;
        if sh.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        // The control-relay thread ends with its queue.
        lock(&sh.ctl).take();
        let workers: Vec<Sender<Ev>> = lock(&sh.chans)
            .drain()
            .filter_map(|(_, k)| match k {
                Kind::Worker(tx, _) => Some(tx),
                Kind::Collab(_) => None,
            })
            .collect();
        for w in workers {
            let _ = w.send(Ev::Stop);
        }
        lock(&sh.collab).clear();
        sh.push(GatewayEvent::Closed(reason.to_string()));
    }
}

/// The control channel, on the reader thread (small, bounded work: a `stat` at most).
fn control(sh: &Arc<Shared>, link: &Link, m: Msg) {
    use ferrum_remote_proto::version::{MIN_COMPATIBLE, PROTOCOL_VERSION};
    let send = |m: Msg| {
        link.send(CONTROL, &m);
    };
    match m {
        Msg::Hello(h) => {
            if let Err(e) = ferrum_remote_proto::version::check((PROTOCOL_VERSION, MIN_COMPATIBLE), (h.proto, h.min_compat)) {
                log::warn!("collab gateway: guest {} ({}): {e}", h.version, h.build_id);
            }
            send(Msg::Welcome(msg::Welcome {
                proto: PROTOCOL_VERSION,
                min_compat: MIN_COMPATIBLE,
                build_id: format!("ferrum-collab-host-{}", sh.cfg.version),
                version: sh.cfg.version.clone(),
                caps: CAPS.iter().map(|c| c.to_string()).collect(),
                pid: 0,
                arch: String::new(),
                os: "collab".into(),
            }));
        }
        Msg::Ping(p) => send(Msg::Pong(msg::Pong { id: p.id, payload: p.payload })),
        Msg::EnvQuery(q) => {
            let root = sh.cfg.jail.virtual_root();
            send(Msg::EnvInfo(msg::EnvInfo {
                id: q.id,
                home: root.clone(),
                shell: String::new(),
                user: String::new(),
                uid: 0,
                distro: String::new(),
                os_pretty: "Ferrum collaboration session".into(),
                os_id: String::new(),
                os_version: String::new(),
                kernel: String::new(),
                arch: String::new(),
                libc: String::new(),
                automount_root: String::new(),
                wsl2: false,
                server_version: sh.cfg.version.clone(),
                build_id: String::new(),
                pid: 0,
                temp_dir: root,
                interop: false,
                login_env: false,
                login_env_ms: 0,
                login_env_error: None,
                path: String::new(),
            }));
        }
        Msg::PathQuery(q) => {
            let ctl = lock(&sh.ctl).clone();
            match ctl {
                // Relay mode: the server answers step 4 (off the reader thread).
                Some(tx) => {
                    let id = q.id;
                    if tx.try_send(q).is_err() {
                        send(Msg::Error(msg::Error { id, code: code::BUSY, message: "too many requests".into() }));
                    }
                }
                None => send(path_info(sh, q)),
            }
        }
        Msg::Cancel(_) | Msg::Pong(_) | Msg::Close(_) => {}
        other => {
            if let Some(id) = other.request_id() {
                send(Msg::Error(msg::Error { id, code: code::UNSUPPORTED, message: "not available to collaboration guests".into() }));
            } else {
                log::debug!("collab gateway: ignored control message {}", other.name());
            }
        }
    }
}

/// `PathQuery` answered from the jail: the kind and the virtual canonical path, never a
/// real path, never the host's file identity. A refusal is "not found".
fn path_info(sh: &Arc<Shared>, q: msg::PathQuery) -> Msg {
    let jail = &sh.cfg.jail;
    let not_found = || Msg::Error(msg::Error { id: q.id, code: code::NOT_FOUND, message: "not found".into() });
    let Ok(real) = jail.check(&q.path, &*sh.cfg.resolve) else { return not_found() };
    let Ok(md) = std::fs::metadata(&real) else { return not_found() };
    let kind = if md.is_dir() {
        2
    } else if md.is_file() {
        1
    } else {
        4
    };
    let canonical = if q.canonicalize { sh.cfg.resolve.canonicalize(&real).ok().and_then(|c| jail.to_virtual(&c)).or(Some(q.path.clone())) } else { None };
    Msg::PathInfo(msg::PathInfo {
        id: q.id,
        kind,
        canonical,
        stamp: None,
        readonly: true,
        ident: false,
        dev: 0,
        ino: 0,
        btime: None,
        mount_point: false,
        contains_mount: false,
        // a guest never learns that a host folder is a scratch folder (no trust from it)
        scratch: false,
    })
}

fn worker(sh: Arc<Shared>, link: Link, chan: u32, open: Msg, tx: Sender<Ev>, rx: Receiver<Ev>) {
    let flag = Arc::new(AtomicBool::new(false));
    let waker: Waker = {
        let (tx, flag) = (tx.clone(), flag.clone());
        Arc::new(move || {
            if !flag.swap(true, Ordering::SeqCst) {
                let _ = tx.send(Ev::Wake);
            }
        })
    };
    {
        let tx = tx.clone();
        link.set_drained_notify(chan, Some(Arc::new(move || {
            let _ = tx.send(Ev::Drained);
        })));
    }
    drop(tx);
    let cx = Cx { link: link.clone(), chan, waker, sh: sh.clone() };
    let made = catch_unwind(AssertUnwindSafe(|| match sh.cfg.relay.clone() {
        Some(share) => relay::open(&cx, &share, open),
        None => local::open(&cx, open),
    }));
    let mut svc = match made {
        Ok(Ok(s)) => s,
        Ok(Err((c, e))) => return finish(&cx, Some((c, e)), "open failed"),
        Err(_) => return finish(&cx, Some((code::PANIC, "service panicked while opening".into())), "panic"),
    };
    cx.send(msg::Opened { pid: 0, info: String::new() });
    let mut failure = None;
    let mut reason = "closed by client";
    while let Ok(ev) = rx.recv() {
        let r = match ev {
            Ev::Msg(Msg::Close(_), size) => {
                link.consumed(chan, size);
                break;
            }
            Ev::Msg(m, size) => {
                let r = catch_unwind(AssertUnwindSafe(|| svc.on_msg(&cx, m)));
                link.consumed(chan, size);
                r
            }
            Ev::Wake => {
                flag.store(false, Ordering::SeqCst);
                catch_unwind(AssertUnwindSafe(|| svc.on_wake(&cx)))
            }
            Ev::Drained => catch_unwind(AssertUnwindSafe(|| svc.on_wake(&cx))),
            Ev::Stop => {
                reason = "the host ended the connection";
                break;
            }
        };
        if r.is_err() {
            log::error!("collab gateway: channel {chan}: service panicked");
            failure = Some((code::PANIC, "service panicked".to_string()));
            reason = "panic";
            break;
        }
        if let Some(e) = svc.ended() {
            log::info!("collab gateway: channel {chan}: the relayed channel ended ({})", e.1);
            failure = Some(e);
            reason = "the host's remote channel ended";
            break;
        }
    }
    let _ = catch_unwind(AssertUnwindSafe(|| svc.shutdown(&cx)));
    let _ = catch_unwind(AssertUnwindSafe(move || drop(svc)));
    while let Ok(ev) = rx.try_recv() {
        if let Ev::Msg(_, size) = ev {
            link.consumed(chan, size);
        }
    }
    finish(&cx, failure, reason);
}

fn finish(cx: &Cx, failure: Option<(u16, String)>, reason: &str) {
    lock(&cx.sh.chans).remove(&cx.chan);
    cx.link.set_drained_notify(cx.chan, None);
    if let Some((c, m)) = failure {
        cx.send(msg::ChannelError { code: c, message: m });
    }
    cx.send(msg::Closed { reason: reason.to_string() });
    cx.link.forget(cx.chan);
}
