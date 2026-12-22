//! Connection host: owns the link, routes messages to channel workers, runs the control
//! channel, and performs the orderly shutdown.
//!
//! Every service channel gets one worker thread with an inbox. Hosted services wake it
//! through their `Waker` (coalesced: one pending wake at most), the link wakes it when the
//! channel's outgoing queue drained. A worker never blocks on the link: output that does
//! not fit the channel's window waits in the worker's own [`Outbox`], so a `Cancel` or
//! `Close` is handled at once even while the client is not reading.

use crate::services;
use crossbeam_channel::{Receiver, Sender, unbounded};
use ferrum_remote_proto::msg::{self, Msg, code};
use ferrum_remote_proto::{Handler, Link, LinkOptions, frame::CONTROL, frame::SERVER_CHAN_BIT};
use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use ferrum_workspace::FsEvent;

pub type Waker = Arc<dyn Fn() + Send + Sync>;

#[allow(clippy::large_enum_variant)] // transient, one per message
pub enum Ev {
    Msg(Msg, u32),
    Wake,
    Drained,
    Stop,
}

/// Most bytes a worker leaves queued on the link before keeping output in its outbox.
pub const HIGH_WATER: usize = 512 * 1024;

/// What a worker hands its service.
pub struct Cx {
    pub link: Link,
    pub chan: u32,
    pub waker: Waker,
    pub host: Arc<Host>,
}

impl Cx {
    /// Queue now (small replies and events whose order matters relative to the outbox
    /// must go through [`Outbox`] instead).
    pub fn send(&self, m: impl Into<Msg>) -> bool {
        self.link.send(self.chan, &m.into())
    }
    pub fn error(&self, id: u64, code: u16, message: impl Into<String>) {
        self.send(msg::Error { id, code, message: message.into() });
    }
    pub fn room(&self) -> bool {
        self.link.queued(self.chan) < HIGH_WATER
    }
}

/// Output waiting for room on the link.
#[derive(Default)]
pub struct Outbox {
    q: VecDeque<Msg>,
}

impl Outbox {
    pub fn push(&mut self, m: impl Into<Msg>) {
        self.q.push_back(m.into());
    }
    pub fn len(&self) -> usize {
        self.q.len()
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
pub trait Service: Send {
    /// A client message (not `Close`).
    fn on_msg(&mut self, cx: &Cx, m: Msg);
    /// The service's waker fired, or the link drained this channel's queue.
    fn on_wake(&mut self, cx: &Cx);
    /// The channel closes (client `Close`, or server shutdown). May block briefly.
    fn shutdown(&mut self, _cx: &Cx) {}
}

pub struct Host {
    link: OnceLock<Link>,
    pub(crate) chans: Mutex<HashMap<u32, Sender<Ev>>>,
    threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
    control: Sender<(Msg, u32)>,
    pub shutdown: Sender<String>,
    stopping: AtomicBool,
    /// Temp dirs made by `MkTemp` (removed at shutdown).
    pub temps: Mutex<Vec<PathBuf>>,
    /// The Vault relay of this connection (protocol 17; off until the editor asks): stopped
    /// when the link drops and at shutdown.
    pub vault_relay: crate::relay::Relay,
    /// The Vault addresses of this connection's terminals (protocol 24): each ends with its
    /// shell or its channel, all of them when the link drops and at shutdown.
    pub term_relays: crate::term_relay::TermRelays,
    /// Channels (finder / git opened with `server_events`) fed with the fs events of every
    /// watcher channel of this connection, in process: no client round trip.
    fs_subs: Mutex<Vec<FsSub>>,
    /// The open agent host channels of this connection (channel -> its folder, trust and
    /// once-only decisions used): an agent child channel names one and gets its folder.
    pub agent_hosts: crate::agent::AgentHosts,
    /// The language server being received on one of this connection's store channels (its
    /// catalogue name): a second transfer is refused until it ended, and so is a removal of
    /// that server, from any channel.
    pub lsp_transfer: Mutex<Option<&'static str>>,
    /// The language server channels of this connection, as its store channels reach them:
    /// before a stored server is removed, the servers that run from it are stopped.
    pub lsp_links: Mutex<Vec<crate::lsp::StoreLink>>,
}

/// One server-side subscriber to watcher events: its queue and its worker's waker.
struct FsSub {
    chan: u32,
    tx: Sender<FsBatch>,
    waker: Waker,
}

/// One batch of watcher events, shared by every subscriber.
pub type FsBatch = Arc<[FsEvent]>;

impl Host {
    /// Route the client's messages on server channel `chan` (one the server opened itself:
    /// the Vault relay's, a Vault terminal's) to `tx`, as a worker's inbox.
    pub fn route(&self, chan: u32, tx: Sender<Ev>) {
        lock(&self.chans).insert(chan, tx);
    }

    pub fn unroute(&self, chan: u32) {
        lock(&self.chans).remove(&chan);
    }

    /// A thread that ends with its channel: joined (bounded) at shutdown.
    pub fn keep_thread(&self, h: std::thread::JoinHandle<()>) {
        let mut t = lock(&self.threads);
        t.retain(|h| !h.is_finished());
        t.push(h);
    }

    /// Subscribe channel `chan` to the fs events of every watcher channel; `waker` (the
    /// channel worker's own) runs after each batch is queued. Nothing runs while no watcher
    /// reports anything. Ends with [`Host::unsubscribe_fs`] (done when the channel closes).
    pub fn subscribe_fs(&self, chan: u32, waker: Waker) -> Receiver<FsBatch> {
        let (tx, rx) = unbounded();
        let mut subs = lock(&self.fs_subs);
        subs.retain(|s| s.chan != chan);
        subs.push(FsSub { chan, tx, waker });
        rx
    }

    pub fn unsubscribe_fs(&self, chan: u32) {
        lock(&self.fs_subs).retain(|s| s.chan != chan);
    }

    /// Hand a batch of watcher events to every subscriber (called by watcher channels).
    pub fn publish_fs(&self, events: &[FsEvent]) {
        if events.is_empty() {
            return;
        }
        let wake: Vec<Waker> = {
            let mut subs = lock(&self.fs_subs);
            if subs.is_empty() {
                return;
            }
            let batch: FsBatch = events.to_vec().into();
            subs.retain(|s| s.tx.send(batch.clone()).is_ok());
            subs.iter().map(|s| s.waker.clone()).collect()
        };
        for w in wake {
            w();
        }
    }
}

pub(crate) struct HostHandler(Arc<Host>);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic".into())
}

impl Handler for HostHandler {
    fn message(&self, link: &Link, chan: u32, m: Msg, size: u32) {
        let host = &self.0;
        if chan == CONTROL {
            let _ = host.control.send((m, size));
            return;
        }
        let mut chans = lock(&host.chans);
        if let Some(tx) = chans.get(&chan) {
            if tx.send(Ev::Msg(m, size)).is_err() {
                link.consumed(chan, size);
            }
            return;
        }
        if host.stopping.load(Ordering::SeqCst) {
            link.consumed(chan, size);
            return;
        }
        // A channel id the server gives its own channels (the Vault relay's): never one the
        // client may open. A late message for one that ended is dropped.
        if chan & SERVER_CHAN_BIT != 0 {
            link.consumed(chan, size);
            return;
        }
        // A new channel: the first message must open a service.
        if !services::is_open(&m) {
            link.consumed(chan, size);
            if !matches!(m, Msg::Close(_)) {
                link.send(chan, &msg::ChannelError { code: code::INVALID, message: format!("{} on a channel that is not open", m.name()) }.into());
                link.send(chan, &msg::Closed { reason: "not open".into() }.into());
            }
            link.forget(chan);
            return;
        }
        let (tx, rx) = unbounded();
        chans.insert(chan, tx.clone());
        drop(chans);
        let (host2, link2) = (host.clone(), link.clone());
        let spawned = std::thread::Builder::new()
            .name(format!("ferrum-chan-{chan}"))
            .spawn(move || worker(host2, link2, chan, m, size, tx, rx));
        match spawned {
            Ok(h) => lock(&host.threads).push(h),
            Err(e) => {
                lock(&host.chans).remove(&chan);
                link.consumed(chan, size);
                link.send(chan, &msg::ChannelError { code: code::BUSY, message: format!("cannot start a thread: {e}") }.into());
                link.send(chan, &msg::Closed { reason: "failed".into() }.into());
                link.forget(chan);
            }
        }
    }

    fn closed(&self, reason: &str) {
        log::info!("link closed: {reason}");
        // The editor is gone: nothing may reach it through the relay any more (this runs on a
        // link thread: the accept thread is woken, not joined).
        self.0.vault_relay.stop(false);
        self.0.term_relays.stop_all(false);
        let _ = self.0.shutdown.send(reason.to_string());
    }
}

fn worker(host: Arc<Host>, link: Link, chan: u32, open: Msg, open_size: u32, tx: Sender<Ev>, rx: Receiver<Ev>) {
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
    let cx = Cx { link: link.clone(), chan, waker, host: host.clone() };
    let made = catch_unwind(AssertUnwindSafe(|| services::open(&cx, open)));
    link.consumed(chan, open_size);
    let mut svc = match made {
        Ok(Ok(s)) => s,
        Ok(Err((c, e))) => {
            finish(&cx, Some((c, e)), "open failed");
            return;
        }
        Err(p) => {
            finish(&cx, Some((code::PANIC, format!("service panicked while opening: {}", panic_text(&*p)))), "panic");
            return;
        }
    };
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
                reason = "server shutting down";
                break;
            }
        };
        if let Err(p) = r {
            let text = panic_text(&*p);
            log::error!("channel {chan}: service panicked: {text}");
            failure = Some((code::PANIC, format!("service panicked: {text}")));
            reason = "panic";
            break;
        }
    }
    // Drain consumption accounting for messages that arrived after the decision to stop.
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
    cx.host.unsubscribe_fs(cx.chan);
    lock(&cx.host.agent_hosts).remove(&cx.chan);
    lock(&cx.host.chans).remove(&cx.chan);
    cx.link.set_drained_notify(cx.chan, None);
    if let Some((c, m)) = failure {
        cx.send(msg::ChannelError { code: c, message: m });
    }
    cx.send(msg::Closed { reason: reason.to_string() });
    cx.link.forget(cx.chan);
}

/// Serve on stdin / stdout until the client goes away. Returns the exit code.
pub fn run() -> i32 {
    #[cfg(unix)]
    let (input, output) = match crate::env::take_stdio() {
        Ok(io) => io,
        Err(e) => {
            log::error!("cannot set up stdio: {e}");
            return 1;
        }
    };
    #[cfg(unix)]
    crate::env::become_subreaper();
    #[cfg(unix)]
    crate::env::start_login_env();
    let (ctl_tx, ctl_rx) = unbounded();
    let (sd_tx, sd_rx) = unbounded::<String>();
    let host = Arc::new(Host {
        link: OnceLock::new(),
        chans: Mutex::new(HashMap::new()),
        threads: Mutex::new(Vec::new()),
        control: ctl_tx,
        shutdown: sd_tx,
        stopping: AtomicBool::new(false),
        temps: Mutex::new(Vec::new()),
        vault_relay: Default::default(),
        term_relays: Default::default(),
        fs_subs: Mutex::new(Vec::new()),
        agent_hosts: Mutex::new(HashMap::new()),
        lsp_transfer: Mutex::new(None),
        lsp_links: Mutex::new(Vec::new()),
    });
    let link = match Link::start(input, output, Arc::new(HostHandler(host.clone())), LinkOptions::default()) {
        Ok(l) => l,
        Err(e) => {
            log::error!("cannot start: {e}");
            return 1;
        }
    };
    let _ = host.link.set(link.clone());
    {
        let (host, link) = (host.clone(), link.clone());
        let _ = std::thread::Builder::new().name("ferrum-control".into()).spawn(move || {
            while let Ok((m, size)) = ctl_rx.recv() {
                let r = catch_unwind(AssertUnwindSafe(|| crate::env::control(&host, &link, m)));
                if let Err(p) = r {
                    log::error!("control: panic: {}", panic_text(&*p));
                }
                link.consumed(CONTROL, size);
            }
        });
    }
    let reason = sd_rx.recv().unwrap_or_else(|_| "host dropped".into());
    log::info!("shutting down: {reason}");
    shutdown(&host, &link);
    0
}

fn shutdown(host: &Arc<Host>, link: &Link) {
    host.stopping.store(true, Ordering::SeqCst);
    host.vault_relay.stop(true);
    host.term_relays.stop_all(true);
    let senders: Vec<Sender<Ev>> = lock(&host.chans).values().cloned().collect();
    for s in senders {
        let _ = s.send(Ev::Stop);
    }
    let deadline = Instant::now() + Duration::from_secs(4);
    let threads = std::mem::take(&mut *lock(&host.threads));
    for t in threads {
        while !t.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if t.is_finished() {
            let _ = t.join();
        }
    }
    for d in std::mem::take(&mut *lock(&host.temps)) {
        let _ = std::fs::remove_dir_all(&d);
    }
    #[cfg(unix)]
    crate::env::kill_descendants(Duration::from_millis(800));
    if !link.is_closed() {
        link.flush_and_close(Duration::from_millis(500), "server shut down");
    }
}

#[cfg(test)]
impl Host {
    /// A host without stdio, a control thread or a shutdown (in-process tests): the receiver
    /// gets what would start the shutdown.
    pub fn for_tests() -> (Arc<Host>, Receiver<String>) {
        let (ctl_tx, _) = unbounded();
        let (sd_tx, sd_rx) = unbounded();
        let host = Arc::new(Host {
            link: OnceLock::new(),
            chans: Mutex::new(HashMap::new()),
            threads: Mutex::new(Vec::new()),
            control: ctl_tx,
            shutdown: sd_tx,
            stopping: AtomicBool::new(false),
            temps: Mutex::new(Vec::new()),
            vault_relay: Default::default(),
            term_relays: Default::default(),
            fs_subs: Mutex::new(Vec::new()),
            agent_hosts: Mutex::new(HashMap::new()),
            lsp_transfer: Mutex::new(None),
            lsp_links: Mutex::new(Vec::new()),
        });
        (host, sd_rx)
    }

    pub fn handler(self: &Arc<Self>) -> Arc<dyn Handler> {
        Arc::new(HostHandler(self.clone()))
    }

    pub fn set_link(&self, link: Link) {
        let _ = self.link.set(link);
    }
}
