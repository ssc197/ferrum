//! The editor's half of the Vault relay (protocol 17, capability `vault-relay`):
//! the server listens on a loopback port of its
//! host and opens one channel per accepted connection; here each such channel becomes a
//! [`VaultRelayStream`] (bytes both ways, `Read` + `Write`) for the editor's Vault endpoint,
//! which reads it as it reads a local connection.
//!
//! Order of use (the editor, off the UI thread where it blocks):
//!
//! 1. [`Connection::vault_relay_accept`]: from now on accepted connections arrive on the
//!    returned receiver (the waker runs after each). Without it, or once the receiver is
//!    dropped, every relay channel the server opens is closed at once: a server cannot push a
//!    stream to an editor that did not ask for one.
//! 2. [`Connection::vault_relay_listen`] (`true`): the server listens; the answer carries its
//!    port, the one the agents' address names (and the only one the server's launch guard
//!    lets through).
//! 3. [`Connection::vault_relay_listen`] (`false`) when no chat of the window has an address:
//!    the listener and every relayed connection close. The link's end closes them too.
//!
//! **Vault terminals** (protocol 24, capability `vault-terminals`) use the same streams, on
//! channels of another kind: the server names the terminal whose program connected, and the
//! stream goes to that terminal's receiver only ([`RemoteTermVault`]), never to the agents'
//! above, nor an agent's to a terminal's. One of a terminal that has none (its address is over,
//! its channel closed, never a Vault terminal) is closed at once.
//!
//! Nothing here logs, keeps or parses a relayed byte; [`VaultRelayStream`]'s `Debug` prints
//! its channel only.
//!
//! No panic site: a stream is read and written on the editor's handler threads, and the app's
//! release build aborts on a panic.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::arithmetic_side_effects))]

use crate::Waker;
use crate::conn::{Conn, Connection, Sink, lock};
use ferrum_remote_proto::Link;
use ferrum_remote_proto::frame::{DEFAULT_WINDOW, MAX_FRAME_PAYLOAD};
use ferrum_remote_proto::msg::{self, Msg, code};
use ferrum_remote_proto::version::CAP_VAULT_RELAY;
use ferrum_remote_proto::wire::Opaque;
use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Most bytes per relayed message (as the server's).
pub const CHUNK: usize = 32 * 1024;

/// The relay's state as the server answered `VaultRelayListen`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VaultRelayState {
    /// The loopback port on the remote host (`None`: not listening).
    pub port: Option<u16>,
    /// Accepted connections closed with nothing relayed: another user's; one whose user the
    /// server could not tell (Linux); over the server's limit of connections at once.
    pub other: u64,
    pub unknown: u64,
    pub busy: u64,
}

impl VaultRelayState {
    /// The state in an answer to `VaultRelayListen` (`None`: an error or another message).
    pub fn of(m: &Msg) -> Option<VaultRelayState> {
        match m {
            Msg::VaultRelayListening(a) => Some(VaultRelayState { port: (a.port != 0).then_some(a.port), other: a.other, unknown: a.unknown, busy: a.busy }),
            _ => None,
        }
    }
}

/// Streams the server opened that wait for the editor's thread to take them: one more is
/// closed at once and counted ([`Connection::vault_relay_overflow`]; each may hold up to
/// [`MAX_HELD`]).
pub const MAX_WAITING: usize = 16;

/// Where accepted relay streams go (set by [`Connection::vault_relay_accept`]).
pub(crate) type Acceptor = (crossbeam_channel::Sender<VaultRelayStream>, Waker);

/// One connection of a Vault terminal's program, and the port of the host it came in on.
pub type TermStream = (VaultRelayStream, u16);

/// Where one Vault terminal's connections go.
pub(crate) type TermAcceptor = crossbeam_channel::Sender<TermStream>;

/// The Vault address of a remote terminal ([`crate::RemoteTerminalConfig::vault`]).
#[derive(Clone)]
pub struct RemoteTermVault {
    /// Names the terminal in its address; no key, and only this terminal's.
    pub token: String,
    /// The variables that hold the address, each with the path after the token (empty, or
    /// starting with `/`): only the server knows the port.
    pub names: Vec<(String, String)>,
    /// Takes the connections of the terminal's programs. Every sender is gone, and the
    /// receiver ends, when the address is over or the terminal's channel or connection ended.
    pub streams: crossbeam_channel::Sender<TermStream>,
}

impl std::fmt::Debug for RemoteTermVault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteTermVault").field("names", &self.names).finish_non_exhaustive()
    }
}

/// Ends a terminal's Vault address and leaves the terminal running
/// ([`crate::RemoteTerminal::vault_closer`]). It does not keep the connection.
#[derive(Clone)]
pub struct VaultTermCloser {
    pub(crate) conn: std::sync::Weak<Conn>,
    pub(crate) chan: u32,
}

impl VaultTermCloser {
    /// From now on no connection of the terminal is taken, and the server relays none (it keeps
    /// the port until the shell ends). Streams already taken are the caller's to end. Once the
    /// terminal or the connection ended it does nothing.
    pub fn close(&self) {
        let Some(c) = self.conn.upgrade() else { return };
        if lock(&c.term_accept).remove(&self.chan).is_some()
            && let Some(l) = (Connection { inner: c }).link()
        {
            l.send(self.chan, &Msg::TermVaultEnd(msg::TermVaultEnd {}));
        }
    }
}

impl Connection {
    /// Take the relay's accepted connections from now on (replacing an earlier receiver).
    /// `waker` runs after each stream is queued.
    pub fn vault_relay_accept(&self, waker: Waker) -> crossbeam_channel::Receiver<VaultRelayStream> {
        let (tx, rx) = crossbeam_channel::unbounded();
        *lock(&self.inner.relay_accept) = Some((tx, waker));
        rx
    }

    /// Relay channels closed at once because [`MAX_WAITING`] streams were waiting.
    pub fn vault_relay_overflow(&self) -> u64 {
        self.inner.relay_overflow.load(Ordering::SeqCst)
    }

    /// Stop taking them: a relay channel the server opens from now on is closed at once.
    pub fn vault_relay_refuse(&self) {
        *lock(&self.inner.relay_accept) = None;
    }

    /// Ask the server to listen (`on`) or to stop: a control request whose answer arrives as
    /// [`crate::ConnEvent::Reply`] ([`VaultRelayState::of`] reads it). `None`: the server does
    /// not have `vault-relay` (an older server: reconnect to update), nothing was sent.
    pub fn vault_relay_listen(&self, on: bool) -> Option<u64> {
        if !self.server_has(CAP_VAULT_RELAY) {
            return None;
        }
        let id = self.next_id();
        Some(self.request(id, Msg::VaultRelayListen(msg::VaultRelayListen { id, on })))
    }

    /// [`Connection::vault_relay_listen`], blocking (never on the UI thread). `Err`: why not
    /// (no capability, an error, no answer in time).
    pub fn vault_relay_listen_blocking(&self, on: bool, timeout: Duration) -> Result<VaultRelayState, String> {
        if !self.server_has(CAP_VAULT_RELAY) {
            return Err("this server cannot relay the Vault address; reconnect to update the server".into());
        }
        let id = self.next_id();
        let a = self.call_blocking(id, Msg::VaultRelayListen(msg::VaultRelayListen { id, on }), timeout);
        match (&a, VaultRelayState::of(&a)) {
            (_, Some(s)) => Ok(s),
            (Msg::Error(e), None) => Err(e.message.clone()),
            (other, None) => Err(format!("unexpected answer {}", other.name())),
        }
    }
}

impl Conn {
    /// The server opened relay channel `chan`: a stream for the acceptor, or closed at once.
    /// Runs on the link's reader thread: it only queues.
    pub(crate) fn open_vault_relay(self: &Arc<Conn>, link: &Link, chan: u32, size: u32) {
        link.consumed(chan, size);
        let acceptor = lock(&self.relay_accept).clone();
        let Some((tx, waker)) = acceptor else {
            refuse(link, chan);
            return;
        };
        if tx.len() >= MAX_WAITING {
            self.relay_overflow.fetch_add(1, Ordering::SeqCst);
            refuse(link, chan);
            return;
        }
        if tx.send(self.stream(link, chan)).is_err() {
            // the receiver is gone: the stream's drop closed the channel
            *lock(&self.relay_accept) = None;
            return;
        }
        waker();
    }

    /// The server opened relay channel `chan` for a program of a Vault terminal: a stream for
    /// that terminal's receiver, or closed at once. On the link's reader thread, as above.
    pub(crate) fn open_term_relay(self: &Arc<Conn>, link: &Link, chan: u32, o: &msg::OpenVaultTermRelay, size: u32) {
        link.consumed(chan, size);
        let Some(tx) = lock(&self.term_accept).get(&o.terminal).cloned() else {
            refuse(link, chan);
            return;
        };
        if tx.len() >= MAX_WAITING {
            refuse(link, chan);
            return;
        }
        if tx.send((self.stream(link, chan), o.port)).is_err() {
            // the receiver is gone: the stream's drop closed the channel
            lock(&self.term_accept).remove(&o.terminal);
        }
    }

    fn stream(self: &Arc<Conn>, link: &Link, chan: u32) -> VaultRelayStream {
        let st = Arc::new(St { m: Mutex::new(Q::default()), cv: Condvar::new(), link: link.clone(), chan, conn: Connection { inner: self.clone() }, closed: AtomicBool::new(false) });
        lock(&self.sinks).insert(chan, st.clone());
        VaultRelayStream { st, cur: Vec::new(), pos: 0, read_timeout: None, write_timeout: None }
    }
}

fn refuse(link: &Link, chan: u32) {
    link.send(chan, &Msg::Close(msg::Close {}));
    link.forget(chan);
}

/// Most bytes a stream holds unread (the chunks queued and the one being read): the window
/// the link gave the server, plus one frame (a sender may start a frame while any credit is
/// left). An honest server never passes it; one that does gets the
/// stream closed (the link's reader does not check a peer's
/// credit, so the relay stream bounds its own queue).
/// It assumes the relay channel's receive window is the link's default: if that window is
/// ever raised (`set_recv_window`), this bound must follow it.
pub const MAX_HELD: usize = DEFAULT_WINDOW as usize + MAX_FRAME_PAYLOAD;

#[derive(Default)]
struct Q {
    /// Chunks received and not read yet, each with the credit it holds.
    data: VecDeque<(Vec<u8>, u32)>,
    /// The credit of all of `data` and of the chunk the stream is reading.
    held: usize,
    /// Credit of the chunk the stream is reading, returned once it has been read completely.
    owed: u32,
    /// The server's side ended (its socket's EOF): reads return 0 after the data.
    eof: bool,
    /// The channel or the connection ended (why).
    gone: Option<String>,
    /// This side's write side ended (`VaultRelayEof` sent).
    wrote_eof: bool,
}

struct St {
    m: Mutex<Q>,
    cv: Condvar,
    link: Link,
    chan: u32,
    conn: Connection,
    /// This side closed the channel.
    closed: AtomicBool,
}

impl St {
    /// Give back the credit of `n` bytes (before the channel is forgotten: after it, the
    /// link no longer grants any).
    fn consume(&self, mut n: usize) {
        while n > 0 {
            let part = u32::try_from(n).unwrap_or(u32::MAX);
            self.link.consumed(self.chan, part);
            n = n.saturating_sub(part as usize);
        }
    }

    /// The credit of the chunk just read completely.
    fn give_back(&self) {
        let mut q = lock(&self.m);
        let owed = std::mem::take(&mut q.owed);
        q.held = q.held.saturating_sub(owed as usize);
        if !self.closed.load(Ordering::SeqCst) {
            self.consume(owed as usize);
        }
    }

    /// End the channel from this side. Every unread chunk's credit, and the reading chunk's,
    /// goes back first, so the server's queue drains whatever its side does. `abort` (the server ended it, it passed its window, or a closer from another
    /// thread): what this side queued and the server has not taken is dropped, and a write
    /// waiting on the full window returns (a handler writing to an agent
    /// that does not read is never pinned); a late `Close` on an id the server already forgot
    /// is dropped there. Otherwise (the stream dropped after its answer) what was written is
    /// still sent, then the `Close`.
    fn close(&self, abort: bool) {
        let mut q = lock(&self.m);
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        q.data.clear();
        let back = std::mem::take(&mut q.held);
        q.owed = 0;
        self.consume(back);
        drop(q);
        if abort {
            self.link.end_channel(self.chan, &Msg::Close(msg::Close {}));
        } else {
            self.link.send(self.chan, &Msg::Close(msg::Close {}));
        }
        self.conn.unregister(self.chan);
        self.cv.notify_all();
    }
}

impl Sink for St {
    fn deliver(&self, link: &Link, chan: u32, m: Msg, size: u32) {
        let mut q = lock(&self.m);
        let mut give_back = size;
        let mut over = false;
        match m {
            Msg::VaultRelayData(d) if !self.closed.load(Ordering::SeqCst) => {
                q.data.push_back((d.data.0, size));
                q.held = q.held.saturating_add(size as usize);
                give_back = 0;
                if q.held > MAX_HELD {
                    over = true;
                    if q.gone.is_none() {
                        q.gone = Some("the server sent more than its window; the relayed connection was closed".into());
                    }
                }
            }
            Msg::VaultRelayEof(_) => q.eof = true,
            Msg::ChannelError(e) if q.gone.is_none() => q.gone = Some(e.message),
            Msg::Closed(c) if q.gone.is_none() => q.gone = Some(format!("closed by the server: {}", c.reason)),
            _ => {}
        }
        let ended = q.gone.is_some();
        drop(q);
        if give_back > 0 {
            link.consumed(chan, give_back);
        }
        if over || ended {
            // past its window, or the server ended the channel: nothing more goes out
            self.close(true);
        }
        self.cv.notify_all();
    }

    fn disconnect(&self, reason: &str) {
        let mut q = lock(&self.m);
        if q.gone.is_none() {
            q.gone = Some(reason.to_string());
        }
        drop(q);
        self.cv.notify_all();
    }
}

/// One connection accepted by the server's relay: its bytes both ways. `read` blocks (up to
/// the read timeout, then `TimedOut`) and returns 0 once the server's side ended; `write`
/// fails with `BrokenPipe` once the channel ended. Dropping it closes the channel (the
/// server closes the socket), giving back the credit of whatever was not read.
pub struct VaultRelayStream {
    st: Arc<St>,
    cur: Vec<u8>,
    pos: usize,
    read_timeout: Option<Duration>,
    /// How long a write may wait on a full window (`None`: no limit).
    write_timeout: Option<Duration>,
}

impl std::fmt::Debug for VaultRelayStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultRelayStream").field("chan", &self.st.chan).finish_non_exhaustive()
    }
}

/// Ends a [`VaultRelayStream`] from another thread (a blocked read returns at once).
#[derive(Clone)]
pub struct VaultRelayCloser {
    st: Arc<St>,
}

impl VaultRelayCloser {
    pub fn close(&self) {
        self.st.close(true);
    }
}

/// [`VaultRelayStream::watch`].
pub struct VaultRelayWatch {
    st: Arc<St>,
    /// The agent's side had sent more already: bytes after the request in the chunk the reader
    /// took ([`VaultRelayStream`]'s current chunk, not in the queue). [`VaultRelayWatch::wait`]
    /// returns at once, as a socket's watcher reads such a byte at once (the same rule on both doors, fail closed).
    early: bool,
}

impl std::fmt::Debug for VaultRelayWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultRelayWatch").field("chan", &self.st.chan).finish_non_exhaustive()
    }
}

impl VaultRelayWatch {
    /// Blocks, with no deadline and no timer, until the agent's side sent bytes or ended, the
    /// channel ended, or this side closed. It wakes only when a message of this channel arrives
    /// or the stream ends (the condition variable every delivery notifies).
    pub fn wait(&self) {
        if self.early {
            return;
        }
        let mut q = lock(&self.st.m);
        while q.data.is_empty() && !q.eof && q.gone.is_none() && !self.st.closed.load(Ordering::SeqCst) {
            q = self.st.cv.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl VaultRelayStream {
    /// The next reads wait at most `d` (`None`: no limit) before failing with `TimedOut`.
    pub fn set_read_timeout(&mut self, d: Option<Duration>) {
        self.read_timeout = d;
    }

    /// The next writes wait at most `d` on a full window (`None`: no limit); one that runs out
    /// fails with `TimedOut` and ends the channel (a server that
    /// neither gives credit nor ends the channel cannot hold a writer for ever).
    pub fn set_write_timeout(&mut self, d: Option<Duration>) {
        self.write_timeout = d;
    }

    /// No more bytes from this side: the server shuts its socket's write side (the agent's
    /// client reads EOF). Reading goes on.
    pub fn shutdown_write(&mut self) {
        let mut q = lock(&self.st.m);
        if q.wrote_eof || q.gone.is_some() || self.st.closed.load(Ordering::SeqCst) {
            return;
        }
        q.wrote_eof = true;
        drop(q);
        self.st.link.send(self.st.chan, &Msg::VaultRelayEof(msg::VaultRelayEof {}));
    }

    pub fn closer(&self) -> VaultRelayCloser {
        VaultRelayCloser { st: self.st.clone() }
    }

    /// A watch of this stream's other side (a request held on a card): its
    /// [`VaultRelayWatch::wait`] returns once the agent's client sent more bytes or closed, the
    /// channel ended, or this side closed. Nothing is read through it. Bytes already here that
    /// the stream has not read (the rest of its current chunk) count as sent: its `wait` returns
    /// at once.
    pub fn watch(&self) -> VaultRelayWatch {
        VaultRelayWatch { st: self.st.clone(), early: self.pos < self.cur.len() }
    }

    /// The stream ends after its answer: what was written is still sent, then the channel closes
    /// (as when it is dropped); a [`VaultRelayWatch::wait`] returns.
    pub fn end(&mut self) {
        self.st.close(false);
    }

    /// Why the channel ended, if it did (closed by the server, the connection lost).
    pub fn gone(&self) -> Option<String> {
        lock(&self.st.m).gone.clone()
    }
}

impl io::Read for VaultRelayStream {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.pos >= self.cur.len() {
            self.st.give_back();
            let end = self.read_timeout.and_then(|d| Instant::now().checked_add(d));
            let mut q = lock(&self.st.m);
            loop {
                if self.st.closed.load(Ordering::SeqCst) && q.data.is_empty() {
                    return Ok(0);
                }
                if let Some((b, size)) = q.data.pop_front() {
                    self.cur = b;
                    self.pos = 0;
                    q.owed = size;
                    break;
                }
                if q.eof || q.gone.is_some() {
                    return Ok(0);
                }
                q = match end {
                    Some(t) => {
                        let left = t.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            return Err(io::Error::from(io::ErrorKind::TimedOut));
                        }
                        self.st.cv.wait_timeout(q, left).map(|r| r.0).unwrap_or_else(|e| e.into_inner().0)
                    }
                    None => self.st.cv.wait(q).unwrap_or_else(|e| e.into_inner()),
                };
            }
        }
        let rest = self.cur.get(self.pos..).unwrap_or_default();
        let n = out.len().min(rest.len());
        if let (Some(o), Some(r)) = (out.get_mut(..n), rest.get(..n)) {
            o.copy_from_slice(r);
        }
        self.pos = self.pos.saturating_add(n);
        if self.pos >= self.cur.len() {
            self.st.give_back();
        }
        Ok(n)
    }
}

impl io::Write for VaultRelayStream {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let n = data.len().min(CHUNK);
        if n == 0 {
            return Ok(0);
        }
        {
            let q = lock(&self.st.m);
            if q.gone.is_some() || q.wrote_eof || self.st.closed.load(Ordering::SeqCst) {
                return Err(io::Error::from(io::ErrorKind::BrokenPipe));
            }
        }
        // bounded: waits while one window of this channel is unsent (the agent's client is
        // not reading), at most until the write deadline
        let m = Msg::VaultRelayData(msg::VaultRelayData { data: Opaque(data.get(..n).unwrap_or_default().to_vec()) });
        let sent = match self.write_timeout.and_then(|d| Instant::now().checked_add(d)) {
            Some(deadline) => self.st.link.send_blocking_until(self.st.chan, &m, deadline),
            None => Some(self.st.link.send_blocking(self.st.chan, &m)),
        };
        match sent {
            Some(true) => Ok(n),
            Some(false) => Err(io::Error::from(io::ErrorKind::BrokenPipe)),
            None => {
                // the deadline passed: the channel ends (what is queued is dropped)
                self.st.close(true);
                Err(io::Error::from(io::ErrorKind::TimedOut))
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for VaultRelayStream {
    fn drop(&mut self) {
        self.st.close(false);
    }
}


/// A server error code for a refused relay request (an older server: `UNSUPPORTED`).
pub fn is_unsupported(m: &Msg) -> bool {
    matches!(m, Msg::Error(e) if e.code == code::UNSUPPORTED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_remote_proto::frame::SERVER_CHAN_BIT;
    use ferrum_remote_proto::{Handler, LinkOptions};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    /// The server's side in these tests: records what the editor sent on each channel.
    struct Server(crossbeam_channel::Sender<(u32, Msg)>);
    impl Handler for Server {
        fn message(&self, link: &Link, chan: u32, m: Msg, size: u32) {
            link.consumed(chan, size);
            let _ = self.0.send((chan, m));
        }
        fn closed(&self, _reason: &str) {}
    }

    fn pair() -> (Connection, Link, crossbeam_channel::Receiver<(u32, Msg)>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (s, _) = l.accept().unwrap();
        let (tx, rx) = crossbeam_channel::unbounded();
        let server = Link::start(s.try_clone().unwrap(), s, Arc::new(Server(tx)), LinkOptions::default()).unwrap();
        let conn = Connection::over_stream(c.try_clone().unwrap(), c, Arc::new(|| {}), "t").unwrap();
        (conn, server, rx)
    }

    fn next_on(rx: &crossbeam_channel::Receiver<(u32, Msg)>, chan: u32) -> Msg {
        loop {
            let (c, m) = rx.recv_timeout(Duration::from_secs(10)).expect("a message from the editor");
            if c == chan {
                return m;
            }
        }
    }

    /// A relay channel the editor did not ask for (no acceptor, or the receiver dropped) is
    /// closed at once: a server cannot push a connection into the editor.
    #[test]
    fn a_relay_channel_nobody_asked_for_is_closed() {
        let (conn, server, rx) = pair();
        let chan = SERVER_CHAN_BIT | 1;
        server.send(chan, &Msg::OpenVaultRelay(msg::OpenVaultRelay {}));
        server.send(chan, &Msg::VaultRelayData(msg::VaultRelayData { data: Opaque(b"x".to_vec()) }));
        assert!(matches!(next_on(&rx, chan), Msg::Close(_)));
        let streams = conn.vault_relay_accept(Arc::new(|| {}));
        drop(streams);
        let chan = SERVER_CHAN_BIT | 2;
        server.send(chan, &Msg::OpenVaultRelay(msg::OpenVaultRelay {}));
        assert!(matches!(next_on(&rx, chan), Msg::Close(_)));
        // a channel of the client's own id space is never taken for one
        server.send(3, &Msg::OpenVaultRelay(msg::OpenVaultRelay {}));
        assert!(lock(&conn.inner.sinks).is_empty());
    }

    /// A Vault terminal's connection goes to that terminal's receiver only: not to the agents',
    /// not once its address is over, not once its channel closed; and an agent's never to it.
    #[test]
    fn a_terminal_s_connections_reach_only_that_terminal() {
        let (conn, server, rx) = pair();
        let agents = conn.vault_relay_accept(Arc::new(|| {}));
        let open = |name: &str| {
            let (tx, streams) = crossbeam_channel::unbounded();
            let c = crate::conn::Chan::open_vault_terminal(&conn, Msg::OpenFs(msg::OpenFs {}), Arc::new(|| {}), tx);
            assert!(matches!(next_on(&rx, c.id), Msg::OpenFs(_)), "{name}");
            (c, streams)
        };
        let ((a, for_a), (b, for_b)) = (open("a"), open("b"));
        let mut n = 0;
        let mut call = |m: Msg| {
            n += 1;
            server.send(SERVER_CHAN_BIT | n, &m);
            SERVER_CHAN_BIT | n
        };
        let to = |t: u32| Msg::OpenVaultTermRelay(msg::OpenVaultTermRelay { terminal: t, port: 4242 });
        call(to(b.id));
        assert_eq!(for_b.recv_timeout(Duration::from_secs(10)).unwrap().1, 4242);
        call(Msg::OpenVaultRelay(msg::OpenVaultRelay {}));
        agents.recv_timeout(Duration::from_secs(10)).unwrap();
        // a terminal nobody opened
        assert!(matches!(next_on(&rx, call(to(99))), Msg::Close(_)));
        // the address of `b` is over: its terminal stays, its connections do not come
        let closer = VaultTermCloser { conn: Arc::downgrade(&conn.inner), chan: b.id };
        closer.close();
        assert!(matches!(next_on(&rx, b.id), Msg::TermVaultEnd(_)));
        assert!(matches!(next_on(&rx, call(to(b.id))), Msg::Close(_)));
        // the channel of `a` closes: so does its door, and its closer says nothing any more
        let closer = VaultTermCloser { conn: Arc::downgrade(&conn.inner), chan: a.id };
        let id = a.id;
        drop(a);
        assert!(matches!(next_on(&rx, id), Msg::Close(_)));
        closer.close();
        assert!(matches!(next_on(&rx, call(to(id))), Msg::Close(_)));
        assert!(for_a.try_recv().is_err() && for_b.try_recv().is_err() && agents.try_recv().is_err());
        assert!(!rx.try_iter().any(|(c, _)| c == id), "nothing on the closed channel");
    }

    /// A stream dropped with more than a window unread gives
    /// back the credit of every chunk it did not read, so the server's queue drains (and its
    /// sender, blocked on a full window, is not left waiting for ever).
    #[test]
    fn a_dropped_stream_gives_back_the_credit_of_what_it_did_not_read() {
        let (conn, server, _rx) = pair();
        let streams = conn.vault_relay_accept(Arc::new(|| {}));
        let chan = SERVER_CHAN_BIT | 3;
        server.send(chan, &Msg::OpenVaultRelay(msg::OpenVaultRelay {}));
        for _ in 0..96 {
            server.send(chan, &Msg::VaultRelayData(msg::VaultRelayData { data: Opaque(vec![1u8; CHUNK]) }));
        }
        let mut s = streams.recv_timeout(Duration::from_secs(10)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10)));
        let mut b = [0u8; 100];
        s.read_exact(&mut b).unwrap();
        // the window is really full: nothing more arrives (credit still in flight must not let the server drain it)
        let end = Instant::now() + Duration::from_secs(10);
        let mut last = (0, 0);
        loop {
            std::thread::sleep(Duration::from_millis(100));
            let now = (lock(&s.st.m).data.len(), server.queued(chan));
            if now == last && now.0 >= 30 {
                break;
            }
            assert!(Instant::now() < end, "the window fills ({now:?})");
            last = now;
        }
        assert!(server.queued(chan) > 0);
        drop(s);
        let end = Instant::now() + Duration::from_secs(10);
        while server.queued(chan) > 0 {
            assert!(Instant::now() < end, "the server's queue drains once the stream is dropped ({} bytes left)", server.queued(chan));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A server that sends past the window it was given gets the
    /// stream closed; what it queues here stays bounded.
    #[test]
    fn a_server_past_its_window_gets_the_stream_closed() {
        use ferrum_remote_proto::frame::{FLAG_FIN, KIND_DATA, PREAMBLE, frame};
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (mut raw, _) = l.accept().unwrap();
        let conn = Connection::over_stream(c.try_clone().unwrap(), c, Arc::new(|| {}), "t").unwrap();
        let streams = conn.vault_relay_accept(Arc::new(|| {}));
        // the hostile server: no credit is ever looked at
        let mut d = raw.try_clone().unwrap();
        std::thread::spawn(move || {
            let mut sink = [0u8; 4096];
            while matches!(d.read(&mut sink), Ok(n) if n > 0) {}
        });
        let chan = SERVER_CHAN_BIT | 5;
        raw.write_all(&PREAMBLE).unwrap();
        raw.write_all(&frame(chan, KIND_DATA, FLAG_FIN, &Msg::OpenVaultRelay(msg::OpenVaultRelay {}).encode())).unwrap();
        let s = streams.recv_timeout(Duration::from_secs(10)).unwrap();
        let chunk = Msg::VaultRelayData(msg::VaultRelayData { data: Opaque(vec![2u8; 60 * 1024]) }).encode();
        for _ in 0..48 {
            if raw.write_all(&frame(chan, KIND_DATA, FLAG_FIN, &chunk)).is_err() {
                break;
            }
        }
        let end = Instant::now() + Duration::from_secs(10);
        while s.gone().is_none() {
            assert!(Instant::now() < end, "the stream is closed when the server passes its window");
            std::thread::sleep(Duration::from_millis(5));
        }
        let q = lock(&s.st.m);
        let held: usize = q.data.iter().map(|(b, _)| b.len()).sum();
        assert!(held <= MAX_HELD, "{held} bytes held");
    }

    /// The server's side in [`a_writer_blocked_on_a_full_window_returns_when_the_stream_ends`]:
    /// takes nothing of what the editor writes (its window fills).
    struct Hoarder(crossbeam_channel::Sender<(u32, Msg)>);
    impl Handler for Hoarder {
        fn message(&self, link: &Link, chan: u32, m: Msg, size: u32) {
            if !matches!(m, Msg::VaultRelayData(_)) {
                link.consumed(chan, size);
            }
            let _ = self.0.send((chan, m));
        }
        fn closed(&self, _reason: &str) {}
    }

    /// The editor's handler writes an answer to an agent that does not read
    /// it; once the channel ends (the server's `Closed` after its own write deadline, or this
    /// side's close from another thread), the write blocked on the full window returns, so a
    /// handler (and one of the endpoint's slots) is never pinned for ever.
    #[test]
    fn a_writer_blocked_on_a_full_window_returns_when_the_stream_ends() {
        for by_server in [true, false] {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
            let (s, _) = l.accept().unwrap();
            let (tx, rx) = crossbeam_channel::unbounded();
            let server = Link::start(s.try_clone().unwrap(), s, Arc::new(Hoarder(tx)), LinkOptions::default()).unwrap();
            let conn = Connection::over_stream(c.try_clone().unwrap(), c, Arc::new(|| {}), "t").unwrap();
            let streams = conn.vault_relay_accept(Arc::new(|| {}));
            let chan = SERVER_CHAN_BIT | 9;
            server.send(chan, &Msg::OpenVaultRelay(msg::OpenVaultRelay {}));
            let mut st = streams.recv_timeout(Duration::from_secs(10)).unwrap();
            let closer = st.closer();
            let (done_tx, done) = crossbeam_channel::bounded(1);
            let writer = std::thread::spawn(move || {
                let chunk = vec![3u8; CHUNK];
                let mut sent = 0usize;
                let end = loop {
                    match st.write(&chunk) {
                        Ok(n) => sent += n,
                        Err(e) => break e.kind(),
                    }
                };
                let _ = done_tx.send((sent, end));
            });
            // the window is full: the writer waits
            let mut seen = 0usize;
            while seen < DEFAULT_WINDOW as usize {
                if let Ok((_, Msg::VaultRelayData(d))) = rx.recv_timeout(Duration::from_secs(10)) {
                    seen += d.data.0.len();
                }
            }
            assert!(done.recv_timeout(Duration::from_millis(300)).is_err(), "the writer is blocked on the full window");
            if by_server {
                server.send(chan, &Msg::Closed(msg::Closed { reason: "the agent did not read".into() }));
            } else {
                closer.close();
            }
            let (sent, end) = done.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| panic!("the blocked write returned (closed by the server: {by_server})"));
            assert_eq!(end, io::ErrorKind::BrokenPipe);
            assert!(sent >= DEFAULT_WINDOW as usize, "{sent}");
            writer.join().unwrap();
        }
    }

    /// A server that neither gives credit nor ends the channel
    /// cannot hold a writer for ever: the write gives up at the stream's write deadline (a wait
    /// armed only while it is blocked), and the channel is ended.
    #[test]
    fn a_write_blocked_by_a_server_that_gives_no_credit_ends_at_the_write_deadline() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (s, _) = l.accept().unwrap();
        let (tx, rx) = crossbeam_channel::unbounded();
        let server = Link::start(s.try_clone().unwrap(), s, Arc::new(Hoarder(tx)), LinkOptions::default()).unwrap();
        let conn = Connection::over_stream(c.try_clone().unwrap(), c, Arc::new(|| {}), "t").unwrap();
        let streams = conn.vault_relay_accept(Arc::new(|| {}));
        let chan = SERVER_CHAN_BIT | 11;
        server.send(chan, &Msg::OpenVaultRelay(msg::OpenVaultRelay {}));
        let mut st = streams.recv_timeout(Duration::from_secs(10)).unwrap();
        st.set_write_timeout(Some(Duration::from_millis(400)));
        let started = Instant::now();
        let chunk = vec![4u8; CHUNK];
        let end = loop {
            match st.write(&chunk) {
                Ok(n) => assert!(n > 0 && started.elapsed() < Duration::from_secs(10), "the writes never blocked"),
                Err(e) => break e.kind(),
            }
        };
        assert_eq!(end, io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        assert_eq!(st.write(b"x").unwrap_err().kind(), io::ErrorKind::BrokenPipe, "the channel ended");
        // what was queued for the server is dropped (only the `Close`, and the rest of a message
        // partly written, wait for credit it never gives)
        let queued = conn.link().unwrap().queued(chan);
        assert!(queued < 2 * CHUNK, "{queued} bytes still queued");
        drop(rx);
    }

    /// At most `MAX_WAITING` streams wait for the editor's
    /// thread; a channel opened beyond them is closed at once and counted.
    #[test]
    fn a_relay_channel_beyond_the_waiting_bound_is_closed() {
        let (conn, server, rx) = pair();
        let streams = conn.vault_relay_accept(Arc::new(|| {}));
        for n in 0..(MAX_WAITING as u32 + 4) {
            server.send(SERVER_CHAN_BIT | (100 + n), &Msg::OpenVaultRelay(msg::OpenVaultRelay {}));
        }
        let mut closed = 0;
        while closed < 4 {
            match rx.recv_timeout(Duration::from_secs(10)) {
                Ok((_, Msg::Close(_))) => closed += 1,
                Ok(_) => {}
                Err(_) => panic!("{closed} of 4 channels closed"),
            }
        }
        assert_eq!(streams.len(), MAX_WAITING);
        assert_eq!(conn.vault_relay_overflow(), 4);
        // taken by the editor: room again
        drop(streams.recv().unwrap());
        server.send(SERVER_CHAN_BIT | 200, &Msg::OpenVaultRelay(msg::OpenVaultRelay {}));
        let end = Instant::now() + Duration::from_secs(10);
        while streams.len() < MAX_WAITING {
            assert!(Instant::now() < end, "the new channel was taken");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(conn.vault_relay_overflow(), 4);
    }

    /// Bytes after the request that came in the chunk the reader
    /// already took count as "the agent's side sent more" (gone), as on a socket: the watch made
    /// after the request was read returns at once. Without them it waits until the next message.
    #[test]
    fn a_watch_sees_bytes_left_in_the_current_chunk() {
        let (conn, server, _rx) = pair();
        let streams = conn.vault_relay_accept(Arc::new(|| {}));
        let chan = SERVER_CHAN_BIT | 9;
        server.send(chan, &Msg::OpenVaultRelay(msg::OpenVaultRelay {}));
        let mut s = streams.recv_timeout(Duration::from_secs(10)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10)));
        let waited = |w: VaultRelayWatch| {
            let (tx, rx) = crossbeam_channel::bounded(1);
            std::thread::spawn(move || {
                w.wait();
                let _ = tx.send(());
            });
            rx.recv_timeout(Duration::from_millis(500)).is_ok()
        };
        // the request alone, read whole: the watch waits
        server.send(chan, &Msg::VaultRelayData(msg::VaultRelayData { data: Opaque(b"req".to_vec()) }));
        let mut b = [0u8; 3];
        s.read_exact(&mut b).unwrap();
        assert!(!waited(s.watch()), "nothing more was sent: the watch waits");
        // the next request with one byte more in the same chunk: read the request only
        server.send(chan, &Msg::VaultRelayData(msg::VaultRelayData { data: Opaque(b"reqX".to_vec()) }));
        s.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"req");
        assert!(waited(s.watch()), "the byte after the request counts as gone at once");
    }

    /// Bytes both ways, the server's EOF, this side's EOF, the read deadline and the close.
    #[test]
    fn a_relayed_stream_reads_writes_and_ends() {
        let (conn, server, rx) = pair();
        let streams = conn.vault_relay_accept(Arc::new(|| {}));
        let chan = SERVER_CHAN_BIT | 7;
        server.send(chan, &Msg::OpenVaultRelay(msg::OpenVaultRelay {}));
        let mut s = streams.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(!format!("{s:?}").contains("abc"));
        s.set_read_timeout(Some(Duration::from_millis(50)));
        let mut b = [0u8; 8];
        assert_eq!(s.read(&mut b).unwrap_err().kind(), io::ErrorKind::TimedOut);
        s.set_read_timeout(Some(Duration::from_secs(10)));
        server.send(chan, &Msg::VaultRelayData(msg::VaultRelayData { data: Opaque(b"abc".to_vec()) }));
        server.send(chan, &Msg::VaultRelayData(msg::VaultRelayData { data: Opaque(b"def".to_vec()) }));
        server.send(chan, &Msg::VaultRelayEof(msg::VaultRelayEof {}));
        let mut got = Vec::new();
        s.read_to_end(&mut got).unwrap();
        assert_eq!(got, b"abcdef");
        s.write_all(b"xyz").unwrap();
        assert!(matches!(next_on(&rx, chan), Msg::VaultRelayData(d) if d.data.0 == b"xyz"));
        s.shutdown_write();
        assert!(matches!(next_on(&rx, chan), Msg::VaultRelayEof(_)));
        assert_eq!(s.write(b"late").unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        let closer = s.closer();
        closer.close();
        assert!(matches!(next_on(&rx, chan), Msg::Close(_)));
        assert!(lock(&conn.inner.sinks).is_empty(), "forgotten");
        drop(s);
        // the server ends a stream: reads end, writes fail
        let chan = SERVER_CHAN_BIT | 8;
        server.send(chan, &Msg::OpenVaultRelay(msg::OpenVaultRelay {}));
        let mut s = streams.recv_timeout(Duration::from_secs(10)).unwrap();
        server.send(chan, &Msg::Closed(msg::Closed { reason: "closed".into() }));
        assert_eq!(s.read(&mut b).unwrap(), 0);
        assert!(s.gone().is_some());
        assert_eq!(s.write(b"x").unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    }
}
