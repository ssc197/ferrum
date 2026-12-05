//! Sending: HTTP/1.1 through ureq, blocking, on the calling
//! worker. rustls with the ring provider; certificates checked against the OS trust store
//! (loaded once, on first use, on a worker) plus the template's CA file. No redirect is
//! followed, no body is decompressed, the body is read up to 8 MiB (an OpenAPI document: 16
//! MiB).
//!
//! One ureq agent per (scheme, CA file content, timeout), built on first use: an agent
//! caches its rustls configuration, so the OS roots are not re-parsed per request. Plain
//! `http` agents have no proxy; `https` agents take the process's `HTTPS_PROXY` /
//! `NO_PROXY` (and, on Windows, the system proxy).

use std::collections::HashMap;
use std::path::Path;
#[cfg(feature = "test-hooks")]
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use ureq::config::AutoHeaderValue;
use ureq::tls::{Certificate, RootCerts, TlsConfig, TlsProvider};

/// The most of a response body that is read.
pub const MAX_READ: u64 = 8 << 20;
/// Connect timeout.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// One request on the wire.
pub struct Wire<'a> {
    pub method: &'a str,
    pub url: &'a str,
    /// Every header, the credentials included.
    pub headers: &'a [(String, String)],
    pub body: Option<&'a [u8]>,
    /// The most of the response body read ([`MAX_READ`] for a call; 16 MiB for an OpenAPI
    /// document); more is [`SendError::TooLarge`].
    pub limit: u64,
    /// The whole call.
    pub timeout: Duration,
    pub https: bool,
    /// The CA file's bytes, as [`read_ca_file`] read and checked them for this call.
    pub ca: Option<&'a [u8]>,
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
    /// The body passed the wire's `limit`; the connection was closed.
    TooLarge { status: u16, headers: Vec<(String, String)> },
    /// A `Content-Encoding` other than `identity`; the body was not read.
    Encoding { status: u16, headers: Vec<(String, String)>, encoding: String },
    /// The CA file could not be read (or is not PEM). Always before any connection: nothing
    /// was sent.
    CaFile(String),
    /// The CA file's bytes are not the ones sealed for it.
    CaChanged(String),
    Other(String),
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct AgentKey {
    https: bool,
    ca: Option<Vec<u8>>,
    timeout_ms: u128,
}

/// The HTTP client: ureq agents per TLS configuration, the OS roots loaded once.
pub struct Client {
    os_roots: bool,
    roots: OnceLock<Arc<Vec<Certificate<'static>>>>,
    agents: Mutex<HashMap<AgentKey, ureq::Agent>>,
}

impl Client {
    pub fn new(os_roots: bool) -> Client {
        Client { os_roots, roots: OnceLock::new(), agents: Mutex::new(HashMap::new()) }
    }

    /// The OS trust store's certificates, loaded on first use.
    fn os_roots(&self) -> Arc<Vec<Certificate<'static>>> {
        self.roots
            .get_or_init(|| {
                if !self.os_roots {
                    return Arc::new(Vec::new());
                }
                let found = rustls_native_certs::load_native_certs();
                for e in &found.errors {
                    log::debug!("vault: a certificate of the OS store was skipped: {e}");
                }
                Arc::new(found.certs.iter().map(|c| Certificate::from_der(c.as_ref()).to_owned()).collect())
            })
            .clone()
    }

    fn agent(&self, w: &Wire<'_>) -> Result<ureq::Agent, SendError> {
        let ca = match w.ca {
            Some(b) if w.https => Some(b.to_vec()),
            _ => None,
        };
        let key = AgentKey { https: w.https, ca, timeout_ms: w.timeout.as_millis() };
        let mut agents = self.agents.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(a) = agents.get(&key) {
            return Ok(a.clone());
        }
        let mut builder = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .save_redirect_history(false)
            .user_agent(AutoHeaderValue::None)
            .accept_encoding(AutoHeaderValue::None)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_global(Some(w.timeout))
            .https_only(false);
        if w.https {
            let mut certs: Vec<Certificate<'static>> = self.os_roots().as_ref().clone();
            if let Some(pem) = &key.ca {
                for item in ureq::tls::parse_pem(pem) {
                    match item {
                        Ok(ureq::tls::PemItem::Certificate(c)) => certs.push(c),
                        Ok(_) => {}
                        Err(_) => return Err(SendError::CaFile("the CA file is not a PEM file; nothing was sent".into())),
                    }
                }
            }
            builder = builder.proxy(ureq::Proxy::try_from_env()).tls_config(
                TlsConfig::builder()
                    .provider(TlsProvider::Rustls)
                    .root_certs(RootCerts::Specific(Arc::new(certs)))
                    .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
                    .build(),
            );
        } else {
            builder = builder.proxy(None);
        }
        let agent = builder.build().new_agent();
        if agents.len() >= 32 {
            agents.clear();
        }
        agents.insert(key, agent.clone());
        Ok(agent)
    }

    pub fn send(&self, w: &Wire<'_>) -> Result<RawResponse, SendError> {
        let agent = self.agent(w)?;
        let mut rb = ureq::http::Request::builder().method(w.method).uri(w.url);
        for (k, v) in w.headers {
            rb = rb.header(k.as_str(), v.as_str());
        }
        let resp = match w.body {
            Some(b) => {
                let req = rb.body(b.to_vec()).map_err(|e| SendError::Other(format!("the request could not be built: {e}")))?;
                agent.run(req)
            }
            None => {
                let req = rb.body(()).map_err(|e| SendError::Other(format!("the request could not be built: {e}")))?;
                agent.run(req)
            }
        }
        .map_err(map_error)?;
        let status = resp.status().as_u16();
        let headers: Vec<(String, String)> = resp
            .headers()
            .iter()
            .map(|(k, v)| (k.as_str().to_ascii_lowercase(), String::from_utf8_lossy(v.as_bytes()).into_owned()))
            .collect();
        if let Some((_, enc)) = headers.iter().find(|(k, _)| k == "content-encoding")
            && !enc.trim().is_empty()
            && !enc.trim().eq_ignore_ascii_case("identity")
        {
            let encoding = enc.trim().to_string();
            return Err(SendError::Encoding { status, headers, encoding });
        }
        let body = match resp.into_body().into_with_config().limit(w.limit).read_to_vec() {
            Ok(b) => b,
            Err(ureq::Error::BodyExceedsLimit(_)) => return Err(SendError::TooLarge { status, headers }),
            Err(e) => return Err(map_error(e)),
        };
        Ok(RawResponse { status, headers, body })
    }
}

/// The one read of a CA file on a call (`seal::read_ca`: a regular file, at most 1 MiB),
/// refused (`CaChanged`) when the SHA-256 of those bytes is not `sealed`, the digest the
/// sealed copy holds for it. The bytes returned are the bytes checked: the caller hands
/// these to rustls and reads the file no second time.
pub fn read_ca_file(p: &Path, sealed: &str, template: &str) -> Result<Vec<u8>, SendError> {
    // The path and the OS error go to the log; the message (which reaches an agent) names the
    // template only.
    let b = crate::seal::read_ca(p).map_err(|e| {
        log::warn!("vault: the CA file {} of {template} could not be read: {e}", p.display());
        SendError::CaFile(format!("the CA file of {template} could not be read; nothing was sent"))
    })?;
    #[cfg(feature = "test-hooks")]
    after_read(p);
    if crate::openapi::sha256_hex(&b) != sealed {
        return Err(SendError::CaChanged(format!("the CA file of {template} changed since you confirmed it")));
    }
    Ok(b)
}

/// A CA file's bytes for an `https` call: at least one certificate, and no damaged PEM
/// section. An empty file, plain text, or a PEM holding only a
/// private key gives no certificate: refused (`CaFile`, nothing was sent) rather than calling
/// with the OS trust store alone. Checked before any connection; the message names the
/// template only.
pub fn check_ca_certificates(pem: &[u8], template: &str) -> Result<(), SendError> {
    let mut certs = 0usize;
    for item in ureq::tls::parse_pem(pem) {
        match item {
            Ok(ureq::tls::PemItem::Certificate(_)) => certs += 1,
            Ok(_) => {}
            Err(_) => return Err(SendError::CaFile(format!("the CA file of {template} is not a PEM file; nothing was sent"))),
        }
    }
    if certs == 0 {
        return Err(SendError::CaFile(format!("the CA file of {template} holds no certificate; nothing was sent")));
    }
    Ok(())
}

/// Tests (`test-hooks` only): files to write over right after their next read by
/// [`read_ca_file`], each once.
#[cfg(feature = "test-hooks")]
static REPLACE_AFTER_READ: std::sync::Mutex<Vec<(PathBuf, Vec<u8>)>> = std::sync::Mutex::new(Vec::new());

/// Tests (`test-hooks` only): write `bytes` over `p` right after [`read_ca_file`]'s next read
/// of it (a file replaced between the check and a second read).
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub fn replace_after_read(p: &Path, bytes: Vec<u8>) {
    REPLACE_AFTER_READ.lock().unwrap_or_else(|e| e.into_inner()).push((p.to_path_buf(), bytes));
}

#[cfg(feature = "test-hooks")]
fn after_read(p: &Path) {
    let mut g = REPLACE_AFTER_READ.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = g.iter().position(|(q, _)| q == p) {
        let (_, bytes) = g.remove(i);
        std::fs::write(p, bytes).expect("the test hook writes the CA file");
    }
}

fn io_is_tls(e: &std::io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.downcast_ref::<rustls::Error>().is_some())
}

fn map_error(e: ureq::Error) -> SendError {
    use std::io::ErrorKind as K;
    match e {
        ureq::Error::Timeout(t) => SendError::Timeout(format!("timed out ({t})")),
        ureq::Error::HostNotFound => SendError::Connect("could not resolve the host".into()),
        ureq::Error::ConnectionFailed => SendError::Connect("could not connect".into()),
        ureq::Error::ConnectProxyFailed(m) => SendError::Connect(format!("could not connect through the proxy: {m}")),
        ureq::Error::Tls(m) => SendError::Tls(format!("TLS failed: {m}")),
        ureq::Error::Rustls(e) => SendError::Tls(format!("TLS failed: {e}")),
        ureq::Error::Pem(e) => SendError::Tls(format!("TLS failed: {e}")),
        ureq::Error::Io(e) if io_is_tls(&e) => SendError::Tls(format!("TLS failed: {e}")),
        ureq::Error::Io(e) => match e.kind() {
            K::ConnectionRefused | K::AddrNotAvailable | K::NetworkUnreachable | K::HostUnreachable | K::NotFound => {
                SendError::Connect(format!("could not connect: {e}"))
            }
            K::TimedOut | K::WouldBlock => SendError::Timeout(format!("timed out: {e}")),
            _ => SendError::Lost(format!("the connection ended without a complete answer: {e}")),
        },
        ureq::Error::Protocol(e) => SendError::Lost(format!("the answer could not be read: {e}")),
        ureq::Error::LargeResponseHeader(..) => SendError::Lost("the answer's headers are too large".into()),
        ureq::Error::BodyStalled => SendError::Timeout("the answer stalled".into()),
        other => SendError::Other(other.to_string()),
    }
}
