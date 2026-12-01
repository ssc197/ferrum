//! The secure transport of a collaboration session.
//!
//! ```text
//!  application messages   ferrum-remote-proto Msg on channels
//!  multiplexing           ferrum_remote_proto::link::Link
//!  encryption             record: SecureReader / SecureWriter (ChaCha20-Poly1305 records)
//!  admission              admit: JoinRequest / JoinReply inside the encrypted stream
//!  handshake              noise: Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s, psk from the link
//!  preamble               "FERRUMCB" + u16 version + SessionId, clear
//!  stream                 TCP, or the stdio of `ssh -W` ([`ssh`])
//! ```
//!
//! [`listener::Listener`] is the host's side: one `collab-accept` thread blocked in
//! `accept`, one `collab-admit` thread per connection until it is admitted or closed (plus a
//! `collab-watch` thread while the host decides, blocked in a socket peek, that notices a
//! guest who gives up). [`dialer::Join`] is the guest's side: one `collab-join` thread.
//! After admission both sides hold a [`record::SecureReader`] / [`record::SecureWriter`]
//! pair to start a `Link` on (the guest wraps it in `ferrum_remote::Connection::over_stream`).
//! No thread has a timer: the only timeouts are socket timeouts during the handshake
//! (5 s) and the connect. Dead peers are found by the kernel's TCP keepalive (idle 30 s,
//! interval 10 s, 3 probes), which costs the process no wakeup.

pub mod admit;
pub mod dialer;
pub mod limits;
pub mod listener;
pub mod noise;
pub mod record;
pub mod ssh;

use std::net::TcpStream;
use std::time::Duration;

/// TCP keepalive: first probe after this much silence.
pub const KEEPALIVE_IDLE: Duration = Duration::from_secs(30);
/// TCP keepalive: between probes.
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
/// TCP keepalive: unanswered probes before the kernel reports the connection dead.
pub const KEEPALIVE_PROBES: u32 = 3;

/// `TCP_NODELAY` and the keepalive parameters, on both sides of every connection.
pub(crate) fn tune(s: &TcpStream) -> std::io::Result<()> {
    s.set_nodelay(true)?;
    let ka = socket2::TcpKeepalive::new().with_time(KEEPALIVE_IDLE).with_interval(KEEPALIVE_INTERVAL);
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    let ka = ka.with_retries(KEEPALIVE_PROBES);
    socket2::SockRef::from(s).set_tcp_keepalive(&ka)
}

/// A closer that shuts the socket down in both directions: what the record layer calls on
/// a forged record and when its writer is dropped, so the blocked reader of the other
/// half wakes up and the peer sees the end.
pub(crate) fn socket_closer(s: &TcpStream) -> std::io::Result<record::Closer> {
    let s = s.try_clone()?;
    Ok(std::sync::Arc::new(move || {
        let _ = s.shutdown(std::net::Shutdown::Both);
    }))
}

/// The host's socket during admission: reads end at an absolute deadline (the handshake
/// time"), not after each read's own timeout, so a peer that trickles a byte at a time
/// (or empty records) cannot hold an admission slot past it. The deadline
/// is cleared once the request has been read; then the socket blocks as any other.
pub struct DeadlineStream {
    s: TcpStream,
    until: std::sync::Arc<std::sync::Mutex<Option<std::time::Instant>>>,
}

impl DeadlineStream {
    pub(crate) fn new(s: TcpStream, until: std::sync::Arc<std::sync::Mutex<Option<std::time::Instant>>>) -> DeadlineStream {
        DeadlineStream { s, until }
    }
}

impl std::io::Read for DeadlineStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let until = *self.until.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = until {
            let left = t.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "handshake time is over"));
            }
            self.s.set_read_timeout(Some(left))?;
        }
        std::io::Read::read(&mut self.s, buf)
    }
}

impl std::io::Write for DeadlineStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        std::io::Write::write(&mut self.s, buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        std::io::Write::flush(&mut self.s)
    }
}
