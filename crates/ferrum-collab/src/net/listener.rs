//! The host's side of the transport: accept, handshake, admission.
//! 9.4). Headless: the host's decision comes through [`Listener::decide`]; the UI that asks
//! the user is the app's.
//!
//! Threads, all blocking, none with a timer:
//!
//! * `collab-accept` (one): blocks in `accept`; refuses at once what the [`Gate`] refuses
//!   else hands the socket to an admit thread.
//! * `collab-admit` (one per connection until admitted or closed): the handshake and the
//!   `JoinRequest` under the 5 s socket timeout, then a `recv` on its decision channel with
//!   no deadline.
//! * `collab-watch` (one per request waiting for the host): blocked in a one-byte socket
//!   peek; it returns when the guest closes (it gave up: the request is withdrawn) or sends
//!   something (only ever after admission, when the link starts), then the thread ends.
//!
//! Stopping: [`Listener::stop`] sets a flag, connects to the listener once to wake
//! `accept`, and ends every waiting request with `Rejected { session ended }`.

use super::admit::{self, JoinReply, JoinRequest, RejectReason, ResumeToken};
use super::limits::{Clock, Gate, Limits, Stats};
use super::noise;
use super::record::{SecureReader, SecureWriter};
use crate::Waker;
use crate::keys::{Secret, SessionId, ct_eq, random};
use crossbeam_channel::{Receiver, Sender};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

pub struct HostConfig {
    /// Where to listen (`0.0.0.0:0` for every interface on a free port; loopback only for
    /// `ferrum.collab.listen: "loopback"`).
    pub bind: SocketAddr,
    pub session: SessionId,
    pub secret: Secret,
    /// Sent to every admitted guest.
    pub host_name: String,
    pub limits: Limits,
    pub clock: Arc<dyn Clock>,
}

/// A join request for the host to decide on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinTicket {
    pub id: u64,
    pub name: String,
    pub version: String,
    pub peer: SocketAddr,
    pub security_code: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Accept,
    Reject,
}

/// A guest let in: start its `Link` on `reader` / `writer`.
pub struct Admitted {
    /// The request the host accepted; `None` when a resume token admitted it.
    pub ticket: Option<u64>,
    pub participant: u8,
    pub name: String,
    pub version: String,
    pub peer: SocketAddr,
    pub security_code: u32,
    pub resumed: bool,
    pub reader: SecureReader<TcpStream>,
    pub writer: SecureWriter<TcpStream>,
}

impl fmt::Debug for Admitted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Admitted")
            .field("ticket", &self.ticket)
            .field("participant", &self.participant)
            .field("name", &self.name)
            .field("peer", &self.peer)
            .field("resumed", &self.resumed)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub enum HostEvent {
    /// Show the approval notification (at most `Limits::max_shown` are out at a time).
    JoinRequested(JoinTicket),
    /// The guest gave up before the host decided: withdraw the notification.
    JoinWithdrawn { ticket: u64 },
    Admitted(Box<Admitted>),
}

enum Verdict {
    Accept,
    Reject,
    Withdrawn,
    Ended,
}

struct Waiting {
    tx: Sender<Verdict>,
    info: JoinTicket,
    shown: bool,
}

struct Part {
    token: ResumeToken,
    connected: bool,
    left_at: Option<Duration>,
    removed: bool,
}

struct State {
    gate: Gate,
    events: VecDeque<HostEvent>,
    /// Requests waiting for the host, in arrival order.
    waiting: BTreeMap<u64, Waiting>,
    shown: usize,
    next_ticket: u64,
    parts: HashMap<u8, Part>,
    next_participant: u16,
    stopped: bool,
}

struct Shared {
    session: SessionId,
    secret: Secret,
    host_name: String,
    limits: Limits,
    clock: Arc<dyn Clock>,
    waker: Waker,
    stop: AtomicBool,
    st: Mutex<State>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn now(&self) -> Duration {
        self.clock.now()
    }

    fn push(&self, st: &mut State, e: HostEvent) {
        st.events.push_back(e);
        (self.waker)();
    }

    /// Show waiting requests while there is room.
    fn show_more(&self, st: &mut State) {
        while st.shown < self.limits.max_shown {
            let Some(w) = st.waiting.values_mut().find(|w| !w.shown) else { break };
            w.shown = true;
            let info = w.info.clone();
            st.shown += 1;
            self.push(st, HostEvent::JoinRequested(info));
        }
    }

    fn connected(st: &State) -> usize {
        st.parts.values().filter(|p| p.connected).count()
    }

    fn full(&self, st: &State) -> bool {
        // The host is a participant too.
        Self::connected(st) + 1 >= self.limits.max_participants
    }
}

/// The host's listening socket and everything waiting on it.
pub struct Listener {
    shared: Arc<Shared>,
    addr: SocketAddr,
    accept: Mutex<Option<JoinHandle<()>>>,
}

impl Listener {
    /// Bind and start the accept thread. Errors are the bind's (port in use, no such
    /// address, permission).
    pub fn start(cfg: HostConfig, waker: Waker) -> std::io::Result<Listener> {
        let l = TcpListener::bind(cfg.bind)?;
        let addr = l.local_addr()?;
        let shared = Arc::new(Shared {
            session: cfg.session,
            secret: cfg.secret,
            host_name: cfg.host_name,
            st: Mutex::new(State {
                gate: Gate::new(cfg.limits.clone()),
                events: VecDeque::new(),
                waiting: BTreeMap::new(),
                shown: 0,
                next_ticket: 1,
                parts: HashMap::new(),
                next_participant: 1,
                stopped: false,
            }),
            limits: cfg.limits,
            clock: cfg.clock,
            waker,
            stop: AtomicBool::new(false),
        });
        let sh = shared.clone();
        let h = std::thread::Builder::new().name("collab-accept".into()).spawn(move || accept_loop(sh, l))?;
        log::info!("collab: listening on {addr}");
        Ok(Listener { shared, addr, accept: Mutex::new(Some(h)) })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn limits(&self) -> &Limits {
        &self.shared.limits
    }

    pub fn stats(&self) -> Stats {
        lock(&self.shared.st).gate.stats.clone()
    }

    /// Everything that happened since the last call.
    pub fn poll(&self) -> Vec<HostEvent> {
        lock(&self.shared.st).events.drain(..).collect()
    }

    /// The host's answer to a shown request. Never blocks; a ticket that is no longer
    /// waiting (withdrawn, already decided) is ignored.
    pub fn decide(&self, ticket: u64, d: Decision) {
        let st = lock(&self.shared.st);
        if let Some(w) = st.waiting.get(&ticket)
            && w.shown
        {
            let _ = w.tx.try_send(match d {
                Decision::Accept => Verdict::Accept,
                Decision::Reject => Verdict::Reject,
            });
        }
    }

    /// A participant's connection ended. Its resume token admits it again without approval
    /// for `Limits::resume_window`, unless `removed` (the host removed it: a later request
    /// with the token is answered `Rejected { removed }`).
    pub fn participant_left(&self, participant: u8, removed: bool) {
        let now = self.shared.now();
        let mut st = lock(&self.shared.st);
        if let Some(p) = st.parts.get_mut(&participant) {
            p.connected = false;
            p.left_at = Some(now);
            p.removed |= removed;
        }
    }

    /// Revoke a participant's resume token (it was disconnected for a protocol error): it
    /// may come back only with a new approval.
    pub fn revoke_resume(&self, participant: u8) {
        if let Some(p) = lock(&self.shared.st).parts.get_mut(&participant) {
            p.token = random();
            p.left_at = None;
        }
    }

    /// Stop listening and end every waiting request (`Rejected { session ended }`).
    /// Admitted connections are the caller's to close.
    pub fn stop(&self) {
        if self.shared.stop.swap(true, Ordering::SeqCst) {
            return;
        }
        {
            let mut st = lock(&self.shared.st);
            st.stopped = true;
            for w in st.waiting.values() {
                let _ = w.tx.try_send(Verdict::Ended);
            }
        }
        // Wake `accept`: connect to ourselves once.
        let wake = match self.addr.ip() {
            IpAddr::V4(ip) if ip.is_unspecified() => SocketAddr::new(Ipv4Addr::LOCALHOST.into(), self.addr.port()),
            IpAddr::V6(ip) if ip.is_unspecified() => SocketAddr::new(Ipv6Addr::LOCALHOST.into(), self.addr.port()),
            _ => self.addr,
        };
        let _ = TcpStream::connect_timeout(&wake, Duration::from_secs(2));
        if let Some(h) = lock(&self.accept).take() {
            let _ = h.join();
        }
        log::info!("collab: stopped listening on {}", self.addr);
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept_loop(sh: Arc<Shared>, l: TcpListener) {
    loop {
        let (s, peer) = match l.accept() {
            Ok(x) => x,
            Err(e) => {
                if sh.stop.load(Ordering::SeqCst) {
                    return;
                }
                // Out of descriptors and the like: back off a little (only while failing).
                log::warn!("collab: accept failed: {e}");
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        if sh.stop.load(Ordering::SeqCst) {
            return;
        }
        let ip = peer.ip().to_canonical();
        let now = sh.now();
        if let Err(why) = lock(&sh.st).gate.open(ip, now) {
            log::debug!("collab: connection from {peer} refused at accept: {why:?}");
            let _ = s.shutdown(Shutdown::Both);
            continue;
        }
        let sh2 = sh.clone();
        let spawned = std::thread::Builder::new().name("collab-admit".into()).spawn(move || {
            let _slot = Slot { sh: sh2.clone(), ip };
            admit_one(&sh2, s, peer, ip);
        });
        if let Err(e) = spawned {
            log::warn!("collab: cannot start an admit thread: {e}");
            lock(&sh.st).gate.close(ip);
        }
    }
}

/// Gives the gate slot back when the admit thread ends, however it ends.
struct Slot {
    sh: Arc<Shared>,
    ip: IpAddr,
}

impl Drop for Slot {
    fn drop(&mut self) {
        lock(&self.sh.st).gate.close(self.ip);
    }
}

fn reply<W: std::io::Write>(w: &mut W, r: &JoinReply) -> bool {
    admit::write_message(w, &r.encode()).is_ok()
}

fn admit_one(sh: &Arc<Shared>, s: TcpStream, peer: SocketAddr, ip: IpAddr) {
    let failed = |why: &dyn fmt::Display| {
        log::info!("collab: handshake from {peer} failed: {why}");
        let now = sh.now();
        lock(&sh.st).gate.failed(ip, now);
        let _ = s.shutdown(Shutdown::Both);
    };
    if let Err(e) = super::tune(&s) {
        failed(&e);
        return;
    }
    // One deadline for the preamble, the handshake and the request together
    // a socket timeout restarts with every byte, so a peer that trickled bytes held a slot
    // for minutes). The deadline is enforced on handles of their own (`hs`, `rq`), cloned
    // before any timeout was set, so the handles the link keeps (`rs`, `stream`) never had
    // one: a Windows handle keeps its own, and a leftover one ended every session after 5 s.
    let clones = (s.try_clone(), s.try_clone(), s.try_clone(), s.try_clone(), s.try_clone());
    let (Ok(ctl), Ok(hs), Ok(rq), Ok(rs), Ok(stream)) = clones else {
        failed(&"cannot clone the socket");
        return;
    };
    let until = Arc::new(Mutex::new(Some(std::time::Instant::now() + sh.limits.handshake_timeout)));
    if let Err(e) = hs.set_write_timeout(Some(sh.limits.handshake_timeout)) {
        failed(&e);
        return;
    }
    let est = match noise::respond(&mut super::DeadlineStream::new(hs, until.clone()), &sh.session, &sh.secret) {
        Ok(e) => e,
        Err(e) => {
            failed(&e);
            return;
        }
    };
    let mut first = SecureReader::new(super::DeadlineStream::new(rq, until), est.transport.clone(), None);
    let req = match admit::read_message(&mut first).and_then(|b| JoinRequest::decode(&b).map_err(std::io::Error::other)) {
        Ok(q) => q,
        Err(e) => {
            failed(&e);
            return;
        }
    };
    // (Where the timeouts are per socket, Linux, the deadline's are cleared for all handles.)
    if rs.set_read_timeout(None).and_then(|_| stream.set_write_timeout(None)).is_err() {
        return;
    }
    let (r, mut w) = match super::socket_closer(&stream) {
        Ok(closer) => (
            SecureReader::continuing(rs, est.transport.clone(), Some(closer.clone()), first.records()),
            SecureWriter::new(stream, est.transport, Some(closer)),
        ),
        Err(e) => {
            failed(&e);
            return;
        }
    };
    drop(first);
    let code = est.security_code;
    // `{:?}` for both: a request's text never writes lines of its own into the log.
    log::info!("collab: join request from {peer} ({:?}, version {:?})", req.name, req.version);

    let own = (ferrum_remote_proto::version::PROTOCOL_VERSION, ferrum_remote_proto::version::MIN_COMPATIBLE);
    if let Err(e) = ferrum_remote_proto::version::check(own, (req.proto, req.min_compat)) {
        log::info!("collab: {peer} refused: {e}");
        reply(&mut w, &JoinReply::Rejected { reason: RejectReason::Version });
        return;
    }

    // Resume token: back without asking, or refused because the host removed it.
    if let Some(tok) = req.resume {
        let now = sh.now();
        let mut st = lock(&sh.st);
        let window = sh.limits.resume_window;
        let mut found = None;
        for (id, p) in &st.parts {
            if ct_eq(&p.token, &tok) {
                found = Some(*id);
            }
        }
        if let Some(id) = found {
            let full = sh.full(&st);
            let p = st.parts.get_mut(&id).expect("found above");
            // Single use, whatever the outcome.
            p.token = random();
            if p.removed {
                drop(st);
                log::info!("collab: removed participant {id} asked again from {peer}");
                reply(&mut w, &JoinReply::Rejected { reason: RejectReason::Removed });
                return;
            }
            let fresh = !p.connected && p.left_at.is_some_and(|t| now.saturating_sub(t) < window);
            if fresh && !full && !st.stopped {
                let p = st.parts.get_mut(&id).expect("found above");
                p.connected = true;
                p.left_at = None;
                let token = p.token;
                drop(st);
                let ok = reply(&mut w, &JoinReply::Accepted { participant: id, resume: token, host_name: sh.host_name.clone() });
                finish_admission(sh, ok, None, id, req, peer, code, true, r, w);
                return;
            }
        }
    }

    let (rx, ticket) = {
        let mut st = lock(&sh.st);
        if st.stopped {
            drop(st);
            reply(&mut w, &JoinReply::Rejected { reason: RejectReason::SessionEnded });
            return;
        }
        if st.gate.silenced(ip) {
            drop(st);
            log::info!("collab: request from {peer} dropped (rejected before)");
            let _ = ctl.shutdown(Shutdown::Both);
            return;
        }
        if sh.full(&st) {
            drop(st);
            reply(&mut w, &JoinReply::Rejected { reason: RejectReason::Full });
            return;
        }
        let (tx, rx): (Sender<Verdict>, Receiver<Verdict>) = crossbeam_channel::bounded(4);
        let id = st.next_ticket;
        st.next_ticket += 1;
        let info = JoinTicket { id, name: req.name.clone(), version: req.version.clone(), peer, security_code: code };
        let watch_tx = tx.clone();
        st.waiting.insert(id, Waiting { tx, info, shown: false });
        sh.show_more(&mut st);
        drop(st);
        let watch = ctl.try_clone();
        let spawned = watch.and_then(|ws| {
            std::thread::Builder::new().name("collab-watch".into()).spawn(move || {
                let _ = ws.peek(&mut [0u8; 1]);
                let _ = watch_tx.send(Verdict::Withdrawn);
            })
        });
        if spawned.is_err() {
            log::warn!("collab: cannot watch {peer} while the host decides");
        }
        (rx, id)
    };

    let verdict = rx.recv().unwrap_or(Verdict::Ended);
    let mut st = lock(&sh.st);
    if let Some(w) = st.waiting.remove(&ticket)
        && w.shown
    {
        st.shown -= 1;
        if matches!(verdict, Verdict::Withdrawn) {
            sh.push(&mut st, HostEvent::JoinWithdrawn { ticket });
            st.gate.withdrawn(ip);
        }
    }
    sh.show_more(&mut st);
    let verdict = if st.stopped && !matches!(verdict, Verdict::Withdrawn) { Verdict::Ended } else { verdict };
    match verdict {
        Verdict::Accept => {
            if sh.full(&st) || st.next_participant > u8::MAX as u16 {
                drop(st);
                reply(&mut w, &JoinReply::Rejected { reason: RejectReason::Full });
                return;
            }
            let id = st.next_participant as u8;
            st.next_participant += 1;
            let token: ResumeToken = random();
            st.parts.insert(id, Part { token, connected: true, left_at: None, removed: false });
            drop(st);
            let ok = reply(&mut w, &JoinReply::Accepted { participant: id, resume: token, host_name: sh.host_name.clone() });
            finish_admission(sh, ok, Some(ticket), id, req, peer, code, false, r, w);
        }
        Verdict::Reject => {
            st.gate.rejected(ip);
            drop(st);
            log::info!("collab: the host rejected {peer}");
            reply(&mut w, &JoinReply::Rejected { reason: RejectReason::ByHost });
        }
        Verdict::Withdrawn => {
            drop(st);
            log::info!("collab: {peer} withdrew its request");
            let _ = ctl.shutdown(Shutdown::Both);
        }
        Verdict::Ended => {
            drop(st);
            reply(&mut w, &JoinReply::Rejected { reason: RejectReason::SessionEnded });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_admission(
    sh: &Arc<Shared>,
    replied: bool,
    ticket: Option<u64>,
    participant: u8,
    req: JoinRequest,
    peer: SocketAddr,
    security_code: u32,
    resumed: bool,
    reader: SecureReader<TcpStream>,
    writer: SecureWriter<TcpStream>,
) {
    let now = sh.now();
    let mut st = lock(&sh.st);
    if !replied {
        // The guest went away between the decision and the answer.
        if let Some(p) = st.parts.get_mut(&participant) {
            p.connected = false;
            p.left_at = Some(now);
        }
        return;
    }
    st.gate.stats.admitted += 1;
    log::info!("collab: participant {participant} admitted from {peer}{}", if resumed { " (resumed)" } else { "" });
    let a = Admitted { ticket, participant, name: req.name, version: req.version, peer, security_code, resumed, reader, writer };
    sh.push(&mut st, HostEvent::Admitted(Box::new(a)));
}
