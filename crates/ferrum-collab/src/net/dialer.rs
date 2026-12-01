//! The guest's side of the transport: connect to the first
//! address that answers, handshake, send the `JoinRequest`, wait for the host's decision
//! without a deadline. One `collab-join` thread per attempt; events through a queue and a
//! [`Waker`]. [`Join::cancel`] (or dropping the `Join` before it finished) closes the
//! socket, which the host sees as a withdrawn request.
//!
//! the stream is TCP ([`Join::start`]) or the stdio of `ssh -W` ([`Join::start_ssh`],
//! `super::ssh`); everything from the preamble up is the same. Over ssh the handshake has no
//! socket timeout: ssh's own `ConnectTimeout` bounds the connect, and cancelling ends ssh.

use super::admit::{self, JoinReply, JoinRequest, RejectReason, ResumeToken};
use super::noise::{self, HandshakeError};
use super::record::{Closer, SecureReader, SecureWriter};
use super::ssh::{SshRoute, Tunnel};
use crate::Waker;
use crate::keys::{Secret, SessionId};
use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// The handshake's socket timeout on the guest's side too (a host that accepts and then
/// says nothing).
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Participants of a session at most (the host included), for the "full" message.
pub const MAX_PARTICIPANTS_TEXT: usize = 8;

#[derive(Clone, Debug)]
pub struct JoinConfig {
    /// The host's addresses, most preferred first (from the invite link).
    pub addrs: Vec<SocketAddr>,
    pub session: SessionId,
    pub secret: Secret,
    pub request: JoinRequest,
    /// Per address.
    pub connect_timeout: Duration,
    /// Source address to connect from (`None`: the system's choice).
    pub bind: Option<IpAddr>,
}

/// The decrypted stream's halves, whatever carries it (TCP, or ssh's stdio).
pub type BoxRead = Box<dyn io::Read + Send>;
pub type BoxWrite = Box<dyn io::Write + Send>;

/// Admitted: start the link (`ferrum_remote::Connection::over_stream`) on the halves.
pub struct Joined {
    pub participant: u8,
    pub resume: ResumeToken,
    pub host_name: String,
    pub security_code: u32,
    /// The host's address (through ssh: `127.0.0.1:<port>` on the ssh destination).
    pub peer: SocketAddr,
    pub reader: SecureReader<BoxRead>,
    pub writer: SecureWriter<BoxWrite>,
}

impl fmt::Debug for Joined {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Joined")
            .field("participant", &self.participant)
            .field("host_name", &self.host_name)
            .field("peer", &self.peer)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JoinError {
    /// No address answered (the detail is the last connect error).
    Unreachable(String),
    /// The host closed without a word during the handshake: wrong or stale secret, or a
    /// session id it does not know.
    LinkInvalid,
    Rejected(RejectReason),
    /// The host's bytes made no sense.
    Protocol(String),
    /// The host closed the connection after the handshake without an answer.
    Closed,
    Cancelled,
    /// Through ssh: ssh needs the user (host key, password, 2FA): sign in in the terminal,
    /// then join again (the detail is ssh's message).
    SshSignIn(String),
    /// Through ssh: ssh failed (resolve, refused, the forward refused...): ssh's message.
    Ssh(String),
}

impl fmt::Display for JoinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JoinError::Unreachable(_) => f.write_str(
                "Could not reach the host of this collaboration session. Check that you are on the same network (or Tailscale network) as the host and that the host's firewall allows Ferrum.",
            ),
            JoinError::LinkInvalid => f.write_str("This collaboration session link is no longer valid."),
            JoinError::Rejected(RejectReason::ByHost) => f.write_str("The host did not accept your request to join."),
            JoinError::Rejected(RejectReason::Full) => {
                write!(f, "This collaboration session is full ({MAX_PARTICIPANTS_TEXT} participants).")
            }
            JoinError::Rejected(RejectReason::Version) => {
                f.write_str("The host runs a different Ferrum version. Update the older of the two.")
            }
            JoinError::Rejected(RejectReason::Removed) => f.write_str("The host removed you from the collaboration session."),
            JoinError::Rejected(RejectReason::SessionEnded) => f.write_str("The collaboration session has ended."),
            JoinError::Rejected(RejectReason::Other(c)) => write!(f, "The host refused the request (reason {c})."),
            JoinError::Protocol(m) => write!(f, "The host's answer was not understood ({m})."),
            JoinError::Closed => f.write_str("The host closed the connection."),
            JoinError::Cancelled => f.write_str("Joining was cancelled."),
            JoinError::SshSignIn(why) => write!(f, "ssh needs you to sign in ({why})."),
            JoinError::Ssh(why) => write!(f, "Could not reach the host of this collaboration session through ssh: {why}"),
        }
    }
}

impl std::error::Error for JoinError {}

#[derive(Debug)]
pub enum JoinEvent {
    /// The encrypted connection exists: show the security code while the host decides.
    Connected { peer: SocketAddr, security_code: u32 },
    Accepted(Box<Joined>),
    Failed(JoinError),
}

struct Inner {
    events: Mutex<VecDeque<JoinEvent>>,
    /// Closes the attempt's stream while it runs (cleared when it is handed over): the
    /// socket's shutdown, or ending ssh.
    sock: Mutex<Option<Closer>>,
    cancelled: AtomicBool,
    done: AtomicBool,
    waker: Waker,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Inner {
    fn push(&self, e: JoinEvent) {
        lock(&self.events).push_back(e);
        (self.waker)();
    }
}

/// One attempt to join.
pub struct Join {
    inner: Arc<Inner>,
}

/// Where an attempt connects.
enum Route {
    Tcp,
    Ssh(SshRoute),
}

impl Join {
    pub fn start(cfg: JoinConfig, waker: Waker) -> Join {
        Self::start_route(cfg, Route::Tcp, waker)
    }

    /// Join through `ssh -W`: `cfg.addrs` is not used.
    pub fn start_ssh(cfg: JoinConfig, route: SshRoute, waker: Waker) -> Join {
        Self::start_route(cfg, Route::Ssh(route), waker)
    }

    fn start_route(cfg: JoinConfig, route: Route, waker: Waker) -> Join {
        let inner = Arc::new(Inner {
            events: Mutex::new(VecDeque::new()),
            sock: Mutex::new(None),
            cancelled: AtomicBool::new(false),
            done: AtomicBool::new(false),
            waker,
        });
        let i2 = inner.clone();
        let spawned = std::thread::Builder::new().name("collab-join".into()).spawn(move || {
            let out = match &route {
                Route::Tcp => run(&i2, &cfg),
                Route::Ssh(r) => run_ssh(&i2, &cfg, r),
            };
            i2.done.store(true, Ordering::SeqCst);
            match out {
                Ok(j) => i2.push(JoinEvent::Accepted(Box::new(j))),
                Err(e) => {
                    let e = if i2.cancelled.load(Ordering::SeqCst) { JoinError::Cancelled } else { e };
                    log::info!("collab: joining failed: {e:?}");
                    i2.push(JoinEvent::Failed(e));
                }
            }
        });
        if let Err(e) = spawned {
            inner.done.store(true, Ordering::SeqCst);
            inner.push(JoinEvent::Failed(JoinError::Unreachable(format!("cannot start a thread: {e}"))));
        }
        Join { inner }
    }

    pub fn poll(&self) -> Vec<JoinEvent> {
        lock(&self.inner.events).drain(..).collect()
    }

    /// Give up: closes the socket (the host withdraws the request); the attempt ends with
    /// `Failed(Cancelled)`. No effect once it finished.
    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::SeqCst);
        if let Some(close) = lock(&self.inner.sock).as_ref() {
            close();
        }
    }
}

impl Drop for Join {
    fn drop(&mut self) {
        if !self.inner.done.load(Ordering::SeqCst) {
            self.cancel();
        }
    }
}

fn connect(addr: SocketAddr, bind: Option<IpAddr>, timeout: Duration) -> io::Result<TcpStream> {
    let s = socket2::Socket::new(socket2::Domain::for_address(addr), socket2::Type::STREAM, Some(socket2::Protocol::TCP))?;
    if let Some(ip) = bind {
        s.bind(&SocketAddr::new(ip, 0).into())?;
    }
    s.connect_timeout(&addr.into(), timeout)?;
    Ok(s.into())
}

fn handshake_error(e: HandshakeError) -> JoinError {
    match e {
        HandshakeError::Closed => JoinError::LinkInvalid,
        HandshakeError::Io(e) => match e.kind() {
            // A host that closes with our bytes unread resets the connection.
            io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted | io::ErrorKind::BrokenPipe => JoinError::LinkInvalid,
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => JoinError::Unreachable("the host did not answer".into()),
            _ => JoinError::Protocol(e.to_string()),
        },
        other => JoinError::Protocol(other.to_string()),
    }
}

fn run(inner: &Inner, cfg: &JoinConfig) -> Result<Joined, JoinError> {
    let mut last = "no address".to_string();
    let mut found = None;
    for &a in &cfg.addrs {
        if inner.cancelled.load(Ordering::SeqCst) {
            return Err(JoinError::Cancelled);
        }
        match connect(a, cfg.bind, cfg.connect_timeout) {
            Ok(s) => {
                found = Some((s, a));
                break;
            }
            Err(e) => {
                log::info!("collab: cannot connect to {a}: {e}");
                last = format!("{a}: {e}");
            }
        }
    }
    let Some((s, peer)) = found else { return Err(JoinError::Unreachable(last)) };
    let to_io = |e: io::Error| JoinError::Protocol(e.to_string());
    let sock = s.try_clone().map_err(to_io)?;
    *lock(&inner.sock) = Some(Arc::new(move || {
        let _ = sock.shutdown(Shutdown::Both);
    }));
    if inner.cancelled.load(Ordering::SeqCst) {
        return Err(JoinError::Cancelled);
    }
    super::tune(&s).map_err(to_io)?;
    s.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).and_then(|_| s.set_write_timeout(Some(HANDSHAKE_TIMEOUT))).map_err(to_io)?;
    let est = noise::initiate(&mut &s, &cfg.session, &cfg.secret).map_err(handshake_error)?;
    let code = est.security_code;
    inner.push(JoinEvent::Connected { peer, security_code: code });
    // The host decides without a deadline; cancelling closes the socket.
    s.set_read_timeout(None).and_then(|_| s.set_write_timeout(None)).map_err(to_io)?;
    let closer = super::socket_closer(&s).map_err(to_io)?;
    let rs = s.try_clone().map_err(to_io)?;
    let r = SecureReader::new(Box::new(rs) as BoxRead, est.transport.clone(), Some(closer.clone()));
    let w = SecureWriter::new(Box::new(s) as BoxWrite, est.transport, Some(closer));
    admit(inner, cfg, peer, code, r, w)
}

/// The `JoinRequest` and the host's answer, on the secure stream.
fn admit(inner: &Inner, cfg: &JoinConfig, peer: SocketAddr, code: u32, mut r: SecureReader<BoxRead>, mut w: SecureWriter<BoxWrite>) -> Result<Joined, JoinError> {
    admit::write_message(&mut w, &cfg.request.encode()).map_err(|_| JoinError::Closed)?;
    let body = admit::read_message(&mut r).map_err(|e| match e.kind() {
        io::ErrorKind::InvalidData => JoinError::Protocol(e.to_string()),
        _ => JoinError::Closed,
    })?;
    match JoinReply::decode(&body).map_err(|e| JoinError::Protocol(e.to_string()))? {
        JoinReply::Accepted { participant, resume, host_name } => {
            // Hand the socket over: neither cancel nor drop may close it from now on.
            lock(&inner.sock).take();
            if inner.cancelled.load(Ordering::SeqCst) {
                return Err(JoinError::Cancelled);
            }
            log::info!("collab: admitted as participant {participant}");
            Ok(Joined { participant, resume, host_name, security_code: code, peer, reader: r, writer: w })
        }
        JoinReply::Rejected { reason } => Err(JoinError::Rejected(reason)),
    }
}

/// Through `ssh -W`: ssh's stdio is the stream. A failure before admission is
/// explained by how ssh ended (its exit code 255 and stderr: sign-in needed, or its message).
fn run_ssh(inner: &Inner, cfg: &JoinConfig, route: &SshRoute) -> Result<Joined, JoinError> {
    if inner.cancelled.load(Ordering::SeqCst) {
        return Err(JoinError::Cancelled);
    }
    let peer = SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), route.port);
    let (tunnel, mut duplex) = Tunnel::spawn(route).map_err(|e| JoinError::Ssh(format!("ssh: {e}")))?;
    *lock(&inner.sock) = Some(tunnel.interrupt());
    // A failure while ssh is the stream: ssh's own reason wins over what the bytes said.
    let explain = |tunnel: Tunnel, e: JoinError| -> JoinError {
        if inner.cancelled.load(Ordering::SeqCst) {
            return JoinError::Cancelled;
        }
        match tunnel.outcome() {
            Some((Some(255), err)) => match ferrum_remote::launcher::classify_ssh_failure(&err) {
                ferrum_remote::launcher::SshFailure::NeedsUser(why) => JoinError::SshSignIn(why),
                ferrum_remote::launcher::SshFailure::Other(why) => JoinError::Ssh(why),
            },
            Some((code, err)) if !err.trim().is_empty() && matches!(e, JoinError::LinkInvalid | JoinError::Closed | JoinError::Protocol(_)) && code != Some(0) => {
                JoinError::Ssh(err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string())
            }
            _ => e,
        }
    };
    if inner.cancelled.load(Ordering::SeqCst) {
        drop(explain(tunnel, JoinError::Cancelled));
        return Err(JoinError::Cancelled);
    }
    // The handshake's deadline (TCP has its socket timeout): a thread that ends ssh if
    // the host has not answered by then. It lives only during the handshake.
    let (done_tx, done_rx) = crossbeam_channel::bounded::<()>(1);
    let timed_out = Arc::new(AtomicBool::new(false));
    {
        let (stop, timed_out, limit) = (tunnel.interrupt(), timed_out.clone(), route.handshake_timeout);
        let _ = std::thread::Builder::new().name("collab-ssh-deadline".into()).spawn(move || {
            if let Err(crossbeam_channel::RecvTimeoutError::Timeout) = done_rx.recv_timeout(limit) {
                timed_out.store(true, Ordering::SeqCst);
                stop();
            }
        });
    }
    let hs = noise::initiate(&mut duplex, &cfg.session, &cfg.secret);
    let _ = done_tx.send(());
    let est = match hs {
        Ok(e) => e,
        Err(_) if timed_out.load(Ordering::SeqCst) => {
            drop(tunnel);
            return Err(JoinError::Ssh(format!("the host did not answer through ssh within {} s", route.handshake_timeout.as_secs().max(1))));
        }
        Err(e) => return Err(explain(tunnel, handshake_error(e))),
    };
    let code = est.security_code;
    inner.push(JoinEvent::Connected { peer, security_code: code });
    let killer = tunnel.killer();
    let super::ssh::Duplex { r, w } = duplex;
    let r: BoxRead = Box::new(r);
    let w: BoxWrite = Box::new(w);
    let r = SecureReader::new(r, est.transport.clone(), Some(killer.clone()));
    let w = SecureWriter::new(w, est.transport, Some(killer));
    match admit(inner, cfg, peer, code, r, w) {
        Ok(j) => {
            // From now on ssh lives as long as the link (the writer's closer ends it).
            drop(tunnel);
            Ok(j)
        }
        Err(e) => Err(explain(tunnel, e)),
    }
}
