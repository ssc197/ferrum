//! The preamble and the Noise handshake.
//!
//! 1. Guest to host, clear: `FERRUMCB`, `u16 LE` wire version (1), the 16-byte
//!    `SessionId`. The host closes without an answer if any of it is not its own.
//! 2. `Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s`, prologue = the preamble bytes,
//!    `psk = BLAKE2s-256(key = secret, "ferrum-collab v1 psk" || SessionId)`. Message 1
//!    guest to host (`psk, e`), message 2 host to guest (`e, ee`), empty payloads, each sent
//!    as `len: u16 LE` + bytes with `len <= 128`. A first message made without the secret
//!    fails to authenticate and the host answers nothing.
//! 3. The security code is the first 4 bytes of the handshake hash as a little-endian
//!    `u32`, modulo 1 000 000: equal on both sides exactly when nobody sits in between.

use crate::keys::{Secret, SessionId, wipe};
use blake2::digest::{KeyInit, Mac};
use snow::{HandshakeState, StatelessTransportState};
use std::fmt;
use std::io::{self, Read, Write};
use std::sync::Arc;

pub const NOISE_PARAMS: &str = "Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s";
pub const MAGIC: [u8; 8] = *b"FERRUMCB";
pub const WIRE_VERSION: u16 = 1;
pub const PREAMBLE_LEN: usize = 8 + 2 + 16;
/// Largest handshake message accepted (both are 48 bytes with empty payloads).
pub const MAX_HANDSHAKE_MESSAGE: usize = 128;
const PSK_LABEL: &[u8] = b"ferrum-collab v1 psk";

/// A finished handshake: the shared transport keys and the security code.
pub struct Established {
    pub transport: Arc<StatelessTransportState>,
    pub security_code: u32,
}

impl fmt::Debug for Established {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Established").field("security_code", &self.security_code).finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub enum HandshakeError {
    /// The socket failed or timed out.
    Io(io::Error),
    /// The peer closed before the handshake completed.
    Closed,
    /// Not a collaboration preamble (another protocol, garbage).
    BadPreamble,
    /// A collaboration preamble of another wire version.
    Version(u16),
    /// The session id is not the host's.
    WrongSession,
    /// A handshake message failed to authenticate: the peer does not hold the secret, or
    /// the message was forged.
    Authentication,
    /// A handshake message of a length the protocol never sends.
    Malformed(&'static str),
}

impl fmt::Display for HandshakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HandshakeError::Io(e) => write!(f, "{e}"),
            HandshakeError::Closed => write!(f, "the peer closed the connection during the handshake"),
            HandshakeError::BadPreamble => write!(f, "not a collaboration connection"),
            HandshakeError::Version(v) => write!(f, "wire version {v}"),
            HandshakeError::WrongSession => write!(f, "unknown session"),
            HandshakeError::Authentication => write!(f, "handshake failed to authenticate"),
            HandshakeError::Malformed(w) => write!(f, "malformed handshake: {w}"),
        }
    }
}

impl From<io::Error> for HandshakeError {
    fn from(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::UnexpectedEof { HandshakeError::Closed } else { HandshakeError::Io(e) }
    }
}

pub fn preamble(sid: &SessionId) -> [u8; PREAMBLE_LEN] {
    let mut p = [0u8; PREAMBLE_LEN];
    p[..8].copy_from_slice(&MAGIC);
    p[8..10].copy_from_slice(&WIRE_VERSION.to_le_bytes());
    p[10..].copy_from_slice(&sid.0);
    p
}

/// `BLAKE2s-256(key = secret, "ferrum-collab v1 psk" || SessionId)`.
pub fn derive_psk(secret: &Secret, sid: &SessionId) -> [u8; 32] {
    let mut m = <blake2::Blake2sMac256 as KeyInit>::new_from_slice(secret.expose()).expect("a 32-byte key is valid for BLAKE2s");
    m.update(PSK_LABEL);
    m.update(&sid.0);
    m.finalize().into_bytes().into()
}

/// Six digits with a space in the middle (`493 201`), as both sides show it.
pub fn format_security_code(code: u32) -> String {
    let c = code % 1_000_000;
    format!("{:03} {:03}", c / 1000, c % 1000)
}

fn build(sid: &SessionId, secret: &Secret, initiator: bool) -> Result<HandshakeState, HandshakeError> {
    let mut psk = derive_psk(secret, sid);
    let pre = preamble(sid);
    let params = NOISE_PARAMS.parse().map_err(|_| HandshakeError::Malformed("noise parameters"))?;
    let b = snow::Builder::new(params).psk(0, &psk).and_then(|b| b.prologue(&pre));
    let hs = b.and_then(|b| if initiator { b.build_initiator() } else { b.build_responder() });
    wipe(&mut psk);
    hs.map_err(|_| HandshakeError::Malformed("noise setup"))
}

/// The guest's handshake state, before any byte is sent (tests and a man in the middle
/// use it to craft messages).
pub fn initiator(sid: &SessionId, secret: &Secret) -> Result<HandshakeState, HandshakeError> {
    build(sid, secret, true)
}

fn finish(hs: HandshakeState) -> Result<Established, HandshakeError> {
    let h = hs.get_handshake_hash();
    let security_code = u32::from_le_bytes([h[0], h[1], h[2], h[3]]) % 1_000_000;
    let t = hs.into_stateless_transport_mode().map_err(|_| HandshakeError::Malformed("handshake not finished"))?;
    Ok(Established { transport: Arc::new(t), security_code })
}

fn read_message<S: Read>(s: &mut S, buf: &mut [u8; MAX_HANDSHAKE_MESSAGE]) -> Result<usize, HandshakeError> {
    let mut len = [0u8; 2];
    s.read_exact(&mut len)?;
    let len = u16::from_le_bytes(len) as usize;
    if len == 0 || len > MAX_HANDSHAKE_MESSAGE {
        return Err(HandshakeError::Malformed("message length"));
    }
    s.read_exact(&mut buf[..len])?;
    Ok(len)
}

fn write_message<S: Write>(s: &mut S, msg: &[u8]) -> Result<(), HandshakeError> {
    let mut v = Vec::with_capacity(2 + msg.len());
    v.extend_from_slice(&(msg.len() as u16).to_le_bytes());
    v.extend_from_slice(msg);
    s.write_all(&v)?;
    s.flush()?;
    Ok(())
}

/// The guest's side: preamble, message 1, message 2. The caller bounds the time (socket
/// timeouts).
pub fn initiate<S: Read + Write>(s: &mut S, sid: &SessionId, secret: &Secret) -> Result<Established, HandshakeError> {
    let mut hs = initiator(sid, secret)?;
    let mut buf = [0u8; MAX_HANDSHAKE_MESSAGE];
    let n = hs.write_message(&[], &mut buf).map_err(|_| HandshakeError::Malformed("message 1"))?;
    let mut first = Vec::with_capacity(PREAMBLE_LEN + 2 + n);
    first.extend_from_slice(&preamble(sid));
    first.extend_from_slice(&(n as u16).to_le_bytes());
    first.extend_from_slice(&buf[..n]);
    s.write_all(&first)?;
    s.flush()?;
    let n = read_message(s, &mut buf)?;
    let mut payload = [0u8; MAX_HANDSHAKE_MESSAGE];
    hs.read_message(&buf[..n], &mut payload).map_err(|_| HandshakeError::Authentication)?;
    finish(hs)
}

/// The host's side: checks the preamble against its own session, reads message 1 (which
/// authenticates the guest's knowledge of the secret), answers message 2. On any error
/// nothing has been sent: the caller closes the connection.
pub fn respond<S: Read + Write>(s: &mut S, sid: &SessionId, secret: &Secret) -> Result<Established, HandshakeError> {
    let mut pre = [0u8; PREAMBLE_LEN];
    s.read_exact(&mut pre)?;
    if pre[..8] != MAGIC {
        return Err(HandshakeError::BadPreamble);
    }
    let v = u16::from_le_bytes([pre[8], pre[9]]);
    if v != WIRE_VERSION {
        return Err(HandshakeError::Version(v));
    }
    if pre[10..] != sid.0 {
        return Err(HandshakeError::WrongSession);
    }
    let mut hs = build(sid, secret, false)?;
    let mut buf = [0u8; MAX_HANDSHAKE_MESSAGE];
    let n = read_message(s, &mut buf)?;
    let mut payload = [0u8; MAX_HANDSHAKE_MESSAGE];
    hs.read_message(&buf[..n], &mut payload).map_err(|_| HandshakeError::Authentication)?;
    let n = hs.write_message(&[], &mut buf).map_err(|_| HandshakeError::Malformed("message 2"))?;
    write_message(s, &buf[..n])?;
    finish(hs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn psk_depends_on_secret_and_session() {
        let s1 = Secret::from_bytes([1; 32]);
        let s2 = Secret::from_bytes([2; 32]);
        let a = SessionId([7; 16]);
        let b = SessionId([8; 16]);
        assert_ne!(derive_psk(&s1, &a), derive_psk(&s2, &a));
        assert_ne!(derive_psk(&s1, &a), derive_psk(&s1, &b));
        assert_eq!(derive_psk(&s1, &a), derive_psk(&s1, &a));
    }

    #[test]
    fn preamble_layout() {
        let p = preamble(&SessionId([0xee; 16]));
        assert_eq!(&p[..8], b"FERRUMCB");
        assert_eq!(&p[8..10], &[1, 0]);
        assert_eq!(&p[10..], &[0xee; 16]);
    }

    #[test]
    fn in_memory_handshake_messages_are_48_bytes() {
        let (sid, sec) = (SessionId([3; 16]), Secret::from_bytes([4; 32]));
        let mut i = build(&sid, &sec, true).unwrap();
        let mut r = build(&sid, &sec, false).unwrap();
        let (mut m1, mut m2, mut p) = ([0u8; 128], [0u8; 128], [0u8; 128]);
        let n1 = i.write_message(&[], &mut m1).unwrap();
        assert_eq!(n1, 48);
        r.read_message(&m1[..n1], &mut p).unwrap();
        let n2 = r.write_message(&[], &mut m2).unwrap();
        assert_eq!(n2, 48);
        i.read_message(&m2[..n2], &mut p).unwrap();
        assert_eq!(i.get_handshake_hash(), r.get_handshake_hash());
    }
}
