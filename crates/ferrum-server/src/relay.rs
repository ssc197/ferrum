//! The Vault relay (protocol 17, capability `vault-relay`).
//! A loopback port on this host whose connections are carried, byte for byte, to the
//! editor's Vault endpoint over the link. An agent in a remote window reaches the endpoint
//! through it as `http://127.0.0.1:<port>/k/<token>`.
//!
//! **This server has no vault code and no key.** It parses nothing it relays, logs nothing
//! of it (only counts and the port), keeps nothing after a connection ends, and never sees a
//! token it could check: the editor checks every byte. The chunks travel in
//! [`msg::VaultRelayData`], whose `Debug` prints their length only.
//!
//! **Threads**, all blocking, none with a timer (nothing wakes while the relay is idle):
//!
//! * `vault-relay-accept` (one, while listening): blocked in `accept` on `127.0.0.1:0`
//!   (loopback only, a port the OS chooses). Each accepted connection's user is checked here
//!   first ([`ferrum_platform::loopback_peer::owner_of`]), **before it takes a slot and
//!   before a channel opens**: another user's connection is closed with nothing read and
//!   nothing relayed; so is one whose user cannot be told, on Linux (elsewhere it is relayed
//!   and counted, as the editor's own listener does). Then a connection beyond
//!   [`MAX_CONNECTIONS`] is closed the same way. Each refusal is counted
//!   ([`msg::VaultRelayListening`] reports the counts).
//! * Per relayed connection, two: `vault-relay-in` (socket → link, blocked in `read`; the
//!   link's per-channel window bounds what it queues) and `vault-relay-out` (link → socket,
//!   blocked on the channel's inbox; a socket write has a [`WRITE_SECS`] deadline, so a peer
//!   that does not read cannot pin it). The link's reader thread only queues into the inbox.
//!
//! **Channels.** Each relayed connection gets a channel the SERVER opens (`OpenVaultRelay`)
//! on an id with [`SERVER_CHAN_BIT`] set; the client numbers its own channels from 1 and
//! the host refuses a client channel with that bit. A socket EOF is sent as
//! [`msg::VaultRelayEof`]; the editor's `VaultRelayEof` shuts the socket's write side. The
//! channel ends when both sides sent it, when either side closes, on a socket error, or when
//! the relay stops.
//!
//! **Stopping** ([`Relay::stop`]): when the editor says so (`VaultRelayListen { on: false }`),
//! when the link drops ([`crate::host`]'s close handler) and at shutdown. A flag and one
//! self-connect wake `accept` (its thread drops the listening socket at once), and every
//! relayed socket is shut down both ways.
//!
//! No panic site: the server unwinds (`release-server` is `panic = "unwind"`, and its channel
//! workers and control thread rely on `catch_unwind`), but a panic on a relay thread would leak
//! its slot. The module denies `unwrap`, `expect`, indexing, `panic!` and unchecked arithmetic
//! outside tests.
//!
//! **A channel's end frees everything**: its unsent queue is
//! dropped and `vault-relay-in`, if blocked on a full window, wakes and ends
//! ([`Link::end_channel`]); the editor need not read or give credit back.
//!
//! The Vault address of a terminal ([`crate::term_relay`]) carries its connections with the same
//! two threads ([`Carrier`]), over listeners, channels and a limit of its own.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::arithmetic_side_effects))]

use crate::host::{Ev, Host};
use crossbeam_channel::{Receiver, Sender, unbounded};
use ferrum_platform::loopback_peer::{self, Owner};
use ferrum_remote_proto::Link;
use ferrum_remote_proto::frame::SERVER_CHAN_BIT;
use ferrum_remote_proto::msg::{self, Msg, code};
use ferrum_remote_proto::version::CAP_VAULT_RELAY;
use ferrum_remote_proto::wire::Opaque;
use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

/// Connections relayed at once; the next one is closed with nothing relayed.
pub const MAX_CONNECTIONS: usize = 8;
/// Most bytes per relayed message.
pub const CHUNK: usize = 32 * 1024;
/// The write deadline of every relayed socket.
pub const WRITE_SECS: u64 = 10;

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
pub(crate) struct Counts {
    other: AtomicU64,
    /// `vault-relay-in` threads running (one per relayed connection until its end).
    readers: AtomicU64,
    unknown: AtomicU64,
    busy: AtomicU64,
}

fn add(c: &AtomicU64) {
    c.fetch_add(1, Ordering::SeqCst);
}

/// One relayed connection, as the accept thread, its two threads and [`Relay::stop`] see it.
pub(crate) struct Conn {
    /// Whose it is: a terminal's channel, or 0 (the agents' relay).
    of: u32,
    /// A handle of the socket, to shut it down from another thread.
    sock: TcpStream,
    /// The channel's inbox (the host routes the editor's messages here).
    tx: Sender<Ev>,
    /// The socket's read side ended (EOF sent to the editor).
    in_done: AtomicBool,
    /// The editor's side ended (`VaultRelayEof` received; the socket's write side is shut).
    out_done: AtomicBool,
    /// A socket error, or the relay stopped: the channel ends.
    failed: AtomicBool,
}

pub(crate) type Conns = Arc<Mutex<HashMap<u32, Arc<Conn>>>>;

/// End every connection of `of` in `conns`: its socket shut down both ways, its threads woken.
pub(crate) fn end_of(conns: &Conns, of: u32) {
    let all: Vec<Arc<Conn>> = lock(conns).values().filter(|c| c.of == of).cloned().collect();
    for c in all {
        c.failed.store(true, Ordering::SeqCst);
        let _ = c.sock.shutdown(Shutdown::Both);
        let _ = c.tx.send(Ev::Wake);
    }
}

/// The listener while it is on.
struct Listening {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    conns: Conns,
    accept: Option<JoinHandle<()>>,
}

/// The relay of one connection's host: off until the editor asks for it.
#[derive(Default)]
pub struct Relay {
    on: Mutex<Option<Listening>>,
    n: Arc<Counts>,
    /// The next server channel number (the id is this with [`SERVER_CHAN_BIT`]); never reused.
    next: Arc<AtomicU32>,
    /// Test hook: the caller's user as given (only "another user" or "cannot tell": a hook
    /// can make the check stricter, never let a connection through).
    hook: Mutex<Option<Owner>>,
}

impl Relay {
    /// The numbers of the channels this server opens, for its other listeners: one count for
    /// all, so an id is never given twice.
    pub(crate) fn channel_numbers(&self) -> Arc<AtomicU32> {
        self.next.clone()
    }

    /// The port the relay listens on (`None`: it does not). The launch guard passes the
    /// Vault address of a spawn request only for this port.
    pub fn port(&self) -> Option<u16> {
        lock(&self.on).as_ref().map(|l| l.addr.port())
    }

    /// `vault-relay-in` threads running (tests).
    #[cfg(test)]
    pub fn readers(&self) -> u64 {
        self.n.readers.load(Ordering::SeqCst)
    }

    /// Test hook (in-process tests): the caller's user as given; `Owner::Me` is ignored.
    #[cfg(test)]
    pub fn test_owner(&self, o: Option<Owner>) {
        *lock(&self.hook) = o.filter(|o| *o != Owner::Me);
    }

    /// Start listening (when not yet), and the state to answer.
    fn start(&self, host: &Arc<Host>, link: &Link) -> std::io::Result<u16> {
        let mut on = lock(&self.on);
        if let Some(l) = on.as_ref() {
            return Ok(l.addr.port());
        }
        let l = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
        let addr = l.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let conns: Conns = Arc::default();
        // the test switches (debug builds only; tests of the server binary): the caller's user
        // is "another user" or "cannot tell", never "me"
        match crate::switches::relay_owner().as_deref() {
            Some("other") => *lock(&self.hook) = Some(Owner::Other),
            Some("unknown") => *lock(&self.hook) = Some(Owner::Unknown),
            _ => {}
        }
        let hook = *lock(&self.hook);
        let carrier = Carrier { host: host.clone(), link: link.clone(), stop: stop.clone(), conns: conns.clone(), readers: self.n.clone(), next: self.next.clone(), max: MAX_CONNECTIONS, of: 0 };
        let a = Accept { carrier, addr, n: self.n.clone(), hook };
        let accept = std::thread::Builder::new().name("vault-relay-accept".into()).spawn(move || a.run(&l))?;
        log::info!("vault relay: listening on {addr}");
        *on = Some(Listening { addr, stop, conns, accept: Some(accept) });
        Ok(addr.port())
    }

    /// Stop listening and end every relayed connection (idempotent). `join`: wait for the
    /// accept thread (it ends at once once woken); never on the link's reader thread.
    pub fn stop(&self, join: bool) {
        let Some(mut l) = lock(&self.on).take() else { return };
        l.stop.store(true, Ordering::SeqCst);
        // Wake `accept`: connect to ourselves once. Its thread sees the flag and returns,
        // dropping the listening socket.
        match TcpStream::connect_timeout(&l.addr, Duration::from_secs(2)) {
            Ok(s) => {
                drop(s);
                if join && let Some(h) = l.accept.take() {
                    let _ = h.join();
                }
            }
            Err(e) => log::warn!("vault relay: cannot wake the accept thread: {}", e.kind()),
        }
        end_of(&l.conns, 0);
        log::info!("vault relay: stopped");
    }

    fn answer(&self, id: u64) -> Msg {
        let g = |c: &AtomicU64| c.load(Ordering::SeqCst);
        Msg::VaultRelayListening(msg::VaultRelayListening { id, port: self.port().unwrap_or(0), other: g(&self.n.other), unknown: g(&self.n.unknown), busy: g(&self.n.busy) })
    }
}

/// `VaultRelayListen` on the control channel: start or stop, and the answer.
pub fn listen(host: &Arc<Host>, link: &Link, q: &msg::VaultRelayListen) -> Msg {
    // a test switch (debug builds only): answer like an older build
    if crate::switches::without_cap(CAP_VAULT_RELAY) {
        return Msg::Error(msg::Error { id: q.id, code: code::UNSUPPORTED, message: format!("unsupported request {:#06x}", Msg::VaultRelayListen(q.clone()).type_id()) });
    }
    // a test switch (debug builds only): a listen that fails, as when no port can be bound
    if q.on && crate::switches::relay_fails() {
        return Msg::Error(msg::Error { id: q.id, code: code::IO, message: "the Vault relay cannot listen: test".into() });
    }
    let r = &host.vault_relay;
    if q.on {
        if let Err(e) = r.start(host, link) {
            return Msg::Error(msg::Error { id: q.id, code: code::IO, message: format!("the Vault relay cannot listen: {}", e.kind()) });
        }
    } else {
        r.stop(true);
    }
    r.answer(q.id)
}

/// What the accept thread owns.
struct Accept {
    carrier: Carrier,
    addr: SocketAddr,
    n: Arc<Counts>,
    hook: Option<Owner>,
}

/// What carries the accepted connections of one listener to the editor.
pub(crate) struct Carrier {
    pub host: Arc<Host>,
    pub link: Link,
    /// The listener stopped.
    pub stop: Arc<AtomicBool>,
    pub conns: Conns,
    /// Counts the `vault-relay-in` threads.
    pub readers: Arc<Counts>,
    /// The next server channel number ([`Relay::channel_numbers`]).
    pub next: Arc<AtomicU32>,
    /// Connections in `conns` at once.
    pub max: usize,
    /// Whose the connections are ([`Conn::of`]).
    pub of: u32,
}

/// The level of the two lines about a caller's user: info on
/// Linux, where such a caller is refused; debug elsewhere, where an unknown caller is served and
/// the line would come with every request. Never the bytes, never the port's token.
const REFUSAL_LOG: log::Level = if cfg!(target_os = "linux") { log::Level::Info } else { log::Level::Debug };

impl Accept {
    fn owner(&self, peer: SocketAddr) -> Owner {
        self.hook.unwrap_or_else(|| loopback_peer::owner_of(peer, self.addr))
    }

    fn run(self, l: &TcpListener) {
        loop {
            let r = l.accept();
            if self.carrier.stopped() {
                return;
            }
            let (s, peer) = match r {
                Ok(x) => x,
                Err(e) if matches!(e.kind(), ErrorKind::Interrupted | ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset) => continue,
                Err(e) => {
                    // Out of descriptors and the like: back off a little, only while failing.
                    log::warn!("vault relay: accept failed: {}", e.kind());
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
            };
            // The caller's user, before a slot is taken and before a channel opens: another
            // user's connection, or on Linux one whose user cannot be told, is closed with
            // nothing read and nothing relayed.
            let refuse = match self.owner(peer) {
                Owner::Me => false,
                Owner::Other => {
                    add(&self.n.other);
                    log::log!(REFUSAL_LOG, "vault relay: closed a connection of another user");
                    true
                }
                Owner::Unknown => {
                    add(&self.n.unknown);
                    log::log!(REFUSAL_LOG, "vault relay: could not tell the user of a connection");
                    cfg!(target_os = "linux")
                }
            };
            if refuse {
                let _ = s.shutdown(Shutdown::Both);
                continue;
            }
            // Windows: no process the server starts inherits this connection.
            if !ferrum_platform::sockets::no_inherit(&s) {
                let _ = s.shutdown(Shutdown::Both);
                continue;
            }
            if !self.carrier.carry(s, &Msg::OpenVaultRelay(msg::OpenVaultRelay {})) {
                add(&self.n.busy);
            }
        }
    }
}

impl Carrier {
    pub(crate) fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst) || self.link.is_closed()
    }

    /// Open the channel of an accepted connection with `open` and start its two threads. False:
    /// [`Carrier::max`] connections are open, and this one was closed with nothing relayed.
    pub(crate) fn carry(&self, s: TcpStream, open: &Msg) -> bool {
        if lock(&self.conns).len() >= self.max {
            let _ = s.shutdown(Shutdown::Both);
            return false;
        }
        let n = self.next.fetch_add(1, Ordering::SeqCst);
        // `n` from 0: the id is never 0 nor reused; past 2^31 connections nothing more opens
        if n >= SERVER_CHAN_BIT.wrapping_sub(1) {
            let _ = s.shutdown(Shutdown::Both);
            return true;
        }
        let chan = SERVER_CHAN_BIT | n.wrapping_add(1);
        let (Ok(r), Ok(handle)) = (s.try_clone(), s.try_clone()) else { return true };
        if s.set_write_timeout(Some(Duration::from_secs(WRITE_SECS))).is_err() || s.set_nodelay(true).is_err() {
            return true;
        }
        let (tx, rx) = unbounded();
        let c = Arc::new(Conn { of: self.of, sock: handle, tx: tx.clone(), in_done: AtomicBool::new(false), out_done: AtomicBool::new(false), failed: AtomicBool::new(false) });
        {
            // several listeners may share `conns`: counted and taken in one step
            let mut conns = lock(&self.conns);
            if conns.len() >= self.max {
                let _ = s.shutdown(Shutdown::Both);
                return false;
            }
            conns.insert(chan, c.clone());
        }
        self.host.route(chan, tx);
        // `stop` sets its flag, then ends what is in `conns`: one of the two sees this one
        if self.stop.load(Ordering::SeqCst) {
            end(&self.host, &self.link, &self.conns, chan, &c, &rx, "stopped");
            return true;
        }
        if !self.link.send(chan, open) {
            end(&self.host, &self.link, &self.conns, chan, &c, &rx, "link closed");
            return true;
        }
        let (link, c2, n) = (self.link.clone(), c.clone(), self.readers.clone());
        add(&n.readers);
        let reader = std::thread::Builder::new().name("vault-relay-in".into()).spawn(move || {
            socket_to_link(r, &link, chan, &c2);
            n.readers.fetch_sub(1, Ordering::SeqCst);
        });
        if reader.is_err() {
            self.readers.readers.fetch_sub(1, Ordering::SeqCst);
            end(&self.host, &self.link, &self.conns, chan, &c, &rx, "no thread");
            return true;
        }
        let (host, link, conns, c2) = (self.host.clone(), self.link.clone(), self.conns.clone(), c.clone());
        let worker = std::thread::Builder::new().name("vault-relay-out".into()).spawn(move || link_to_socket(&host, &link, &conns, chan, &c2, s, &rx));
        match worker {
            Ok(h) => self.host.keep_thread(h),
            Err(_) => {
                // the closure (and the inbox in it) is gone: end the channel without it
                c.failed.store(true, Ordering::SeqCst);
                let _ = c.sock.shutdown(Shutdown::Both);
                let (_tx, rx) = unbounded();
                end(&self.host, &self.link, &self.conns, chan, &c, &rx, "no thread");
            }
        }
        true
    }
}

/// `vault-relay-in`: the socket's bytes to the editor, in order, then its EOF.
fn socket_to_link(mut r: TcpStream, link: &Link, chan: u32, c: &Conn) {
    let mut buf = vec![0u8; CHUNK];
    loop {
        match r.read(&mut buf) {
            Ok(0) => {
                if !c.failed.load(Ordering::SeqCst) {
                    link.send(chan, &Msg::VaultRelayEof(msg::VaultRelayEof {}));
                }
                c.in_done.store(true, Ordering::SeqCst);
                break;
            }
            Ok(n) => {
                let Some(b) = buf.get(..n) else { break };
                if c.failed.load(Ordering::SeqCst) || !link.send_blocking(chan, &Msg::VaultRelayData(msg::VaultRelayData { data: Opaque(b.to_vec()) })) {
                    c.failed.store(true, Ordering::SeqCst);
                    break;
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => {
                c.failed.store(true, Ordering::SeqCst);
                break;
            }
        }
    }
    let _ = c.tx.send(Ev::Wake);
}

/// `vault-relay-out`: the editor's messages to the socket, until the channel ends.
fn link_to_socket(host: &Arc<Host>, link: &Link, conns: &Conns, chan: u32, c: &Conn, mut w: TcpStream, rx: &Receiver<Ev>) {
    let mut reason = "closed";
    while let Ok(ev) = rx.recv() {
        match ev {
            Ev::Msg(Msg::VaultRelayData(d), size) => {
                let ok = c.out_done.load(Ordering::SeqCst) || w.write_all(&d.data.0).is_ok();
                link.consumed(chan, size);
                if !ok {
                    c.failed.store(true, Ordering::SeqCst);
                    reason = "write failed";
                    break;
                }
            }
            Ev::Msg(Msg::VaultRelayEof(_), size) => {
                link.consumed(chan, size);
                c.out_done.store(true, Ordering::SeqCst);
                let _ = w.shutdown(Shutdown::Write);
                if c.in_done.load(Ordering::SeqCst) {
                    break;
                }
            }
            Ev::Msg(Msg::Close(_), size) => {
                link.consumed(chan, size);
                reason = "closed by client";
                break;
            }
            Ev::Msg(_, size) => link.consumed(chan, size),
            Ev::Wake => {
                if c.failed.load(Ordering::SeqCst) {
                    reason = "ended";
                    break;
                }
                if c.in_done.load(Ordering::SeqCst) && c.out_done.load(Ordering::SeqCst) {
                    break;
                }
            }
            Ev::Drained => {}
            Ev::Stop => {
                reason = "server shutting down";
                break;
            }
        }
    }
    end(host, link, conns, chan, c, rx, reason);
}

/// The channel's end: the socket closed, the slot given back, `Closed` sent, the channel
/// forgotten.
fn end(host: &Arc<Host>, link: &Link, conns: &Conns, chan: u32, c: &Conn, rx: &Receiver<Ev>, reason: &str) {
    c.failed.store(true, Ordering::SeqCst);
    let _ = c.sock.shutdown(Shutdown::Both);
    lock(conns).remove(&chan);
    host.unroute(chan);
    while let Ok(ev) = rx.try_recv() {
        if let Ev::Msg(_, size) = ev {
            link.consumed(chan, size);
        }
    }
    // the unsent queue is dropped, a blocked `vault-relay-in` wakes, `Closed` goes last
    link.end_channel(chan, &Msg::Closed(msg::Closed { reason: reason.to_string() }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_remote_proto::frame::CONTROL;
    use ferrum_remote_proto::{Handler, LinkOptions};
    use std::time::Instant;

    /// The editor's side of the link in these tests: it consumes everything.
    struct Editor;
    impl Handler for Editor {
        fn message(&self, link: &Link, chan: u32, _m: Msg, size: u32) {
            link.consumed(chan, size);
        }
        fn closed(&self, _reason: &str) {}
    }

    /// The socket was closed: EOF or a reset (a read deadline is not "closed").
    fn closed(s: &mut TcpStream) -> bool {
        let mut b = [0u8; 64];
        match s.read(&mut b) {
            Ok(0) => true,
            Err(e) => matches!(e.kind(), ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::BrokenPipe),
            Ok(_) => false,
        }
    }

    /// An editor that records what arrives (and consumes it only when `consume`).
    struct Recorder {
        tx: crossbeam_channel::Sender<(u32, Msg)>,
        consume: bool,
    }
    impl Handler for Recorder {
        fn message(&self, link: &Link, chan: u32, m: Msg, size: u32) {
            if self.consume {
                link.consumed(chan, size);
            }
            let _ = self.tx.send((chan, m));
        }
        fn closed(&self, _reason: &str) {}
    }

    /// A host and its link to an editor that records (consuming when `consume`).
    fn host_with_editor(consume: bool) -> (Arc<Host>, Link, Link, Receiver<(u32, Msg)>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let editor = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (server, _) = l.accept().unwrap();
        let (host, _shutdown) = Host::for_tests();
        let link = Link::start(server.try_clone().unwrap(), server, host.handler(), LinkOptions::default()).unwrap();
        host.set_link(link.clone());
        let (tx, rx) = unbounded();
        let peer = Link::start(editor.try_clone().unwrap(), editor, Arc::new(Recorder { tx, consume }), LinkOptions::default()).unwrap();
        (host, link, peer, rx)
    }

    fn port_of(host: &Arc<Host>, link: &Link) -> u16 {
        match listen(host, link, &msg::VaultRelayListen { id: 1, on: true }) {
            Msg::VaultRelayListening(a) => a.port,
            other => panic!("{other:?}"),
        }
    }

    fn opened(rx: &Receiver<(u32, Msg)>) -> u32 {
        loop {
            let (chan, m) = rx.recv_timeout(Duration::from_secs(10)).expect("a relay channel opens");
            if matches!(m, Msg::OpenVaultRelay(_)) {
                return chan;
            }
        }
    }

    /// The editor closes a relay channel it never read (here an
    /// editor that returns no credit at all). The channel's unsent queue is dropped and its
    /// `vault-relay-in` thread, blocked on a full window, ends.
    #[test]
    fn a_closed_channel_frees_its_reader_even_if_the_editor_never_reads() {
        let (host, link, peer, rx) = host_with_editor(false);
        let port = port_of(&host, &link);
        let mut agent = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut w = agent.try_clone().unwrap();
        let writer = std::thread::spawn(move || {
            let chunk = vec![7u8; 64 * 1024];
            for _ in 0..64 {
                if w.write_all(&chunk).is_err() {
                    break;
                }
            }
        });
        let chan = opened(&rx);
        // the reader fills the window and blocks
        let t = Instant::now();
        while link.queued(chan) < usize::try_from(ferrum_remote_proto::frame::DEFAULT_WINDOW).unwrap() {
            assert!(t.elapsed() < Duration::from_secs(10), "the window fills");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(host.vault_relay.readers(), 1);
        peer.send(chan, &Msg::Close(msg::Close {}));
        let t = Instant::now();
        while host.vault_relay.readers() != 0 {
            assert!(t.elapsed() < Duration::from_secs(10), "the reader of a closed channel ends");
            std::thread::sleep(Duration::from_millis(5));
        }
        // only `Closed` waits (this editor gives no credit at all)
        assert!(link.queued(chan) < 64, "its unsent queue is dropped ({} bytes left)", link.queued(chan));
        assert!(closed(&mut agent));
        writer.join().unwrap();
    }

    /// A client channel with the server's id bit opens nothing,
    /// and the relay channel that later gets that id is not cross-wired.
    #[test]
    fn a_client_channel_with_the_server_bit_opens_nothing() {
        let (host, link, peer, rx) = host_with_editor(true);
        let first = SERVER_CHAN_BIT | 1;
        peer.send(first, &Msg::OpenFs(msg::OpenFs {}));
        let got: Vec<(u32, Msg)> = std::iter::from_fn(|| rx.recv_timeout(Duration::from_millis(300)).ok()).collect();
        assert!(got.is_empty(), "nothing opened: {got:?}");
        assert!(!lock(&host.chans).contains_key(&first));
        let port = port_of(&host, &link);
        let mut agent = TcpStream::connect(("127.0.0.1", port)).unwrap();
        agent.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        assert_eq!(opened(&rx), first, "the first relay channel has that id");
        peer.send(first, &Msg::VaultRelayData(msg::VaultRelayData { data: Opaque(b"hi".to_vec()) }));
        let mut b = [0u8; 2];
        agent.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"hi", "the editor's bytes reach the relayed socket");
        host.vault_relay.stop(true);
    }

    /// The editor's link drops: the relay stops listening at once (the server process may
    /// stay a while longer to stop its other services), and a relayed connection ends.
    #[test]
    fn the_listener_closes_when_the_link_drops() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let editor = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (server, _) = l.accept().unwrap();
        let (host, _shutdown) = Host::for_tests();
        let link = Link::start(server.try_clone().unwrap(), server, host.handler(), LinkOptions::default()).unwrap();
        host.set_link(link.clone());
        let _peer = Link::start(editor.try_clone().unwrap(), editor.try_clone().unwrap(), Arc::new(Editor), LinkOptions::default()).unwrap();
        let port = match listen(&host, &link, &msg::VaultRelayListen { id: 1, on: true }) {
            Msg::VaultRelayListening(a) => a.port,
            other => panic!("{other:?}"),
        };
        assert_eq!(host.vault_relay.port(), Some(port));
        let mut agent = TcpStream::connect(("127.0.0.1", port)).unwrap();
        agent.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let t = Instant::now();
        while lock(&host.vault_relay.on).as_ref().is_none_or(|l| lock(&l.conns).is_empty()) {
            assert!(t.elapsed() < Duration::from_secs(10), "the connection is relayed");
            std::thread::yield_now();
        }
        // the link drops (the editor is gone)
        editor.shutdown(Shutdown::Both).unwrap();
        let t = Instant::now();
        while !link.is_closed() {
            assert!(t.elapsed() < Duration::from_secs(10), "the link sees the drop");
            std::thread::yield_now();
        }
        // `is_closed` is set just before the close handler runs: wait for it (bounded)
        let t = Instant::now();
        while host.vault_relay.port().is_some() {
            assert!(t.elapsed() < Duration::from_secs(5), "no port for the launch guard any more");
            std::thread::yield_now();
        }
        let t = Instant::now();
        loop {
            match TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), Duration::from_millis(500)) {
                Err(e) if e.kind() == ErrorKind::ConnectionRefused => break,
                _ => assert!(t.elapsed() < Duration::from_secs(5), "the relay still listens on {port} after the link dropped"),
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // the relayed connection ended too: EOF or a reset, never the read deadline
        // (`Err(_)` also accepted the timeout)
        assert!(closed(&mut agent), "the relayed connection is closed");
        let _ = CONTROL;
    }

    /// Another user's connection (the owner lookup hooked to "another user"; and on Linux
    /// one whose user cannot be told) is closed before a channel opens and takes no slot.
    #[test]
    fn a_refused_user_takes_no_slot_and_opens_no_channel() {
        // elsewhere than Linux a user that cannot be told is relayed (and counted)
        for o in [Owner::Other].into_iter().chain(cfg!(target_os = "linux").then_some(Owner::Unknown)) {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let editor = TcpStream::connect(l.local_addr().unwrap()).unwrap();
            let (server, _) = l.accept().unwrap();
            let (host, _shutdown) = Host::for_tests();
            let link = Link::start(server.try_clone().unwrap(), server, host.handler(), LinkOptions::default()).unwrap();
            host.set_link(link.clone());
            let _peer = Link::start(editor.try_clone().unwrap(), editor, Arc::new(Editor), LinkOptions::default()).unwrap();
            host.vault_relay.test_owner(Some(o));
            let port = match listen(&host, &link, &msg::VaultRelayListen { id: 1, on: true }) {
                Msg::VaultRelayListening(a) => a.port,
                other => panic!("{other:?}"),
            };
            let mut socks = Vec::new();
            for _ in 0..(MAX_CONNECTIONS + 2) {
                let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
                s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                let mut b = [0u8; 4];
                let closed = matches!(s.read(&mut b), Ok(0) | Err(_));
                assert!(closed, "{o:?}: closed with nothing relayed");
                socks.push(s);
            }
            let a = match listen(&host, &link, &msg::VaultRelayListen { id: 2, on: true }) {
                Msg::VaultRelayListening(a) => a,
                other => panic!("{other:?}"),
            };
            let want = u64::try_from(MAX_CONNECTIONS + 2).unwrap();
            match o {
                Owner::Other => assert_eq!((a.other, a.unknown, a.busy), (want, 0, 0)),
                _ => assert_eq!((a.other, a.unknown, a.busy), (0, want, 0)),
            }
            assert!(lock(&host.vault_relay.on).as_ref().is_some_and(|l| lock(&l.conns).is_empty()), "no slot taken");
            host.vault_relay.stop(true);
        }
    }
}
