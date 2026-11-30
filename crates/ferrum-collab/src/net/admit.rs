//! Admission messages, exchanged inside the encrypted stream before
//! the link starts. Each is `len: u16 LE` + body, `len <= 1 024`. Fixed little-endian
//! encoding: `u16`, `u8`; a string is `u16` length + UTF-8; an option is a `u8` tag (0 or
//! 1) + the value. Bytes after the known fields are ignored (a newer peer's additions).
//!
//! ```text
//! JoinRequest  proto: u16, min_compat: u16, version: str, name: str, resume: opt [u8; 32]
//! JoinReply    0 = Accepted { participant: u8, resume: [u8; 32], host_name: str }
//!              1 = Rejected { reason: u8 }   1 host, 2 full, 3 version, 4 removed, 5 ended
//! ```

use std::fmt;
use std::io::{self, Read, Write};

/// Largest admission message body.
pub const MAX_ADMISSION_MESSAGE: usize = 1024;

/// A resume token (32 random bytes), issued on acceptance, single use.
pub type ResumeToken = [u8; 32];

#[derive(Clone, PartialEq, Eq)]
pub struct JoinRequest {
    pub proto: u16,
    pub min_compat: u16,
    pub version: String,
    pub name: String,
    pub resume: Option<ResumeToken>,
}

impl fmt::Debug for JoinRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JoinRequest")
            .field("proto", &self.proto)
            .field("min_compat", &self.min_compat)
            .field("version", &self.version)
            .field("name", &self.name)
            .field("resume", &self.resume.map(|_| "<redacted>"))
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectReason {
    ByHost,
    Full,
    Version,
    Removed,
    SessionEnded,
    /// A reason this version does not know.
    Other(u8),
}

impl RejectReason {
    pub fn code(self) -> u8 {
        match self {
            RejectReason::ByHost => 1,
            RejectReason::Full => 2,
            RejectReason::Version => 3,
            RejectReason::Removed => 4,
            RejectReason::SessionEnded => 5,
            RejectReason::Other(c) => c,
        }
    }

    pub fn from_code(c: u8) -> RejectReason {
        match c {
            1 => RejectReason::ByHost,
            2 => RejectReason::Full,
            3 => RejectReason::Version,
            4 => RejectReason::Removed,
            5 => RejectReason::SessionEnded,
            c => RejectReason::Other(c),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum JoinReply {
    Accepted { participant: u8, resume: ResumeToken, host_name: String },
    Rejected { reason: RejectReason },
}

impl fmt::Debug for JoinReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JoinReply::Accepted { participant, host_name, .. } => f
                .debug_struct("Accepted")
                .field("participant", participant)
                .field("resume", &"<redacted>")
                .field("host_name", host_name)
                .finish(),
            JoinReply::Rejected { reason } => f.debug_struct("Rejected").field("reason", reason).finish(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodecError(pub &'static str);

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "malformed admission message: {}", self.0)
    }
}

impl std::error::Error for CodecError {}

struct Rd<'a>(&'a [u8]);

impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], CodecError> {
        if self.0.len() < n {
            return Err(CodecError("truncated"));
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, CodecError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, CodecError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn str(&mut self) -> Result<String, CodecError> {
        let n = self.u16()? as usize;
        let b = self.take(n)?;
        std::str::from_utf8(b).map(str::to_string).map_err(|_| CodecError("invalid UTF-8"))
    }
    fn token(&mut self) -> Result<ResumeToken, CodecError> {
        let mut t = [0u8; 32];
        t.copy_from_slice(self.take(32)?);
        Ok(t)
    }
}

fn put_str(v: &mut Vec<u8>, s: &str) {
    // Longer strings cannot fit a message anyway; `write_message` refuses the result.
    let b = &s.as_bytes()[..s.len().min(u16::MAX as usize)];
    v.extend_from_slice(&(b.len() as u16).to_le_bytes());
    v.extend_from_slice(b);
}

impl JoinRequest {
    pub fn encode(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(64);
        v.extend_from_slice(&self.proto.to_le_bytes());
        v.extend_from_slice(&self.min_compat.to_le_bytes());
        put_str(&mut v, &self.version);
        put_str(&mut v, &self.name);
        match &self.resume {
            None => v.push(0),
            Some(t) => {
                v.push(1);
                v.extend_from_slice(t);
            }
        }
        v
    }

    pub fn decode(b: &[u8]) -> Result<JoinRequest, CodecError> {
        if b.len() > MAX_ADMISSION_MESSAGE {
            return Err(CodecError("too long"));
        }
        let mut r = Rd(b);
        let proto = r.u16()?;
        let min_compat = r.u16()?;
        let version = r.str()?;
        let name = r.str()?;
        let resume = match r.u8()? {
            0 => None,
            1 => Some(r.token()?),
            _ => return Err(CodecError("option tag")),
        };
        Ok(JoinRequest { proto, min_compat, version, name, resume })
    }
}

impl JoinReply {
    pub fn encode(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(48);
        match self {
            JoinReply::Accepted { participant, resume, host_name } => {
                v.push(0);
                v.push(*participant);
                v.extend_from_slice(resume);
                put_str(&mut v, host_name);
            }
            JoinReply::Rejected { reason } => {
                v.push(1);
                v.push(reason.code());
            }
        }
        v
    }

    pub fn decode(b: &[u8]) -> Result<JoinReply, CodecError> {
        if b.len() > MAX_ADMISSION_MESSAGE {
            return Err(CodecError("too long"));
        }
        let mut r = Rd(b);
        match r.u8()? {
            0 => {
                let participant = r.u8()?;
                let resume = r.token()?;
                let host_name = r.str()?;
                Ok(JoinReply::Accepted { participant, resume, host_name })
            }
            1 => Ok(JoinReply::Rejected { reason: RejectReason::from_code(r.u8()?) }),
            _ => Err(CodecError("reply kind")),
        }
    }
}

/// Write one length-prefixed message and flush (one record on a secure stream).
pub fn write_message<W: Write>(w: &mut W, body: &[u8]) -> io::Result<()> {
    if body.len() > MAX_ADMISSION_MESSAGE {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "admission message over 1 KiB"));
    }
    let mut v = Vec::with_capacity(2 + body.len());
    v.extend_from_slice(&(body.len() as u16).to_le_bytes());
    v.extend_from_slice(body);
    w.write_all(&v)?;
    w.flush()
}

/// Read one length-prefixed message (refused over 1 KiB before reading the body).
pub fn read_message<R: Read>(r: &mut R) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 2];
    r.read_exact(&mut len)?;
    let len = u16::from_le_bytes(len) as usize;
    if len > MAX_ADMISSION_MESSAGE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "admission message over 1 KiB"));
    }
    let mut v = vec![0u8; len];
    r.read_exact(&mut v)?;
    Ok(v)
}
