//! The loopback listener of the local endpoint: one
//! accept thread on `127.0.0.1`, at most [`MAX_CONNECTIONS`] handler threads, per-chat
//! tokens. Built on [`super::http`]. It knows nothing of the vault: an
//! authenticated request goes out as [`Incoming::Request`], and its answer comes back through
//! [`Endpoint::answer`].
//!
//! **Threads**, all blocking, none with a timer:
//!
//! * `vault-endpoint-accept` (one): blocked in `accept`. Idle, it is the only thread and
//!   nothing wakes (`Stats::accept_returns` stays 0). Each accepted connection's user is
//!   checked here first (below); then a connection beyond [`MAX_CONNECTIONS`] is answered
//!   `503` on this thread and closed. Both refusals are written into a fresh socket's empty
//!   send buffer under a [`REFUSE_WRITE_MS`] write deadline, so they cannot stall `accept`.
//! * `vault-endpoint-conn` (one per accepted connection, at most [`MAX_CONNECTIONS`]): the
//!   checks below, then a `recv` for its answer, the write, a bounded linger, the end.
//! * `vault-endpoint-watch` (one per request **held on a card**): started by
//!   the handler when the app calls [`Endpoint::hold`]; blocked in a one-byte read of a
//!   [`Conn::try_clone`] of the connection with **no deadline**. It returns once: when the
//!   client closes (or sends a byte, which no honest client does after its request), and the
//!   request is then reported [`Incoming::Gone`]; or when the answer has been written and the
//!   handler shuts the connection down ([`Conn::shutdown`]). No thread wakes while a card
//!   waits ([`Stats::watch_reads`] counts the read's returns). A watcher is **never joined**:
//!   where a shutdown does not wake a blocked read (Windows, UNVERIFIED), it
//!   outlives its request until the client closes, one parked thread each. [`MAX_HELD`] bounds
//!   them only while their requests are held at once; over time only the clients' closing does
//!   (accepted). `stop` and the drop never wait for it.
//!
//! **Order of checks per connection**: on the accept thread, before the connection
//! takes a slot and before any byte is read, the caller's user
//! ([`ferrum_platform::loopback_peer`]: another user, or on Linux a user that cannot be
//! told, gets [`not_found`] and the close, so another user can never hold one of the
//! [`MAX_CONNECTIONS`] slots) → the slot (`503`) → on the handler, `read_head` (checks 1 to 5
//! and the head's framing; the browser checks among them, so no answer before the token
//! depends on it) → the token (check 6) → `read_body` (the rest of 7) → the request is
//! handed on. Every refusal before the token, and every unknown token, is answered **before
//! any byte of the body is read**; a caller of another user, one whose user cannot be told
//! on Linux, a target of the wrong shape and an unknown token all get the same bytes
//! ([`not_found`]): the 404 is the same for every caller without a valid token.
//!
//! **Tokens**: 32 bytes from the OS random source (`getrandom`, as the vault's own key
//! material), 43 base64url characters, kept only in memory. The table holds each token's
//! SHA-256, never the token; a lookup hashes the presented text and compares it with
//! **every** live entry through a constant-time comparison without an early exit
//! (`Stats::token_compares` counts the comparisons, so a test sees the shape). Failed
//! lookups are counted (`Stats::bad_tokens`) and nothing else: there is no lockout, since a
//! 256-bit token cannot be guessed and a lockout would let any program that finds the port
//! deny the agent.
//!
//! **Sockets**: `std`'s `TcpListener::bind("127.0.0.1:0")`. On Unix `std` sets
//! `SO_REUSEADDR` (it does not let another socket listen on a port in use; `SO_REUSEPORT` is
//! never set) and creates the socket with `SOCK_CLOEXEC`, accepting with `accept4(...,
//! SOCK_CLOEXEC)`; on Windows `std` sets no `SO_REUSEADDR` (it would allow hijacking) and
//! creates the socket with `WSA_FLAG_NO_HANDLE_INHERIT`. Each accepted socket gets a write
//! deadline ([`WRITE_SECS`]: a peer that never reads cannot pin a handler) and `TCP_NODELAY`
//! (the one response is written in one call; nothing to coalesce). Read deadlines are
//! `http`'s. After the response: `shutdown(Write)`, then at most [`LINGER_MS`] and 64 KiB of
//! whatever the peer still sends are read and dropped (so the close is a FIN, not a reset
//! that could destroy the response), then the socket is closed.
//!
//! **Stopping** ([`Endpoint::stop`]): a flag, one self-connect that wakes `accept` (its
//! thread is joined there), then every open connection is shut down both ways (a handler in
//! a socket read or write returns at once) and every waiting request's answer channel is
//! dropped. `stop` returns the handlers' join handles. The self-connect waits at most 2 s; if
//! it fails (no descriptor left, a full backlog), `stop` still returns within that bound,
//! without the accept thread: it keeps the port open until the next connection arrives,
//! which it closes unanswered, and then ends.
//!
//! **Every request handed on must be answered exactly once** ([`Endpoint::answer`]) or
//! ended by [`Endpoint::remove_chat`] or [`Endpoint::stop`] (or by its client, once held): its
//! handler waits for the answer with no bound. A waiting request holds one of the
//! [`MAX_CONNECTIONS`] slots (a paused chat's included) until the app holds it on a card
//! ([`Endpoint::hold`]): a held request leaves the count of 8 and its window's share of
//! [`MAX_RELAYED_PER_DOOR`], so two chats with
//! four cards each never starve the reads. Held requests have bounds of their own: the app's 4 a
//! chat and the service's 64, and here at most [`MAX_HELD`] (one more stays counted).
//!
//! **No panic site.** The app's release build has `panic = "abort"`, so a panic on a handler
//! thread would end Ferrum. The module root (`endpoint/mod.rs`) denies `unwrap`, `expect`,
//! indexing, `panic!` and unchecked arithmetic outside tests; a handler's panic is still
//! caught at the thread's edge and counted (test and `ferrum-server` builds unwind), and its
//! slot is given back by a guard.
//!
//! **Relayed connections**: a remote window's agent
//! reaches this endpoint through `ferrum-server`'s relay, which listens on a loopback port of
//! the remote host and copies each accepted connection's bytes over the window's link. The
//! app hands each such stream to [`Endpoint::serve_stream`] (or [`Streams::serve_stream`], from
//! the thread that takes the link's streams), and it is read by the same handler code:
//!
//! * the expected `Host` is the **remote** listener's `127.0.0.1:<port>`, the one that
//!   window's server reported, never this listener's own port;
//! * no caller's-user check here (the server made it on its host, before it opened the
//!   channel; this machine's `/proc/net/tcp` knows nothing of the stream);
//! * a token works only on its own [`Door`]: a remote window's token only on that window's
//!   relayed streams, a local chat's only on this listener (both are compared with every live
//!   token, and a token of the wrong door is an unknown token);
//! * it takes one of the same [`MAX_CONNECTIONS`] slots, and one remote window holds at most
//!   [`MAX_RELAYED_PER_DOOR`] of them, so a remote host cannot starve the local chats; a
//!   stream beyond either is answered `503` at once and closed;
//! * the read deadlines are the same (`http`'s, through [`Conn::limit_read`]); the write side
//!   is the relay's (the link's window; the server ends a channel whose socket does not drain
//!   within its own write deadline).
//!
//! **Vault terminals** ([`Endpoint::start_for_terminals`]): a listener of their own, on a port of
//! its own, with this same code. A terminal's token exists only in its table and a chat's only
//! in the other's, so neither can act as the other. It differs in four ways: at most
//! [`MAX_TERMINAL_CONNECTIONS`] at once; the head's rules are `http::Clients::Programs`; nothing
//! is held on a card; and after the token, still before the body is read, the handler asks
//! whether the caller is a program of the token's terminal
//! ([`ferrum_platform::peer_process`], from the shell given to [`Endpoint::set_shell`]). What
//! an answer of no does is [`CALLER_CHECK`]; a refused caller gets [`not_found`], the bytes of
//! an unknown token.
//!
//! A terminal of a **remote window** has a [`Door`] of its own: its server listens on one port
//! per terminal and relays only what programs of that terminal's shell send (always enforced
//! there; the shell is a process of that host, which this one could not look up). So a relayed
//! stream is not asked about here, and its token works on that terminal's streams only: not on
//! another terminal's, and not on this listener's own port, whose callers are checked as above. The [`MAX_TERMINAL_CONNECTIONS`] are the only bound: there is no share
//! per door. While remote terminals are the only ones, no token works on this listener's own
//! port, and what connects there is closed on the accept thread, before anything is read and
//! before it takes a slot from them.
//!
//! **A refused request of a terminal is handed on too** ([`Request::refused`]), once its token is
//! a live terminal's and its caller is let in: a stored key in it ends the terminal's address
//! whatever the request was refused for, and only the app's service can tell. The rest of its
//! head and its body are read for that, within bounds (`http::rest_of_refused`). Its
//! answer is the refusal it had. One that finds every slot taken is not read at all.
//!
//! Nothing from the socket and no token is ever logged, put in an error or a `Debug` output.

use super::http::{self, Clients, Closer, Conn, Method, Response};
use crate::service::Waker;
use base64::Engine as _;
use ferrum_platform::loopback_peer::{self, Owner};
use ferrum_platform::peer_process::{self, Caller};
use ferrum_platform::process::ProcId;
use std::collections::HashMap;
use std::fmt;
use std::io::{self, ErrorKind, Read};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Connections handled at once; the next one is answered `503` and closed.
pub const MAX_CONNECTIONS: usize = 8;
/// The same for the Vault terminals' listener, whose slots are its own. More than an agent's
/// eight, because the programs of a page load a dozen things at once; the service lets as many
/// wait (`service::MAX_FETCHES`), and each costs one parked thread for as long as its request
/// runs.
pub const MAX_TERMINAL_CONNECTIONS: usize = 16;

/// What the terminals' listener does with a caller that is not a program of the token's terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallerCheck {
    /// Refused, and so is one that cannot be told.
    Enforced,
    /// Counted and served ([`Stats::caller_stranger`], [`Stats::caller_unknown`]).
    Observed,
    /// This system has no check.
    Missing,
}

pub const CALLER_CHECK: CallerCheck = if cfg!(target_os = "linux") {
    CallerCheck::Enforced
} else if cfg!(windows) {
    CallerCheck::Observed
} else {
    CallerCheck::Missing
};

/// The write deadline of every accepted socket.
pub const WRITE_SECS: u64 = 10;
/// After the response, how long the peer's leftover bytes are read and dropped.
pub const LINGER_MS: u64 = 500;
/// The write deadline of the refusals written on the accept thread (another user's `404`,
/// the `503`).
pub const REFUSE_WRITE_MS: u64 = 200;
/// Relayed connections of one remote window handled at once (of the [`MAX_CONNECTIONS`]):
/// the rest stay for the local chats and the other windows.
pub const MAX_RELAYED_PER_DOOR: usize = 4;
/// A caller whose user could not be told is refused: on Linux only. Elsewhere it
/// is served, and [`Stats::peer_unknown`] counts served connections.
pub const UNKNOWN_CALLER_REFUSED: bool = cfg!(target_os = "linux");
/// Requests held on a card that leave the count of [`MAX_CONNECTIONS`] at once (the service's
/// own bound on waiting cards); one more stays counted.
pub const MAX_HELD: usize = 64;

const NOT_FOUND: &str = r#"{"ferrum_error":{"code":"not_found","message":"no such address"}}"#;
const BUSY: &str = r#"{"ferrum_error":{"code":"busy","message":"Ferrum is answering 8 requests already; nothing was sent; try again"}}"#;
const BUSY_TERMINALS: &str = r#"{"ferrum_error":{"code":"busy","message":"Ferrum is answering 16 requests of Vault terminals already; nothing was sent; try again"}}"#;
const BUSY_RELAY: &str = r#"{"ferrum_error":{"code":"busy","message":"Ferrum is answering 4 requests of this remote window already; nothing was sent; try again"}}"#;
const STOPPED: &str = r#"{"ferrum_error":{"code":"cancelled","message":"Ferrum stopped answering this request; nothing more can be said about it"}}"#;

fn refused(status: u16, body: &str) -> Response {
    Response {
        status,
        content_type: Some("application/json".to_string()),
        extra: vec![("Ferrum-Vault", "refused".to_string())],
        body: body.as_bytes().to_vec(),
    }
}

/// Check 6's answer: an unknown token, and everything answered as one (another
/// user's connection, a target of another shape, a removed chat's waiting request).
pub fn not_found() -> Response {
    refused(404, NOT_FOUND)
}

/// A chat's token. No `Display`; `Debug` prints `Token(..)`; wiped when dropped.
pub struct Token(String);

impl Token {
    /// The text, for [`Endpoint::url`] only.
    fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(..)")
    }
}

impl Drop for Token {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

/// The chat a token belongs to (the app's number for it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Slot(pub u64);

/// Where a connection came from, and so which tokens it may present: this listener's own
/// (`Local`), or the relay of remote window `n` (`Relay(n)`, the app's number for that
/// window's listening relay).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Door {
    Local,
    Relay(u64),
}

/// What the listener hands on. Every [`Incoming::Request`] must be answered exactly once
/// with [`Endpoint::answer`] (or ended by `remove_chat` / `stop`): its handler waits for it
/// with no bound and holds a slot meanwhile.
#[derive(Debug)]
pub enum Incoming {
    Request(Box<Request>),
    /// A request handed on earlier ended without an answer (its chat was removed).
    Gone { id: u64 },
}

/// An authenticated request: its token was a live chat's. Answer it with
/// [`Endpoint::answer`] and `id`.
#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    pub id: u64,
    pub slot: Slot,
    /// The door the request came through (its token's: a token is never served on another).
    pub door: Door,
    pub method: Method,
    pub name: Option<String>,
    /// After the name, with its leading `/`, as received.
    pub rest: Option<String>,
    pub raw_query: Option<String>,
    /// Names lower-cased, in the order received (`http::Head::headers`).
    pub headers: Vec<(String, String)>,
    /// A proposal request (`/_propose`) whose header named like a credential holds a key's
    /// shape that is not this request's own token (`translate::key_in_credential_header`): the app's `to_call_flagged` turns it into the
    /// user's key notice. Judged here, the one place that holds the token; a flag only.
    pub key_in_header: bool,
    pub body: Option<String>,
    /// A terminal's request the listener refuses, with its answer: only to be looked at for a
    /// stored key (`translate::to_check`), never served. `rest` is then the target or the
    /// whole request line, and the texts are what arrived, unchecked.
    pub refused: Option<Response>,
}

/// The shape only: the rest, the query and the body by length, the headers by name.
impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.headers.iter().map(|(n, _)| n.as_str()).collect();
        f.debug_struct("Request")
            .field("id", &self.id)
            .field("slot", &self.slot)
            .field("door", &self.door)
            .field("method", &self.method)
            .field("name", &self.name.as_ref().map(String::len))
            .field("rest", &self.rest.as_ref().map(String::len))
            .field("raw_query", &self.raw_query.as_ref().map(String::len))
            .field("headers", &names.len())
            .field("key_in_header", &self.key_in_header)
            .field("body", &self.body.as_ref().map(String::len))
            .field("refused", &self.refused.as_ref().map(|r| r.status))
            .finish()
    }
}

/// Counts only (for `dump` and the tests); nothing of any request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Returns of `accept`, the stop's self-connect included (0 while idle).
    pub accept_returns: u64,
    pub accepts: u64,
    /// Connections answered `503` because [`MAX_CONNECTIONS`] were open.
    pub busy: u64,
    /// Connections to the terminals' own port closed because no token works there.
    pub no_local: u64,
    /// Relayed connections handed to [`Endpoint::serve_stream`] (counted apart: the caller's
    /// user was checked by the server on its host).
    pub relayed: u64,
    /// Relayed connections answered `503` ([`MAX_CONNECTIONS`] open, or their window's
    /// [`MAX_RELAYED_PER_DOOR`]).
    pub relayed_busy: u64,
    /// Open now (a handler holds each).
    pub connections_open: u64,
    /// Of those, held on a card now (not counted in the [`MAX_CONNECTIONS`]).
    pub held: u64,
    /// Returns of a held request's one-byte read (0 while every card waits).
    pub watch_reads: u64,
    /// Calls of the waker that returned (one after each [`Incoming`] is sent, never before:
    /// a test waits for the count to settle before it watches for wakes).
    pub waker_calls: u64,
    pub handlers_started: u64,
    pub handlers_ended: u64,
    /// The accept thread and the handlers running now.
    pub threads_live: u64,
    /// Refused by `read_head` (checks 1 to 5 and the head's framing).
    pub refused_head: u64,
    /// The caller's user was another (Linux).
    pub peer_other: u64,
    /// The caller's user could not be told (Linux: refused; elsewhere: no check, served; see
    /// [`UNKNOWN_CALLER_REFUSED`]).
    pub peer_unknown: u64,
    /// A target that is not `/k/<43 characters>[/<name>[...]]`.
    pub bad_targets: u64,
    /// Tokens looked up and not found (counted only: there is no lockout).
    pub bad_tokens: u64,
    /// Constant-time comparisons of a token's digest with a table entry.
    pub token_compares: u64,
    /// Callers with a terminal's token that are no program of its terminal ([`CALLER_CHECK`]).
    pub caller_stranger: u64,
    /// Callers with a terminal's token of which it could not be told.
    pub caller_unknown: u64,
    /// Refused by `read_body`.
    pub refused_body: u64,
    /// Handed on as [`Incoming::Request`].
    pub requests: u64,
    /// Answered through [`Endpoint::answer`].
    pub served: u64,
    /// Handed on, then ended without an answer (chat removed, stop).
    pub ended_unanswered: u64,
    pub write_failed: u64,
    pub panics: u64,
}

#[derive(Default)]
struct Counters {
    accept_returns: AtomicU64,
    accepts: AtomicU64,
    busy: AtomicU64,
    no_local: AtomicU64,
    relayed: AtomicU64,
    relayed_busy: AtomicU64,
    connections_open: AtomicU64,
    held: AtomicU64,
    watch_reads: AtomicU64,
    waker_calls: AtomicU64,
    handlers_started: AtomicU64,
    handlers_ended: AtomicU64,
    threads_live: AtomicU64,
    refused_head: AtomicU64,
    peer_other: AtomicU64,
    peer_unknown: AtomicU64,
    bad_targets: AtomicU64,
    bad_tokens: AtomicU64,
    token_compares: AtomicU64,
    caller_stranger: AtomicU64,
    caller_unknown: AtomicU64,
    refused_body: AtomicU64,
    requests: AtomicU64,
    served: AtomicU64,
    ended_unanswered: AtomicU64,
    write_failed: AtomicU64,
    panics: AtomicU64,
}

fn add(c: &AtomicU64) {
    c.fetch_add(1, Ordering::SeqCst);
}

fn sub(c: &AtomicU64) {
    c.fetch_sub(1, Ordering::SeqCst);
}

struct Chat {
    slot: Slot,
    door: Door,
    digest: [u8; 32],
    /// A terminal's: its shell (None until it runs).
    shell: Option<ProcId>,
}

/// An open connection: its door (for the per-window share), whether it is held on a card (then
/// not counted), and what ends it on `stop`.
struct Open {
    door: Door,
    held: bool,
    close: Option<Closer>,
}

/// What a waiting handler is told.
enum Reply {
    /// The app's answer.
    Answer(Response),
    /// The app holds it on a card: watch for the client's close.
    Hold,
    /// The chat was removed: answered as an unknown token.
    Unknown,
    /// The client went away while held: nothing is written.
    Gone,
}

struct Pending {
    slot: Slot,
    /// The connection it came on (its slot in `State::conns`).
    conn: u64,
    held: bool,
    /// Room for a hold and then the answer (each sent at most once).
    tx: SyncSender<Reply>,
}

struct State {
    chats: Vec<Chat>,
    /// A token of this listener's own port was given once.
    had_local: bool,
    pending: HashMap<u64, Pending>,
    /// Every open connection, to count it and to end it on `stop`.
    conns: HashMap<u64, Open>,
    handlers: Vec<JoinHandle<()>>,
    next_id: u64,
    next_conn: u64,
}

struct Shared {
    clients: Clients,
    addr: SocketAddr,
    host: String,
    waker: Waker,
    incoming: Sender<Incoming>,
    stopping: AtomicBool,
    st: Mutex<State>,
    n: Counters,
    write_ms: AtomicU64,
    #[cfg(feature = "test-hooks")]
    hooks: Hooks,
}

#[cfg(feature = "test-hooks")]
#[derive(Default)]
struct Hooks {
    owner: Mutex<Option<Owner>>,
    panic_next: AtomicBool,
    /// `stop`'s self-connect is not made, as if it failed.
    no_wake: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Equal 32-byte digests, every byte compared (no early exit); counted.
fn digest_eq(a: &[u8; 32], b: &[u8; 32], count: &AtomicU64) -> bool {
    add(count);
    a.iter().zip(b.iter()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// SHA-256 of the token's text (`None` never happens: a SHA-256 digest is 32 bytes).
fn digest(token: &str) -> Option<[u8; 32]> {
    let d = ring::digest::digest(&ring::digest::SHA256, token.as_bytes());
    <[u8; 32]>::try_from(d.as_ref()).ok()
}

impl Shared {
    /// The app is told that an [`Incoming`] waits: called after the send (never before, so the
    /// app cannot drain the channel, sleep, and miss it), then counted.
    fn wake(&self) {
        (self.waker)();
        add(&self.n.waker_calls);
    }

    fn owner(&self, peer: SocketAddr) -> Owner {
        #[cfg(feature = "test-hooks")]
        if let Some(o) = *lock(&self.hooks.owner) {
            return o;
        }
        loopback_peer::owner_of(peer, self.addr)
    }

    /// The chat of `token` on `door`, comparing with every live entry (a token of another
    /// door is not found).
    fn lookup(&self, token: &str, door: Door) -> Option<Slot> {
        let d = digest(token)?;
        let st = lock(&self.st);
        let mut found = None;
        for c in &st.chats {
            if digest_eq(&d, &c.digest, &self.n.token_compares) && c.door == door {
                found = Some(c.slot);
            }
        }
        found
    }

    fn insert_chat(&self, slot: Slot, door: Door, digest: [u8; 32]) {
        let mut st = lock(&self.st);
        st.chats.retain(|c| c.slot != slot);
        st.had_local |= door == Door::Local;
        st.chats.push(Chat { slot, door, digest, shell: None });
    }

    /// Whether the connection from `peer` may use the token of `slot`: any may on an agents'
    /// address; on a terminals' one the caller is looked up, and [`CALLER_CHECK`] decides.
    /// A relayed stream came in at its terminal's own port, where the server checked it.
    fn caller_ok(&self, slot: Slot, door: Door, peer: Option<SocketAddr>) -> bool {
        if self.clients == Clients::Agents || door != Door::Local {
            return true;
        }
        if CALLER_CHECK == CallerCheck::Missing {
            return true;
        }
        let shell = lock(&self.st).chats.iter().find(|c| c.slot == slot).and_then(|c| c.shell);
        let caller = match (peer, shell) {
            (Some(peer), Some(shell)) => peer_process::caller_of(peer, self.addr, shell),
            _ => Caller::Unknown,
        };
        match caller {
            Caller::Belongs => return true,
            Caller::Stranger => add(&self.n.caller_stranger),
            Caller::Unknown => add(&self.n.caller_unknown),
        }
        CALLER_CHECK != CallerCheck::Enforced
    }

    /// Whether a connection to the terminals' own port can only be a stranger's: no token works
    /// there. (With the last local terminal's address just over and no remote one left, a program
    /// of it still gets the `404`: there is nobody whose slots it could take.)
    fn nobody_local(&self) -> bool {
        let st = lock(&self.st);
        self.clients == Clients::Programs && !st.chats.iter().any(|c| c.door == Door::Local) && !(st.chats.is_empty() && st.had_local)
    }

    /// The terminal of a request that is refused, from its `head`: None for an agents' address,
    /// an unknown token or a caller that is not let in.
    fn refused_of(&self, head: &[u8], door: Door, peer: Option<SocketAddr>) -> Option<Slot> {
        if self.clients == Clients::Agents {
            return None;
        }
        self.lookup(http::token_in(head)?, door).filter(|slot| self.caller_ok(*slot, door, peer))
    }

    /// The bound on connections, and what one more is told.
    fn bound(&self) -> (usize, &'static str) {
        match self.clients {
            Clients::Agents => (MAX_CONNECTIONS, BUSY),
            Clients::Programs => (MAX_TERMINAL_CONNECTIONS, BUSY_TERMINALS),
        }
    }

    /// A slot for a connection of `door`, with what ends it (None: all taken, or this
    /// window's share).
    fn take_slot(&self, door: Door, close: Option<Closer>) -> Option<u64> {
        let mut st = lock(&self.st);
        st.handlers.retain(|h| !h.is_finished());
        // a request held on a card is not counted (it has bounds of its own)
        let counted = st.conns.values().filter(|o| !o.held).count();
        let of_door = st.conns.values().filter(|o| o.door == door && !o.held).count();
        let share = self.clients == Clients::Agents && door != Door::Local;
        if counted >= self.bound().0 || (share && of_door >= MAX_RELAYED_PER_DOOR) {
            return None;
        }
        let id = st.next_conn;
        st.next_conn = st.next_conn.wrapping_add(1);
        st.conns.insert(id, Open { door, held: false, close });
        Some(id)
    }

    fn write_timeout(&self) -> Duration {
        Duration::from_millis(self.write_ms.load(Ordering::SeqCst).max(1))
    }
}

/// The listener: started by the first chat that gets the address, stopped with Vault or the
/// process ([`Endpoint::stop`], also on drop).
pub struct Endpoint {
    shared: Arc<Shared>,
    accept: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let st = lock(&self.shared.st);
        f.debug_struct("Endpoint")
            .field("port", &self.shared.addr.port())
            .field("chats", &st.chats.len())
            .field("pending", &st.pending.len())
            .finish_non_exhaustive()
    }
}

impl Endpoint {
    /// Binds `127.0.0.1` on a port the OS chooses and starts `vault-endpoint-accept`.
    /// `waker` is called after each [`Incoming`] is sent.
    pub fn start(waker: Waker) -> io::Result<(Endpoint, Receiver<Incoming>)> {
        Endpoint::start_as(Clients::Agents, waker)
    }

    /// The listener of the Vault terminals (see the module's comment): its slots are
    /// terminals, its tokens theirs.
    pub fn start_for_terminals(waker: Waker) -> io::Result<(Endpoint, Receiver<Incoming>)> {
        Endpoint::start_as(Clients::Programs, waker)
    }

    fn start_as(clients: Clients, waker: Waker) -> io::Result<(Endpoint, Receiver<Incoming>)> {
        let l = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
        let addr = l.local_addr()?;
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared {
            clients,
            addr,
            host: format!("127.0.0.1:{}", addr.port()),
            waker,
            incoming: tx,
            stopping: AtomicBool::new(false),
            st: Mutex::new(State {
                chats: Vec::new(),
                had_local: false,
                pending: HashMap::new(),
                conns: HashMap::new(),
                handlers: Vec::new(),
                next_id: 1,
                next_conn: 1,
            }),
            n: Counters::default(),
            write_ms: AtomicU64::new(WRITE_SECS.saturating_mul(1000)),
            #[cfg(feature = "test-hooks")]
            hooks: Hooks::default(),
        });
        let sh = shared.clone();
        add(&shared.n.threads_live);
        let spawned = std::thread::Builder::new().name("vault-endpoint-accept".into()).spawn(move || {
            accept_loop(&sh, &l);
            sub(&sh.n.threads_live);
        });
        let h = match spawned {
            Ok(h) => h,
            Err(e) => {
                sub(&shared.n.threads_live);
                return Err(e);
            }
        };
        log::info!("vault endpoint: listening on {addr}");
        Ok((Endpoint { shared, accept: Mutex::new(Some(h)) }, rx))
    }

    pub fn port(&self) -> u16 {
        self.shared.addr.port()
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.shared.addr
    }

    /// A new token for `slot` on this listener (replacing the chat's earlier one, if any). An
    /// error only when the OS gives no random bytes: then no token exists.
    pub fn add_chat(&self, slot: Slot) -> io::Result<Token> {
        self.add_chat_on(slot, Door::Local)
    }

    /// A new token for `slot`, valid only on `door` (a remote window's chat: its relay's
    /// streams; replacing the chat's earlier token, if any).
    pub fn add_chat_on(&self, slot: Slot, door: Door) -> io::Result<Token> {
        let mut raw = [0u8; 32];
        getrandom::fill(&mut raw).map_err(|_| io::Error::other("no random numbers for the endpoint's token"))?;
        let token = Token(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw));
        zeroize::Zeroize::zeroize(&mut raw);
        let d = digest(token.expose()).ok_or_else(|| io::Error::other("no digest for the endpoint's token"))?;
        self.shared.insert_chat(slot, door, d);
        Ok(token)
    }

    /// The shell of terminal `slot`, as [`peer_process::identify`] gave it right after it was
    /// started. Until then no caller belongs to the terminal.
    pub fn set_shell(&self, slot: Slot, shell: ProcId) {
        if let Some(c) = lock(&self.shared.st).chats.iter_mut().find(|c| c.slot == slot) {
            c.shell = Some(shell);
        }
    }

    /// The address the agent gets: `http://127.0.0.1:<port>/k/<token>`.
    pub fn url(&self, t: &Token) -> String {
        self.url_on(t, self.port())
    }

    /// The address an agent on a remote host gets: the port of that host's relay listener
    /// (the one its server reported), `http://127.0.0.1:<port>/k/<token>`.
    pub fn url_on(&self, t: &Token, port: u16) -> String {
        format!("http://127.0.0.1:{port}/k/{}", t.expose())
    }

    /// The token alone, for the terminal of a remote window: that host's server makes the
    /// address, since only it knows the port. Never logged, as the address.
    pub fn token_text(&self, t: &Token) -> String {
        t.expose().to_string()
    }

    /// A relayed connection of remote window `relay` (see the module's comment): served by
    /// the same handler, with `expected_host` (`127.0.0.1:<the remote listener's port>`) as
    /// the `Host`, tokens of `Door::Relay(relay)` only, in the same slots. Never blocks: a
    /// handler thread takes it, or it is answered `503` (a few bytes) and closed here.
    pub fn serve_stream(&self, conn: Box<dyn Conn + Send>, expected_host: String, relay: u64) {
        self.streams().serve_stream(conn, expected_host, relay);
    }

    /// A handle that serves relayed connections from another thread (the one that takes a
    /// link's streams). It does not keep the listener open: once it stops, every stream
    /// handed to it is closed at once.
    pub fn streams(&self) -> Streams {
        Streams { shared: self.shared.clone() }
    }

    /// The chat's token stops working at once; its requests still waiting are answered with
    /// the unknown-token `404`, closed, and reported as [`Incoming::Gone`].
    pub fn remove_chat(&self, slot: Slot) {
        let mut gone = Vec::new();
        {
            let mut st = lock(&self.shared.st);
            st.chats.retain(|c| c.slot != slot);
            let ids: Vec<u64> = st.pending.iter().filter(|(_, p)| p.slot == slot).map(|(id, _)| *id).collect();
            for id in ids {
                if let Some(p) = st.pending.remove(&id) {
                    let _ = p.tx.try_send(Reply::Unknown);
                    gone.push(id);
                }
            }
        }
        for id in &gone {
            add(&self.shared.n.ended_unanswered);
            let _ = self.shared.incoming.send(Incoming::Gone { id: *id });
        }
        if !gone.is_empty() {
            self.shared.wake();
        }
    }

    /// The answer to request `id`. Every request handed on needs exactly one (its handler
    /// waits with no bound); a later answer, or one to a request that ended, is ignored.
    pub fn answer(&self, id: u64, r: Response) {
        if let Some(p) = lock(&self.shared.st).pending.remove(&id) {
            let _ = p.tx.try_send(Reply::Answer(r));
        }
    }

    /// Request `id` waits on a card: it leaves the count of
    /// [`MAX_CONNECTIONS`] (and its window's share) at once, and its handler starts the watcher
    /// that reports [`Incoming::Gone`] when the client closes. Its answer still comes through
    /// [`Endpoint::answer`]. Nothing for a request that ended or is held already. Never blocks
    /// (one lock, one message).
    pub fn hold(&self, id: u64) {
        let sh = &self.shared;
        let mut st = lock(&sh.st);
        let held_now = st.conns.values().filter(|o| o.held).count();
        let Some(p) = st.pending.get_mut(&id).filter(|p| !p.held) else { return };
        p.held = true;
        let conn = p.conn;
        if p.tx.try_send(Reply::Hold).is_err() {
            return;
        }
        if held_now < MAX_HELD
            && let Some(o) = st.conns.get_mut(&conn)
            && !o.held
        {
            o.held = true;
            add(&sh.n.held);
        }
    }

    /// Request `id` was handed on and still waits for its answer (its client has not gone, its
    /// chat was not removed): what an Allow at the click checks for a local call.
    pub fn waiting(&self, id: u64) -> bool {
        lock(&self.shared.st).pending.contains_key(&id)
    }

    /// Stops listening (the accept thread is woken and joined here), closes every open
    /// connection and every waiting request. Returns the handlers' join handles (each ends
    /// at once; a held request's watcher is never among them: it is detached); empty after the
    /// first call. Returns within about 2 s even when the
    /// self-connect fails: then the accept thread is not joined, and it ends with the next
    /// connection to the port, which it closes unanswered.
    pub fn stop(&self) -> Vec<JoinHandle<()>> {
        let sh = &self.shared;
        if !sh.stopping.swap(true, Ordering::SeqCst) {
            #[cfg(feature = "test-hooks")]
            let no_wake = sh.hooks.no_wake.load(Ordering::SeqCst);
            #[cfg(not(feature = "test-hooks"))]
            let no_wake = false;
            // Wake `accept`: connect to ourselves once.
            let woke = if no_wake {
                Err(io::Error::from(ErrorKind::TimedOut))
            } else {
                TcpStream::connect_timeout(&sh.addr, Duration::from_secs(2))
            };
            match woke {
                Ok(s) => {
                    drop(s);
                    if let Some(h) = lock(&self.accept).take() {
                        let _ = h.join();
                    }
                }
                Err(e) => log::warn!("vault endpoint: cannot wake the accept thread: {}", e.kind()),
            }
            log::info!("vault endpoint: stopped");
        }
        let mut st = lock(&sh.st);
        for o in st.conns.values() {
            if let Some(close) = &o.close {
                close();
            }
        }
        st.pending.clear();
        std::mem::take(&mut st.handlers)
    }

    pub fn stats(&self) -> Stats {
        let n = &self.shared.n;
        let g = |c: &AtomicU64| c.load(Ordering::SeqCst);
        Stats {
            accept_returns: g(&n.accept_returns),
            accepts: g(&n.accepts),
            busy: g(&n.busy),
            no_local: g(&n.no_local),
            relayed: g(&n.relayed),
            relayed_busy: g(&n.relayed_busy),
            connections_open: g(&n.connections_open),
            held: g(&n.held),
            watch_reads: g(&n.watch_reads),
            waker_calls: g(&n.waker_calls),
            handlers_started: g(&n.handlers_started),
            handlers_ended: g(&n.handlers_ended),
            threads_live: g(&n.threads_live),
            refused_head: g(&n.refused_head),
            peer_other: g(&n.peer_other),
            peer_unknown: g(&n.peer_unknown),
            bad_targets: g(&n.bad_targets),
            bad_tokens: g(&n.bad_tokens),
            token_compares: g(&n.token_compares),
            caller_stranger: g(&n.caller_stranger),
            caller_unknown: g(&n.caller_unknown),
            refused_body: g(&n.refused_body),
            requests: g(&n.requests),
            served: g(&n.served),
            ended_unanswered: g(&n.ended_unanswered),
            write_failed: g(&n.write_failed),
            panics: g(&n.panics),
        }
    }

    /// Test hook: `token` (43 base64url characters) becomes `slot`'s token.
    #[cfg(feature = "test-hooks")]
    pub fn test_fixed_token(&self, slot: Slot, token: &str) {
        if let Some(d) = digest(token) {
            self.shared.insert_chat(slot, Door::Local, d);
        }
    }

    /// Test hook: the caller's user as given, instead of `loopback_peer::owner_of`.
    #[cfg(feature = "test-hooks")]
    pub fn test_peer_owner(&self, o: Option<Owner>) {
        *lock(&self.shared.hooks.owner) = o;
    }

    /// Test hook: the write deadline of the sockets accepted from now on.
    #[cfg(feature = "test-hooks")]
    pub fn test_write_timeout(&self, d: Duration) {
        self.shared.write_ms.store(u64::try_from(d.as_millis()).unwrap_or(u64::MAX), Ordering::SeqCst);
    }

    /// Test hook: the next handler panics after reading the head.
    #[cfg(feature = "test-hooks")]
    pub fn test_panic_next_handler(&self) {
        self.shared.hooks.panic_next.store(true, Ordering::SeqCst);
    }

    /// Test hook: `stop`'s self-connect fails.
    #[cfg(feature = "test-hooks")]
    pub fn test_fail_wake(&self) {
        self.shared.hooks.no_wake.store(true, Ordering::SeqCst);
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        for h in self.stop() {
            let _ = h.join();
        }
    }
}

/// Serves relayed connections ([`Endpoint::streams`]).
#[derive(Clone)]
pub struct Streams {
    shared: Arc<Shared>,
}

impl fmt::Debug for Streams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Streams").finish_non_exhaustive()
    }
}

impl Streams {
    /// [`Endpoint::serve_stream`].
    pub fn serve_stream(&self, mut conn: Box<dyn Conn + Send>, expected_host: String, relay: u64) {
        let sh = &self.shared;
        let door = Door::Relay(relay);
        add(&sh.n.relayed);
        if sh.stopping.load(Ordering::SeqCst) {
            // the listener stopped: closed unanswered (dropped here)
            return;
        }
        // no caller's-user check: the server made it on its host before the channel opened;
        // no `no_inherit` either: a relayed connection is a channel of the link, not a socket
        // any process could inherit
        // the same write deadline as a socket's: a peer (here the server) that never takes the
        // answer cannot pin a handler
        if conn.limit_write(Some(sh.write_timeout())).is_err() {
            return;
        }
        let Some(id) = sh.take_slot(door, conn.closer()) else {
            add(&sh.n.relayed_busy);
            let busy = if sh.clients == Clients::Agents { BUSY_RELAY } else { BUSY_TERMINALS };
            let _ = http::write_response(&mut *conn, &refused(503, busy), false);
            let _ = conn.shutdown_write();
            return;
        };
        // the stop may have run between the check above and the slot: ended by one side or
        // the other (stop shuts every slot's connection; this sees the flag)
        if sh.stopping.load(Ordering::SeqCst) {
            drop(ConnGuard::start(sh, id));
            return;
        }
        let guard = ConnGuard::start(sh, id);
        let sh2 = sh.clone();
        let spawned = std::thread::Builder::new().name("vault-endpoint-relay".into()).spawn(move || {
            let _guard = guard;
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle_one(&sh2, &mut *conn, &expected_host, door, id, None))).is_err() {
                add(&sh2.n.panics);
                log::warn!("vault endpoint: a relayed connection's handler panicked");
            }
        });
        match spawned {
            Ok(h) => lock(&sh.st).handlers.push(h),
            // the closure (and the guard in it) is gone: the slot is given back
            Err(_) => log::warn!("vault endpoint: no thread for a relayed connection"),
        }
    }
}

fn accept_loop(sh: &Arc<Shared>, l: &TcpListener) {
    loop {
        let r = l.accept();
        add(&sh.n.accept_returns);
        if sh.stopping.load(Ordering::SeqCst) {
            return;
        }
        let (s, peer) = match r {
            Ok(x) => x,
            Err(e) if matches!(e.kind(), ErrorKind::Interrupted | ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset) => continue,
            Err(e) => {
                // Out of descriptors and the like: back off a little, only while failing.
                log::warn!("vault endpoint: accept failed: {}", e.kind());
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        add(&sh.n.accepts);
        if sh.nobody_local() {
            add(&sh.n.no_local);
            let _ = s.shutdown(Shutdown::Both);
            continue;
        }
        // The caller's user, before a slot is taken and before any byte is read: another
        // user can never hold a slot. Linux fails closed when it cannot tell.
        let refuse = match sh.owner(peer) {
            Owner::Me => false,
            Owner::Other => {
                add(&sh.n.peer_other);
                true
            }
            Owner::Unknown => {
                add(&sh.n.peer_unknown);
                UNKNOWN_CALLER_REFUSED
            }
        };
        if refuse {
            refuse_now(s, &not_found());
            continue;
        }
        // Windows: no process Ferrum starts inherits this connection.
        #[cfg(windows)]
        if !ferrum_platform::sockets::no_inherit(&s) { continue; }
        if s.set_write_timeout(Some(sh.write_timeout())).is_err() || s.set_nodelay(true).is_err() {
            continue;
        }
        let Some(close) = s.closer() else { continue };
        let Some(conn) = sh.take_slot(Door::Local, Some(close)) else {
            add(&sh.n.busy);
            refuse_now(s, &refused(503, sh.bound().1));
            continue;
        };
        let guard = ConnGuard::start(sh, conn);
        let sh2 = sh.clone();
        let mut s = s;
        let spawned = std::thread::Builder::new().name("vault-endpoint-conn".into()).spawn(move || {
            let _guard = guard;
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle_one(&sh2, &mut s, &sh2.host, Door::Local, conn, Some(peer)))).is_err() {
                add(&sh2.n.panics);
                log::warn!("vault endpoint: a connection's handler panicked");
            }
        });
        // Not spawned: the closure (and the guard in it) is gone, so the slot is given back.
        if let Ok(h) = spawned {
            lock(&sh.st).handlers.push(h);
        }
    }
}

/// Gives the connection's slot back when its handler ends, however it ends.
struct ConnGuard {
    sh: Arc<Shared>,
    conn: u64,
}

impl ConnGuard {
    /// The slot `conn` was taken: counted as open, with its handler's thread.
    fn start(sh: &Arc<Shared>, conn: u64) -> ConnGuard {
        add(&sh.n.connections_open);
        add(&sh.n.threads_live);
        add(&sh.n.handlers_started);
        ConnGuard { sh: sh.clone(), conn }
    }
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        if lock(&self.sh.st).conns.remove(&self.conn).is_some_and(|o| o.held) {
            sub(&self.sh.n.held);
        }
        sub(&self.sh.n.connections_open);
        add(&self.sh.n.handlers_ended);
        sub(&self.sh.n.threads_live);
    }
}

/// A refusal on the accept thread (another user's `404`, the ninth connection's `503`):
/// written under a short deadline into the fresh socket's empty send buffer, then what
/// already arrived is dropped without waiting (so the close is not a reset), then the close.
/// Nothing is parsed.
fn refuse_now(mut s: TcpStream, r: &Response) {
    if s.set_write_timeout(Some(Duration::from_millis(REFUSE_WRITE_MS))).is_err() {
        return;
    }
    let _ = http::write_response(&mut s, r, false);
    let _ = s.shutdown(Shutdown::Write);
    if s.set_nonblocking(true).is_ok() {
        let mut buf = [0u8; 4096];
        let mut left = 16_384usize;
        while left > 0 {
            match s.read(&mut buf) {
                Ok(n) if n > 0 => left = left.saturating_sub(n),
                _ => break,
            }
        }
    }
}

/// Writes `r`, then a bounded linger, then the close (on drop).
fn finish(sh: &Shared, s: &mut dyn Conn, r: &Response, head_only: bool) {
    if http::write_response(s, r, head_only).is_err() {
        add(&sh.n.write_failed);
        return;
    }
    let _ = s.shutdown_write();
    let Some(until) = Instant::now().checked_add(Duration::from_millis(LINGER_MS)) else { return };
    let mut buf = [0u8; 4096];
    let mut left = 65_536usize;
    while left > 0 {
        let Some(t) = until.checked_duration_since(Instant::now()).filter(|t| !t.is_zero()) else { break };
        if s.limit_read(Some(t)).is_err() {
            break;
        }
        match s.read(&mut buf) {
            Ok(n) if n > 0 => left = left.saturating_sub(n),
            _ => break,
        }
    }
}

#[cfg(feature = "test-hooks")]
#[allow(clippy::panic)]
fn hook_panic() -> ! {
    panic!("test hook: a handler panics");
}

/// Request `id` ended without the app's answer because its held client went away (the
/// watcher's read returned): its handler writes nothing, the app is told. Nothing when it was
/// answered (or ended) first: whichever takes it from `pending` decides.
fn client_gone(sh: &Shared, id: u64) {
    let Some(p) = lock(&sh.st).pending.remove(&id) else { return };
    let _ = p.tx.try_send(Reply::Gone);
    add(&sh.n.ended_unanswered);
    let _ = sh.incoming.send(Incoming::Gone { id });
    sh.wake();
}

/// The watcher of held request `id`: one blocking read of one byte of a
/// clone of the connection, with no deadline, on a thread of its own. Fail closed: a connection
/// that gives no clone (or no thread) is taken as gone, so its card can send nothing.
fn watch(sh: &Arc<Shared>, s: &dyn Conn, id: u64) {
    let Some(mut clone) = s.try_clone() else { return client_gone(sh, id) };
    // no deadline: no thread wakes while the card waits
    if clone.limit_read(None).is_err() {
        return client_gone(sh, id);
    }
    add(&sh.n.threads_live);
    let sh2 = sh.clone();
    let spawned = std::thread::Builder::new().name("vault-endpoint-watch".into()).spawn(move || {
        let mut one = [0u8; 1];
        // returns when the client closes or sends a byte (gone), or when the answer was
        // written and the handler shut the connection down (answered: nothing more)
        let _ = clone.read(&mut one);
        add(&sh2.n.watch_reads);
        client_gone(&sh2, id);
        sub(&sh2.n.threads_live);
    });
    match spawned {
        // detached, never joined: on Windows a shutdown may not wake a blocked
        // read, so a client that keeps its socket open after its answer would hang `stop`, the
        // window's close and the exit; the watcher ends when its read returns
        Ok(h) => drop(h),
        Err(_) => {
            sub(&sh.n.threads_live);
            client_gone(sh, id);
        }
    }
}

/// A request to hand on, as read from its connection.
struct Taken {
    slot: Slot,
    method: Method,
    name: Option<String>,
    rest: Option<String>,
    raw_query: Option<String>,
    headers: Vec<(String, String)>,
    key_in_header: bool,
    body: Option<String>,
    refused: Option<Response>,
}

impl Taken {
    /// A terminal's request refused with `r`. (A `GET`: the listener's refusals are written whole.)
    fn refused(slot: Slot, r: Response, target: String, headers: Vec<(String, String)>, body: &[u8]) -> Taken {
        let body = (!body.is_empty()).then(|| String::from_utf8_lossy(body).into_owned());
        Taken { slot, method: Method::Get, name: None, rest: Some(target), raw_query: None, headers, key_in_header: false, body, refused: Some(r) }
    }
}

/// Reads one request. None: it was refused and answered here.
fn read_one(sh: &Shared, s: &mut dyn Conn, host: &str, door: Door, peer: Option<SocketAddr>) -> Option<Taken> {
    let now = Instant::now;
    // Checks 1 to 5 and the head's framing; the browser checks before any token. The
    // answer to a refused head is the same whatever its token.
    let head = match http::read_head_kept(s, &now, host, sh.clients) {
        Ok(h) => h,
        Err((r, mut bytes)) => {
            add(&sh.n.refused_head);
            if let Some(slot) = sh.refused_of(&bytes, door, peer) {
                let body = http::rest_of_refused(s, &mut bytes, &now);
                let (line, headers) = http::lines_of(&bytes);
                return Some(Taken::refused(slot, r.response(), line, headers, &body));
            }
            // A 408 after a read timeout may fail to write on Windows: ignored.
            finish(sh, s, &r.response(), false);
            return None;
        }
    };
    #[cfg(feature = "test-hooks")]
    if sh.hooks.panic_next.swap(false, Ordering::SeqCst) {
        hook_panic();
    }
    // Check 6.
    let Some(target) = http::split_target(&head.target) else {
        add(&sh.n.bad_targets);
        if let Some(slot) = sh.refused_of(head.target.as_bytes(), door, peer) {
            let body = http::read_body_kept(s, &head, &now).map_or_else(|(_, b)| b, |b| b.unwrap_or_default().into_bytes());
            return Some(Taken::refused(slot, not_found(), head.target.clone(), head.headers.clone(), &body));
        }
        finish(sh, s, &not_found(), false);
        return None;
    };
    let Some(slot) = sh.lookup(target.token, door) else {
        add(&sh.n.bad_tokens);
        finish(sh, s, &not_found(), false);
        return None;
    };
    // The caller of a terminal's token: the same answer as an unknown token.
    if !sh.caller_ok(slot, door, peer) {
        finish(sh, s, &not_found(), false);
        return None;
    }
    // The rest of 7: only now is the body read.
    let body = match http::read_body_kept(s, &head, &now) {
        Ok(b) => b,
        Err((r, bytes)) => {
            add(&sh.n.refused_body);
            if sh.clients == Clients::Programs {
                return Some(Taken::refused(slot, r.response(), head.target.clone(), head.headers.clone(), &bytes));
            }
            finish(sh, s, &r.response(), false);
            return None;
        }
    };
    Some(Taken {
        slot,
        method: head.method,
        name: target.name.map(str::to_string),
        rest: target.rest.map(str::to_string),
        raw_query: target.raw_query.map(str::to_string),
        headers: head.headers.clone(),
        key_in_header: target.name == Some(crate::propose::SEGMENT) && super::translate::key_in_credential_header(&head.headers, target.token),
        body,
        refused: None,
    })
}

/// One connection, local or relayed: `host` is the `Host` it must name, `door` the tokens it
/// may present, `conn` its slot, `peer` the caller's address (None: relayed).
fn handle_one(sh: &Arc<Shared>, s: &mut dyn Conn, host: &str, door: Door, conn: u64, peer: Option<SocketAddr>) {
    let Some(read) = read_one(sh, s, host, door, peer) else { return };
    let (slot, method) = (read.slot, read.method);
    let (tx, rx) = mpsc::sync_channel(2);
    let id = {
        let mut st = lock(&sh.st);
        // The chat may have been removed while the body arrived.
        if sh.stopping.load(Ordering::SeqCst) || !st.chats.iter().any(|c| c.slot == slot && c.door == door) {
            None
        } else {
            let id = st.next_id;
            st.next_id = st.next_id.wrapping_add(1);
            st.pending.insert(id, Pending { slot, conn, held: false, tx });
            Some(id)
        }
    };
    let Some(id) = id else {
        finish(sh, s, &not_found(), false);
        return;
    };
    let Taken { name, rest, raw_query, headers, key_in_header, body, refused: refusal, .. } = read;
    let req = Request { id, slot, door, method, name, rest, raw_query, headers, key_in_header, body, refused: refusal };
    add(&sh.n.requests);
    if sh.incoming.send(Incoming::Request(Box::new(req))).is_err() {
        lock(&sh.st).pending.remove(&id);
        finish(sh, s, &refused(503, STOPPED), false);
        return;
    }
    // after the send: the request may be seen (and held) before this call returns
    sh.wake();
    // The listener's own refusals here are written whole, as before the token (a `HEAD` gets
    // the same bytes); an answer of the app to a `HEAD`, a refusal included, is written without
    // its body.
    let mut watched = false;
    let (r, head_only) = loop {
        match rx.recv() {
            Ok(Reply::Hold) => {
                if !watched {
                    watched = true;
                    watch(sh, s, id);
                }
            }
            Ok(Reply::Answer(r)) => {
                add(&sh.n.served);
                break (r, method == Method::Head);
            }
            // The chat was removed (counted there): the unknown-token answer.
            Ok(Reply::Unknown) => break (not_found(), false),
            // The held client went away (counted there): nothing to write.
            Ok(Reply::Gone) => return,
            Err(_) => {
                add(&sh.n.ended_unanswered);
                break (refused(503, STOPPED), false);
            }
        }
    };
    finish(sh, s, &r, head_only);
    // the watcher's read returns now (it finds the request answered and says nothing)
    if watched {
        let _ = s.shutdown();
    }
}
