//! Sending: HTTP/1.1 through ureq, blocking, on the calling
//! worker. rustls with the ring provider; certificates checked against the OS trust store
//! (loaded once, on first use, on a worker) plus the template's CA file. No redirect is
//! followed, no body is decompressed, the body is read up to 8 MiB.

use std::path::Path;
use std::time::Duration;

/// The most of a response body that is read.
pub const MAX_READ: u64 = 8 << 20;

/// One request on the wire.
pub struct Wire<'a> {
    pub method: &'a str,
    pub url: &'a str,
    /// Every header, the credentials included.
    pub headers: &'a [(String, String)],
    pub body: Option<&'a [u8]>,
    /// The whole call.
    pub timeout: Duration,
    pub https: bool,
    pub ca_file: Option<&'a Path>,
}

/// A response read in full (at most [`MAX_READ`]).
pub struct RawResponse {
    pub status: u16,
    /// Lower-case names.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Why sending failed. Texts may quote the URL: the engine masks them.
#[derive(Debug)]
pub enum SendError {
    Timeout(String),
    Connect(String),
    /// Sent (or partly), no complete answer.
    Lost(String),
    Tls(String),
    /// The body passed [`MAX_READ`]; the connection was closed.
    TooLarge { status: u16, headers: Vec<(String, String)> },
    /// A `Content-Encoding` other than `identity`; the body was not read.
    Encoding { status: u16, headers: Vec<(String, String)>, encoding: String },
    /// The CA file could not be read.
    CaFile(String),
    Other(String),
}

/// The HTTP client: ureq agents per TLS configuration, the OS roots loaded once.
pub struct Client {
    os_roots: bool,
}

impl Client {
    pub fn new(os_roots: bool) -> Client {
        Client { os_roots }
    }

    pub fn send(&self, w: &Wire<'_>) -> Result<RawResponse, SendError> {
        let _ = (w, self.os_roots);
        todo!()
    }
}
