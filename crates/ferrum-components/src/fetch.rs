//! The download thread: one worker per download, ending when its job ends. It streams the
//! body into the store's partial file (hashed as it is written), refuses anything that is not
//! the manifest entry, and reports to the UI through a channel and a wake call. There is no
//! timer and no polling: a read that waits is a blocked socket read with a stall timeout.

use crate::manifest::Entry;
use crate::source::{Location, Source};
use crate::store::{Partial, Store, StoreError};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, SystemTime};

pub const STALL: Duration = Duration::from_secs(120);
pub const MAX_HOPS: u32 = 5;
pub const REDIRECT_HOSTS: &[&str] = &["objects.githubusercontent.com", "release-assets.githubusercontent.com"];
pub const STALE_PARTIAL: Duration = Duration::from_secs(24 * 60 * 60);

const CHUNK: usize = 64 * 1024;
const PROGRESS_STEP: u64 = 256 * 1024;
const WHY_MAX: usize = 200;

const RUNNING: u8 = 0;
const CANCELLED: u8 = 1;
const FINISHING: u8 = 2;

pub struct Request {
    pub entry: Entry,
    pub version: String,
    pub source: Source,
    pub store: PathBuf,
    pub stall: Duration,
    /// The archive of a several-file component is kept as the file it is and not unpacked
    /// (`Store::commit_archive`): it was asked for to be sent to another computer.
    pub keep_archive: bool,
}

/// Exactly one terminal event (`Done` or `Failed`) is sent per job. A `Progress` can still
/// arrive after the terminal event of a cancelled job (the worker may be mid-chunk), so a
/// consumer ignores every event for a job that has ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Progress { id: String, done: u64, total: u64 },
    Done { id: String, path: PathBuf },
    Failed { id: String, error: FetchError },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    Mismatch,
    TooLarge,
    Truncated { got: u64, expected: u64 },
    Redirect(String),
    Status(u16),
    Network(String),
    Stalled,
    Cancelled,
    Store(String),
    /// The archive of a several-file component is not one that may be unpacked.
    Unpack(String),
    NotInFolder(PathBuf),
}

impl FetchError {
    pub fn message(&self) -> String {
        match self {
            FetchError::Mismatch => "The download did not match the expected checksum. Nothing was installed.".into(),
            FetchError::TooLarge => "The download was larger than expected. Nothing was installed.".into(),
            FetchError::Truncated { got, expected } => format!("The download ended early ({got} of {expected} bytes). Nothing was installed."),
            FetchError::Redirect(why) => format!("The download was redirected somewhere Ferrum does not download from ({why}). Nothing was installed."),
            FetchError::Status(n) => format!("The release server answered {n}. Nothing was installed."),
            FetchError::Network(why) => format!("Could not reach the release server: {why}. Nothing was installed."),
            FetchError::Stalled => "The download stopped receiving data. Nothing was installed.".into(),
            FetchError::Cancelled => "The download was cancelled.".into(),
            FetchError::Store(why) => format!("Ferrum could not save the download: {why}. Nothing was installed."),
            FetchError::Unpack(why) => format!("The download could not be unpacked: {why}. Nothing was installed."),
            FetchError::NotInFolder(p) => format!("{} was not found in the components folder. Nothing was installed.", p.display()),
        }
    }
}

/// What the worker and `Job::cancel` share. Exactly one terminal event is ever sent: the one
/// that moves `state` out of `RUNNING` (or the worker, once it owns `FINISHING`) sends it.
struct Shared {
    id: String,
    state: AtomicU8,
    tx: crossbeam_channel::Sender<Event>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn send(&self, e: Event) {
        let _ = self.tx.send(e);
        (self.wake)();
    }

    fn cancelled(&self) -> bool {
        self.state.load(Ordering::SeqCst) == CANCELLED
    }

    /// The worker claims the right to send the terminal event (and to commit).
    fn finishing(&self) -> bool {
        self.state.compare_exchange(RUNNING, FINISHING, Ordering::SeqCst, Ordering::SeqCst).is_ok()
    }
}

pub struct Job {
    shared: Arc<Shared>,
}

impl Job {
    /// Report `Cancelled` now, whatever the socket is doing, and tell the worker to stop. Never
    /// blocks. Does nothing after the download finished or was cancelled.
    pub fn cancel(&self) {
        let s = &self.shared;
        if s.state.compare_exchange(RUNNING, CANCELLED, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            s.send(Event::Failed { id: s.id.clone(), error: FetchError::Cancelled });
        }
    }

    pub fn id(&self) -> &str {
        &self.shared.id
    }
}

/// Start a download on its own thread (`ferrum-download`). The thread ends with the job.
pub fn start(req: Request, tx: crossbeam_channel::Sender<Event>, wake: Arc<dyn Fn() + Send + Sync>) -> std::io::Result<Job> {
    start_after(req, tx, wake, || {})
}

/// Like [`start`], but `before` runs first on the download thread (the caller's gate, for example:
/// the store is not touched until it returns). It never runs on the caller's thread.
pub fn start_after(
    req: Request,
    tx: crossbeam_channel::Sender<Event>,
    wake: Arc<dyn Fn() + Send + Sync>,
    before: impl FnOnce() + Send + 'static,
) -> std::io::Result<Job> {
    let shared = Arc::new(Shared { id: req.entry.id.clone(), state: AtomicU8::new(RUNNING), tx, wake });
    let worker = shared.clone();
    std::thread::Builder::new().name("ferrum-download".into()).spawn(move || {
        // The shipped editor builds with `panic = "abort"`, so there a panic ends the process and
        // this catch only takes effect in unwind builds (dev, test and the server profile).
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            before();
            // Cancelled while it waited: the store is not touched (the cancel already told the UI).
            if worker.cancelled() {
                return Err(FetchError::Cancelled);
            }
            run(&req, &worker)
        }))
            .unwrap_or_else(|_| Err(FetchError::Network("internal error".into())));
        match result {
            Ok(path) => worker.send(Event::Done { id: worker.id.clone(), path }),
            Err(error) => {
                // A cancel already told the UI; otherwise this error is the terminal event.
                if worker.finishing() || worker.state.load(Ordering::SeqCst) == FINISHING {
                    log::debug!("download of {} failed: {}", worker.id, error.message());
                    worker.send(Event::Failed { id: worker.id.clone(), error });
                }
            }
        }
    })?;
    Ok(Job { shared })
}

fn truncate_why(mut s: String) -> String {
    if let Some((i, _)) = s.char_indices().nth(WHY_MAX) {
        s.truncate(i);
    }
    s
}

/// Where a redirect may lead: https to the same origin or to a release host (https only, the
/// default port); from a loopback http request only the same loopback http origin. At most
/// `MAX_HOPS` redirects. `hops` is how many were already followed.
pub fn redirect_target(from: &str, location: &str, hops: u32) -> Result<String, FetchError> {
    let refuse = |why: String| FetchError::Redirect(truncate_why(why));
    if hops >= MAX_HOPS {
        return Err(refuse("too many redirects".into()));
    }
    let base = url::Url::parse(from).map_err(|e| refuse(format!("bad address: {e}")))?;
    // The address comes from the server: only its scheme and host are ever shown or logged, never a
    // user name, a password, a path or a query.
    let target = base.join(location).map_err(|_| refuse("not an address".into()))?;
    if !target.username().is_empty() || target.password().is_some() {
        return Err(refuse(format!("an address with a user name at {}", scheme_and_host(&target))));
    }
    let same_origin = base.origin() == target.origin();
    let ok = match (base.scheme(), target.scheme()) {
        ("https", "https") => {
            same_origin || (target.port_or_known_default() == Some(443) && target.host_str().is_some_and(|h| REDIRECT_HOSTS.contains(&h)))
        }
        ("http", "http") => same_origin,
        _ => false,
    };
    if ok { Ok(target.to_string()) } else { Err(refuse(format!("to {}", scheme_and_host(&target)))) }
}

/// `scheme://host[:port]` of `u` (the port only when it is not the scheme's default).
fn scheme_and_host(u: &url::Url) -> String {
    match (u.host_str(), u.port()) {
        (Some(h), Some(p)) => format!("{}://{h}:{p}", u.scheme()),
        (Some(h), None) => format!("{}://{h}", u.scheme()),
        (None, _) => format!("{}:", u.scheme()),
    }
}

fn run(req: &Request, sh: &Shared) -> Result<PathBuf, FetchError> {
    let store_err = |e: std::io::Error| FetchError::Store(e.to_string());
    // The store's `ensure_private_dir` makes only the root; on a fresh install the folder
    // above it may not exist either.
    if let Some(parent) = req.store.parent() {
        std::fs::create_dir_all(parent).map_err(store_err)?;
    }
    let store = Store::new(req.store.clone());
    let mut partial = store.begin().map_err(store_err)?;
    // Only now: `begin` has checked the root and `.partial` as plain owner-only directories, so
    // the cleanup can never follow a link out of the store. The new partial is fresh and stays.
    remove_stale_partials(&req.store.join(".partial"));
    let mut progress = Progress::new(req.entry.size);
    match req.source.locate(&req.version, &req.entry) {
        Location::Path(p) => {
            // The same careful open as Install from File: no link followed, a regular file only.
            let f = crate::install::open_untrusted(&p).map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => FetchError::NotInFolder(p.clone()),
                _ => FetchError::Store(format!("{}: {e}", p.display())),
            })?;
            pump(f, &mut partial, &req.entry, sh, &mut progress, true)?;
        }
        Location::Url(u) => {
            let body = http_get(&u, req, sh)?;
            pump(body, &mut partial, &req.entry, sh, &mut progress, false)?;
        }
    }
    if !sh.finishing() {
        return Err(FetchError::Cancelled);
    }
    let committed = if req.keep_archive && req.entry.tree.is_some() { store.commit_archive(partial, &req.entry, &req.version) } else { store.commit(partial, &req.entry, &req.version) };
    committed.map_err(|e| match e {
        StoreError::Mismatch => FetchError::Mismatch,
        StoreError::Unpack(why) => FetchError::Unpack(why),
        StoreError::Size { found, expected } if found > expected => FetchError::TooLarge,
        StoreError::Size { found, expected } => FetchError::Truncated { got: found, expected },
        StoreError::Io(m) => FetchError::Store(m),
    })
}

/// Delete regular files older than `STALE_PARTIAL`: a quit or a crash in the middle of a
/// download leaves a partial that no `Drop` removed. Links are never followed.
fn remove_stale_partials(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let now = SystemTime::now();
    for e in rd.flatten() {
        let p = e.path();
        let Ok(m) = std::fs::symlink_metadata(&p) else { continue };
        if !m.is_file() {
            continue;
        }
        if m.modified().ok().and_then(|t| now.duration_since(t).ok()).is_some_and(|age| age > STALE_PARTIAL) {
            let _ = std::fs::remove_file(&p);
        }
    }
}

/// At most one `Progress` per 256 KiB and per whole percent, plus the first and the last.
struct Progress {
    total: u64,
    last_done: u64,
    last_pct: u64,
}

impl Progress {
    fn new(total: u64) -> Progress {
        Progress { total, last_done: 0, last_pct: 0 }
    }

    fn due(&mut self, done: u64) -> bool {
        let pct = done.saturating_mul(100).checked_div(self.total).unwrap_or(100);
        let first = self.last_done == 0;
        let last = done == self.total;
        let step = done - self.last_done >= PROGRESS_STEP && pct > self.last_pct;
        if done > self.last_done && (first || last || step) {
            self.last_done = done;
            self.last_pct = pct;
            return true;
        }
        false
    }
}

fn pump(mut r: impl Read, partial: &mut Partial, e: &Entry, sh: &Shared, progress: &mut Progress, local: bool) -> Result<(), FetchError> {
    let mut buf = vec![0u8; CHUNK];
    loop {
        if sh.cancelled() {
            return Err(FetchError::Cancelled);
        }
        match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                partial.write(&buf[..n]).map_err(|e| FetchError::Store(e.to_string()))?;
                if partial.written() > e.size {
                    return Err(FetchError::TooLarge);
                }
                if progress.due(partial.written()) && !sh.cancelled() {
                    sh.send(Event::Progress { id: sh.id.clone(), done: partial.written(), total: e.size });
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => {
                if sh.cancelled() {
                    return Err(FetchError::Cancelled);
                }
                // ureq reports a body timeout as an io error wrapping its own error.
                if let Some(ureq::Error::Timeout(_)) = err.get_ref().and_then(|i| i.downcast_ref::<ureq::Error>()) {
                    return Err(FetchError::Stalled);
                }
                return Err(match err.kind() {
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock if !local => FetchError::Stalled,
                    std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::BrokenPipe
                        if !local =>
                    {
                        FetchError::Truncated { got: partial.written(), expected: e.size }
                    }
                    _ if local => FetchError::Store(truncate_why(err.to_string())),
                    _ => FetchError::Network(truncate_why(err.to_string())),
                });
            }
        }
    }
    if partial.written() < e.size {
        return Err(FetchError::Truncated { got: partial.written(), expected: e.size });
    }
    Ok(())
}

fn map_ureq(e: ureq::Error) -> FetchError {
    match e {
        ureq::Error::Timeout(ureq::Timeout::Connect) => FetchError::Network("the connection timed out".into()),
        ureq::Error::Timeout(_) => FetchError::Stalled,
        ureq::Error::Io(io) if matches!(io.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => FetchError::Stalled,
        ureq::Error::HostNotFound => FetchError::Network("the host name was not found".into()),
        other => FetchError::Network(truncate_why(other.to_string())),
    }
}

fn is_loopback_http(u: &url::Url) -> bool {
    u.scheme() == "http"
        && match u.host() {
            Some(url::Host::Ipv4(a)) => a == std::net::Ipv4Addr::LOCALHOST,
            Some(url::Host::Ipv6(a)) => a == std::net::Ipv6Addr::LOCALHOST,
            _ => false,
        }
}

fn build_agent(first: &url::Url, stall: Duration) -> Result<ureq::Agent, FetchError> {
    let b = ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_per_read(Some(stall))
        .user_agent(concat!("Ferrum/", env!("CARGO_PKG_VERSION")))
        .accept_encoding(ureq::config::AutoHeaderValue::None);
    if is_loopback_http(first) {
        // Local mirrors and tests: never through a proxy.
        return Ok(b.proxy(None).build().new_agent());
    }
    if first.scheme() != "https" {
        return Err(FetchError::Network("downloads use https".into()));
    }
    let loaded = rustls_native_certs::load_native_certs();
    if !loaded.errors.is_empty() {
        log::debug!("{} operating system certificates failed to load", loaded.errors.len());
    }
    let roots: Vec<ureq::tls::Certificate<'static>> = loaded.certs.iter().map(|c| ureq::tls::Certificate::from_der(c.as_ref()).to_owned()).collect();
    if roots.is_empty() {
        return Err(FetchError::Network("no system root certificates were found".into()));
    }
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .root_certs(ureq::tls::RootCerts::new_with_certs(&roots))
        .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .build();
    Ok(b.tls_config(tls).proxy(ureq::Proxy::try_from_env()).build().new_agent())
}

/// GET with manual, checked redirects; returns the 200 body as a reader.
fn http_get(start_url: &str, req: &Request, sh: &Shared) -> Result<impl Read + use<>, FetchError> {
    let first = url::Url::parse(start_url).map_err(|e| FetchError::Network(format!("bad address: {e}")))?;
    let agent = build_agent(&first, req.stall)?;
    let mut url = first.to_string();
    let mut hops = 0;
    loop {
        if sh.cancelled() {
            return Err(FetchError::Cancelled);
        }
        let resp = agent.get(&url).call().map_err(|e| if sh.cancelled() { FetchError::Cancelled } else { map_ureq(e) })?;
        let status = resp.status().as_u16();
        match status {
            301 | 302 | 303 | 307 | 308 => {
                let loc = resp.headers().get("location").and_then(|v| v.to_str().ok()).ok_or_else(|| FetchError::Redirect("no Location".into()))?;
                url = redirect_target(&url, loc, hops)?;
                hops += 1;
            }
            200 => {
                if resp.body().content_length().is_some_and(|n| n > req.entry.size) {
                    return Err(FetchError::TooLarge);
                }
                return Ok(resp.into_body().into_reader());
            }
            n => return Err(FetchError::Status(n)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects() {
        let gh = "https://github.com/ssc197/ferrum/releases/download/v1/f";
        assert!(redirect_target("https://m.example/a", "http://m.example/a", 0).is_err());
        assert_eq!(redirect_target(gh, "https://release-assets.githubusercontent.com/x?y=1", 0).unwrap(), "https://release-assets.githubusercontent.com/x?y=1");
        assert!(redirect_target(gh, "https://objects.githubusercontent.com/x", 0).is_ok());
        assert!(redirect_target(gh, "https://evil.example/", 0).is_err());
        assert!(redirect_target(gh, "https://github.com:8443/x", 0).is_err());
        assert!(redirect_target(gh, "https://github.com/other", 0).is_ok());
        assert!(redirect_target(gh, "https://u:p@github.com/other", 0).is_err());
        assert_eq!(redirect_target("http://127.0.0.1:1/a", "http://127.0.0.1:1/b", 0).unwrap(), "http://127.0.0.1:1/b");
        assert!(redirect_target("http://127.0.0.1:1/a", "http://127.0.0.1:2/b", 0).is_err());
        assert!(redirect_target("http://127.0.0.1:1/a", "http://example.com/", 0).is_err());
        assert!(redirect_target("http://127.0.0.1:1/a", "https://github.com/", 0).is_err());
        assert_eq!(redirect_target("http://127.0.0.1:1/a/b", "/c/d", 0).unwrap(), "http://127.0.0.1:1/c/d");
        assert_eq!(redirect_target("http://127.0.0.1:1/a/b", "c", 0).unwrap(), "http://127.0.0.1:1/a/c");
        assert!(redirect_target(gh, "/x", MAX_HOPS).is_err());
        assert!(redirect_target(gh, "/x", MAX_HOPS - 1).is_ok());
        let long = format!("https://evil.example/{}", "a".repeat(5000));
        match redirect_target(gh, &long, 0) {
            Err(FetchError::Redirect(why)) => assert!(why.chars().count() <= 200, "{}", why.len()),
            other => panic!("{other:?}"),
        }
    }
}
