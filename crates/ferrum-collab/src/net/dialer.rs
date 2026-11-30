//! The guest's side of the transport: connect to the first
//! address that answers, handshake, send the `JoinRequest`, wait for the host's decision
//! without a deadline. One `collab-join` thread per attempt; events through a queue and a
//! [`Waker`]. [`Join::cancel`] (or dropping the `Join` before it finished) closes the
//! socket, which the host sees as a withdrawn request.

use super::admit::{self, JoinReply, JoinRequest, RejectReason, ResumeToken};
use super::noise::{self, HandshakeError};
use super::record::{SecureReader, SecureWriter};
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

/// Admitted: start the link (`ferrum_remote::Connection::over_stream`) on the halves.
pub struct Joined {
    pub participant: u8,
    pub resume: ResumeToken,
    pub host_name: String,
    pub security_code: u32,
    pub peer: SocketAddr,
    pub reader: SecureReader<TcpStream>,
    pub writer: SecureWriter<TcpStream>,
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
    /// The socket while the attempt runs (cleared when it is handed over).
    sock: Mutex<Option<TcpStream>>,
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

impl Join {
    pub fn start(cfg: JoinConfig, waker: Waker) -> Join {
        let inner = Arc::new(Inner {
            events: Mutex::new(VecDeque::new()),
            sock: Mutex::new(None),
            cancelled: AtomicBool::new(false),
            done: AtomicBool::new(false),
            waker,
        });
        let i2 = inner.clone();
        let spawned = std::thread::Builder::new().name("collab-join".into()).spawn(move || {
            let out = run(&i2, &cfg);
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
        if let Some(s) = lock(&self.inner.sock).as_ref() {
            let _ = s.shutdown(Shutdown::Both);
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
    *lock(&inner.sock) = Some(s.try_clone().map_err(to_io)?);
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
    let (mut r, mut w) = super::secure_halves(s, est.transport).map_err(to_io)?;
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
