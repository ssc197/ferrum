//! The request engine: one code path for agent calls, tests, plan
//! steps and (later) the MCP proxy.
//!
//! [`Engine::call`] runs one request on the calling thread: build the request, refuse
//! it when it carries any form of any vault secret, ask the [`Gate`] (the approval hook),
//! wait for the limits, add the credentials, send it (no redirect followed), mask
//! the response and write the call log. [`Engine::submit`] runs it on a worker of a
//! pool of at most 8 threads, started on demand; a worker that finds the queue empty ends,
//! so an idle engine has no thread at all.

pub mod http;
pub mod limits;
pub mod mask;
pub mod request;
pub mod url;

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use zeroize::Zeroizing;

pub use limits::{Clock, FakeClock, RateSpec, SystemClock};
pub use mask::{MaskItem, Masker};
pub use request::{AgentRequest, Prepared};

use crate::log::{CallLog, LogEntry};

// ---------------------------------------------------------------------------------------
// The secrets interface.

/// The vault could not give a value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretsError {
    /// The vault is locked (a passphrase vault not unlocked, the OS store refused).
    Locked(String),
}

/// What the engine needs from the vault. Ids are the vault's own:
/// `conn:<reference>#<field>` and `mcp:<name>`.
///
/// Implementations hold the decrypted vault on the connections service thread; the engine
/// calls them from its workers, so they are `Send + Sync`.
pub trait Secrets: Send + Sync {
    /// The vault's generation; the masker is rebuilt when it changes.
    fn generation(&self) -> u64;

    /// One secret value; `Ok(None)` when that field is not set.
    fn get(&self, id: &str) -> Result<Option<Zeroizing<String>>, SecretsError>;

    /// Every secret value of the vault with its id, the previous values (kept after a
    /// rotation) included: the masker's input. Every instance and MCP token, not only the
    /// one being used.
    fn for_each(&self, f: &mut dyn FnMut(&str, &str)) -> Result<(), SecretsError>;

    /// Every `basic` instance's `user:password` pair, with the label
    /// `<reference>#<username field>:<password field>`; the masker looks for the pair too
    /// The model knows which instances use `basic`, so the vault side provides it.
    fn for_each_basic_pair(&self, f: &mut dyn FnMut(&str, &str, &str)) -> Result<(), SecretsError> {
        let _ = f;
        Ok(())
    }
}

/// An in-memory [`Secrets`].
#[derive(Default)]
pub struct MemorySecrets {
    inner: Mutex<MemoryInner>,
}

#[derive(Default)]
struct MemoryInner {
    generation: u64,
    values: BTreeMap<String, Zeroizing<String>>,
    pairs: Vec<(String, Zeroizing<String>, Zeroizing<String>)>,
    locked: bool,
}

impl MemorySecrets {
    pub fn new() -> MemorySecrets {
        MemorySecrets::default()
    }
    fn with<R>(&self, f: impl FnOnce(&mut MemoryInner) -> R) -> R {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut g)
    }
    /// Set one value (`conn:<reference>#<field>` or `mcp:<name>`); a new generation.
    pub fn set(&self, id: &str, value: &str) {
        self.with(|m| {
            m.values.insert(id.to_string(), Zeroizing::new(value.to_string()));
            m.generation += 1;
        })
    }
    /// Declare a `basic` pair for the masker.
    pub fn set_basic_pair(&self, label: &str, user: &str, pass: &str) {
        self.with(|m| {
            m.pairs.push((label.to_string(), Zeroizing::new(user.to_string()), Zeroizing::new(pass.to_string())));
            m.generation += 1;
        })
    }
    pub fn set_locked(&self, locked: bool) {
        self.with(|m| m.locked = locked)
    }
}

impl Secrets for MemorySecrets {
    fn generation(&self) -> u64 {
        self.with(|m| m.generation)
    }
    fn get(&self, id: &str) -> Result<Option<Zeroizing<String>>, SecretsError> {
        self.with(|m| {
            if m.locked {
                return Err(SecretsError::Locked("the vault is locked".into()));
            }
            Ok(m.values.get(id).cloned())
        })
    }
    fn for_each(&self, f: &mut dyn FnMut(&str, &str)) -> Result<(), SecretsError> {
        self.with(|m| {
            if m.locked {
                return Err(SecretsError::Locked("the vault is locked".into()));
            }
            for (k, v) in &m.values {
                f(k, v);
            }
            Ok(())
        })
    }
    fn for_each_basic_pair(&self, f: &mut dyn FnMut(&str, &str, &str)) -> Result<(), SecretsError> {
        self.with(|m| {
            for (l, u, p) in &m.pairs {
                f(l, u, p);
            }
            Ok(())
        })
    }
}

// ---------------------------------------------------------------------------------------
// The connection as the engine sees it (resolved from the template and instance).

/// How Ferrum adds the credentials. Field names are the template's; the values are
/// read from the vault as `conn:<reference>#<field>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Auth {
    None,
    /// `Authorization: Bearer <token>`.
    Bearer { field: String },
    /// `Authorization: Basic <base64(user ":" password)>`.
    Basic { user: BasicUser, password_field: String },
    /// `<header>: <prefix><value>`.
    Header { header: String, prefix: String, field: String },
    /// `<param>=<value>` appended to the query.
    Query { param: String, field: String },
}

/// The `basic` scheme's user name: a secret field, or a plain per-instance value
/// (`username_is_secret: false`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BasicUser {
    Secret(String),
    Plain(String),
}

/// Reads per environment. Default: `Ask`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReadPolicy {
    #[default]
    Ask,
    Allow,
}

/// Read or write (2): `GET` / `HEAD`, or a `POST` matching a `read_posts` pattern, is a read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
}

/// Everything the engine needs about one instance: its template and instance, resolved
/// (placeholders replaced, the environment's settings applied).
#[derive(Clone, Debug)]
pub struct Target {
    /// `template/project/environment` or `template/environment`.
    pub reference: String,
    /// The template's name: the key of the limits and of the call log.
    pub template: String,
    /// The effective base URL with placeholders replaced; checked again here.
    pub base_url: String,
    pub auth: Auth,
    /// Up to 3 `(header, field)` pairs (`extra_secret_headers`).
    pub extra_secret_headers: Vec<(String, String)>,
    /// Allowed methods, upper case.
    pub methods: Vec<String>,
    /// `POST` path patterns that are reads (`*` = one segment).
    pub read_posts: Vec<String>,
    /// Header names and non-secret values the template adds.
    pub fixed_headers: Vec<(String, String)>,
    /// Header names the agent may set besides the fixed allow-list.
    pub agent_headers: Vec<String>,
    pub allow_http: bool,
    pub allow_encoded_slash: bool,
    /// A PEM file of extra CA certificates trusted for this template.
    pub ca_file: Option<PathBuf>,
    pub limits: RateSpec,
    /// The whole call, seconds (1-120).
    pub timeout_secs: u64,
    /// The environment's read policy and protection (policy hooks for the cards).
    pub reads: ReadPolicy,
    pub protected: bool,
    /// The call log keeps query values (else `…`).
    pub log_query_values: bool,
}

impl Target {
    /// A target with the default limits: methods GET HEAD POST PUT PATCH, 5 per second, 4
    /// at once, 30 s, reads `ask`.
    pub fn new(reference: &str, base_url: &str, auth: Auth) -> Target {
        Target {
            reference: reference.to_string(),
            template: reference.split('/').next().unwrap_or(reference).to_string(),
            base_url: base_url.to_string(),
            auth,
            extra_secret_headers: Vec::new(),
            methods: ["GET", "HEAD", "POST", "PUT", "PATCH"].iter().map(|s| s.to_string()).collect(),
            read_posts: Vec::new(),
            fixed_headers: Vec::new(),
            agent_headers: Vec::new(),
            allow_http: false,
            allow_encoded_slash: false,
            ca_file: None,
            limits: RateSpec::default(),
            timeout_secs: 30,
            reads: ReadPolicy::Ask,
            protected: false,
            log_query_values: false,
        }
    }
}

// ---------------------------------------------------------------------------------------
// Approvals: the policy hooks (the cards are built on them).

/// The gate's answer for one prepared request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// `denied` (by the user, or a card that needs a user in an unattended run).
    Deny,
    /// `read_only_mode`: the chat is in a mode that changes nothing.
    ReadOnly,
    /// `cancelled`.
    Cancelled,
}

/// The approval hook. Called on the worker with the exact request as it will be sent
/// (without the credentials), after every check and before the limits; it may block while
/// a card waits for the user.
pub trait Gate: Send + Sync {
    fn decide(&self, call: &Prepared) -> Decision;
}

/// Allows everything (tests, and the connection test of the Connections section, which
/// the user started with a click).
pub struct AllowAll;

impl Gate for AllowAll {
    fn decide(&self, _: &Prepared) -> Decision {
        Decision::Allow
    }
}

/// 10.2: does this request need a card? A read with `reads: allow` runs; every other read
/// and every write asks. (`grant` is the folder's "Always Allow Reads" choice, which never
/// loosens a protected environment.)
pub fn needs_approval(access: Access, reads: ReadPolicy, protected: bool, grant: bool) -> bool {
    match access {
        Access::Read => !(reads == ReadPolicy::Allow || (grant && !protected)),
        Access::Write => true,
    }
}

// ---------------------------------------------------------------------------------------
// Results.

/// The tool-level error codes (8) the engine produces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    NoKeys,
    VaultLocked,
    NotAllowed,
    BadPath,
    BadHeader,
    BadRequest,
    /// The connection's own base URL fails the base URL rule (the user's data, not the agent's).
    BadBaseUrl,
    SecretInRequest,
    Denied,
    ReadOnlyMode,
    RateLimited,
    TooLarge,
    UnsupportedEncoding,
    Timeout,
    ConnectFailed,
    /// The request was (or may have been) sent and no complete answer came back.
    ConnectionLost,
    TlsFailed,
    Cancelled,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::NoKeys => "no_keys",
            Code::VaultLocked => "vault_locked",
            Code::NotAllowed => "not_allowed",
            Code::BadPath => "bad_path",
            Code::BadHeader => "bad_header",
            Code::BadRequest => "bad_request",
            Code::BadBaseUrl => "bad_base_url",
            Code::SecretInRequest => "secret_in_request",
            Code::Denied => "denied",
            Code::ReadOnlyMode => "read_only_mode",
            Code::RateLimited => "rate_limited",
            Code::TooLarge => "too_large",
            Code::UnsupportedEncoding => "unsupported_encoding",
            Code::Timeout => "timeout",
            Code::ConnectFailed => "connect_failed",
            Code::ConnectionLost => "connection_lost",
            Code::TlsFailed => "tls_failed",
            Code::Cancelled => "cancelled",
        }
    }
}

/// A failed call. `message` is masked; `status` and `headers` are there when the service
/// answered (`too_large`, `unsupported_encoding`, a `429` that stayed one after the retries).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallError {
    pub code: Code,
    pub message: String,
    pub status: Option<u16>,
    pub headers: Vec<(String, String)>,
}

impl CallError {
    pub fn new(code: Code, message: impl Into<String>) -> CallError {
        CallError { code, message: message.into(), status: None, headers: Vec::new() }
    }
}

/// A response for the agent, masked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    /// Only the listed headers, lower case, masked.
    pub headers: Vec<(String, String)>,
    /// Text bodies, masked, cut to `max_response_bytes`; None for a binary body or `HEAD`.
    pub body: Option<String>,
    /// For a binary body: "binary response (image/png, 48 213 bytes) not shown".
    pub note: Option<String>,
    /// The full size of the body as read.
    pub bytes: u64,
    pub truncated: bool,
    /// Matches replaced by the masker (body and headers).
    pub masked: usize,
    pub elapsed_ms: u64,
}

/// Who asked and why (the log's last column), and how to wait.
#[derive(Clone, Debug, Default)]
pub struct CallContext {
    /// "Claude Code · chat \"Migrate prompts\"", "test", ...
    pub who: String,
    /// "read (allowed by rule)", "approved by you", ...
    pub why: String,
    /// Set by Stop: the call ends as `cancelled` as soon as the worker looks.
    pub cancel: Option<Arc<AtomicBool>>,
    /// A single `fetch`: give up with `rate_limited` rather than wait more than 10 s for a
    /// rate token. Plans and tests wait.
    pub single_fetch: bool,
    /// Plans and bulk tests: on `429` / `503` with `Retry-After`, wait what it says (at most
    /// 60 s) and try again, at most 3 times.
    pub retry_rate_limited: bool,
}

impl CallContext {
    fn cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(|c| c.load(Ordering::SeqCst))
    }
}

/// How the engine is built.
#[derive(Clone, Debug)]
pub struct EngineConfig {
    /// Trust the OS store's certificates (always in Ferrum; tests may turn it off to be
    /// independent of the machine).
    pub os_roots: bool,
    /// Where the call log goes (`<config>/connections/log`); None: no log.
    pub log_dir: Option<PathBuf>,
    /// For `User-Agent: Ferrum-Connections/<version>`.
    pub version: String,
    /// Requests at once over all templates, and the most workers.
    pub workers: usize,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig { os_roots: true, log_dir: None, version: env!("CARGO_PKG_VERSION").to_string(), workers: 8 }
    }
}

// ---------------------------------------------------------------------------------------
// The engine.

type Done = Box<dyn FnOnce(Result<Response, CallError>) + Send>;

struct Job {
    target: Target,
    req: AgentRequest,
    ctx: CallContext,
    gate: Arc<dyn Gate>,
    done: Done,
}

#[derive(Default)]
struct PoolState {
    queue: VecDeque<Job>,
    workers: usize,
}

/// The request engine.
pub struct Engine {
    secrets: Arc<dyn Secrets>,
    clock: Arc<dyn Clock>,
    config: EngineConfig,
    limits: limits::Limits,
    client: http::Client,
    log: Option<CallLog>,
    masker: Mutex<Option<(u64, Arc<Masker>)>>,
    pool: Mutex<PoolState>,
}

impl Engine {
    pub fn new(secrets: Arc<dyn Secrets>, clock: Arc<dyn Clock>, config: EngineConfig) -> Arc<Engine> {
        let workers = config.workers.clamp(1, 8);
        Arc::new(Engine {
            secrets,
            clock,
            limits: limits::Limits::new(workers),
            client: http::Client::new(config.os_roots),
            log: config.log_dir.clone().map(CallLog::new),
            config,
            masker: Mutex::new(None),
            pool: Mutex::new(PoolState::default()),
        })
    }

    /// The masker for the vault's current generation, rebuilt when it changed.
    pub fn masker(&self) -> Result<Arc<Masker>, CallError> {
        let _ = &self.masker;
        todo!()
    }

    /// The call log, when the engine has one.
    pub fn log(&self) -> Option<&CallLog> {
        self.log.as_ref()
    }

    /// Run one call on this thread (a worker's; never the UI thread).
    pub fn call(&self, target: &Target, req: &AgentRequest, ctx: &CallContext, gate: &dyn Gate) -> Result<Response, CallError> {
        let _ = (target, req, ctx, gate, &self.secrets, &self.clock, &self.limits, &self.client);
        let _: Option<LogEntry> = None;
        let _ = Duration::ZERO;
        todo!()
    }

    /// Run one call on a worker; `done` gets the result on that worker (it pushes to a
    /// channel and calls the waker).
    pub fn submit(
        self: &Arc<Self>,
        target: Target,
        req: AgentRequest,
        ctx: CallContext,
        gate: Arc<dyn Gate>,
        done: impl FnOnce(Result<Response, CallError>) + Send + 'static,
    ) {
        let job = Job { target, req, ctx, gate, done: Box::new(done) };
        let spawn = {
            let mut p = self.pool.lock().unwrap_or_else(|e| e.into_inner());
            p.queue.push_back(job);
            if p.workers < self.config.workers.clamp(1, 8) {
                p.workers += 1;
                true
            } else {
                false
            }
        };
        if spawn {
            let me = self.clone();
            let started = std::thread::Builder::new().name("connections-worker".into()).spawn(move || me.work());
            if started.is_err() {
                // No thread: run what is queued here rather than lose it.
                let mut p = self.pool.lock().unwrap_or_else(|e| e.into_inner());
                p.workers -= 1;
                let jobs: Vec<Job> = p.queue.drain(..).collect();
                drop(p);
                for j in jobs {
                    let r = self.call(&j.target, &j.req, &j.ctx, &*j.gate);
                    (j.done)(r);
                }
            }
        }
    }

    fn work(&self) {
        loop {
            let job = {
                let mut p = self.pool.lock().unwrap_or_else(|e| e.into_inner());
                match p.queue.pop_front() {
                    Some(j) => j,
                    None => {
                        p.workers -= 1;
                        return;
                    }
                }
            };
            let r = self.call(&job.target, &job.req, &job.ctx, &*job.gate);
            (job.done)(r);
        }
    }

    /// Worker threads alive now (0 when idle).
    pub fn workers(&self) -> usize {
        self.pool.lock().map(|p| p.workers).unwrap_or(0)
    }
}
