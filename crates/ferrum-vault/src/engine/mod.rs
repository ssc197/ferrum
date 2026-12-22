//! The request engine: one code path for agent calls, tests, plan
//! steps and (later) the MCP proxy.
//!
//! [`Engine::call`] runs one request on the calling thread: build the request, refuse
//! it when it carries any form of any vault secret, ask the [`Gate`] (the approval hook),
//! wait for the limits, add the credentials, send it (no redirect followed), mask
//! the response and write the call log. [`Engine::submit`] runs it on a worker of a
//! pool of at most 8 threads, started on demand (an agent's `fetch` calls use at most 6 of
//! them: the user's own calls never wait behind them); a worker that finds the queue empty ends,
//! so an idle engine has no thread at all.

pub mod http;
pub mod limits;
pub mod mask;
pub mod path_rules;
pub mod request;
pub mod url;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use zeroize::Zeroizing;

pub use limits::{Clock, FakeClock, RateSpec, SystemClock};
pub use mask::{MaskItem, Masker};
pub use request::{AgentRequest, Prepared};

use crate::log::{CallLog, LogEntry};
use crate::model::Reference;
use crate::secret::{Bound, SecretId, SecretSource, SecretValue};

// ---------------------------------------------------------------------------------------
// Secrets: the `SecretSource`, shared with the workers.

/// The vault as the engine holds it: any [`SecretSource`] that workers can share. An
/// unlocked `VaultFile` owned by the vault service goes in behind a lock
/// (`Arc<Mutex<VaultFile>>`, through the impls below).
pub type SharedSecrets = Arc<dyn SecretSource + Send + Sync>;

impl<T: SecretSource> SecretSource for Mutex<T> {
    fn generation(&self) -> u64 {
        self.lock().unwrap_or_else(|p| p.into_inner()).generation()
    }
    fn secret(&self, id: &SecretId) -> Option<SecretValue> {
        self.lock().unwrap_or_else(|p| p.into_inner()).secret(id)
    }
    fn for_each_secret(&self, f: &mut dyn FnMut(&SecretId, &SecretValue)) {
        self.lock().unwrap_or_else(|p| p.into_inner()).for_each_secret(f)
    }
    fn bound(&self, reference: &str) -> crate::secret::Bound {
        self.lock().unwrap_or_else(|p| p.into_inner()).bound(reference)
    }
}

impl<T: SecretSource> SecretSource for std::sync::RwLock<T> {
    fn generation(&self) -> u64 {
        self.read().unwrap_or_else(|p| p.into_inner()).generation()
    }
    fn secret(&self, id: &SecretId) -> Option<SecretValue> {
        self.read().unwrap_or_else(|p| p.into_inner()).secret(id)
    }
    fn for_each_secret(&self, f: &mut dyn FnMut(&SecretId, &SecretValue)) {
        self.read().unwrap_or_else(|p| p.into_inner()).for_each_secret(f)
    }
    fn bound(&self, reference: &str) -> crate::secret::Bound {
        self.read().unwrap_or_else(|p| p.into_inner()).bound(reference)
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
    /// `Authorization: Basic <base64(user ":" password)>`. An empty `password_field`: no
    /// password is read and the empty one is sent, for a secret user name only (the key as
    /// the user name, `curl -u <key>:`); with a plain user name nothing is sent.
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
    /// A PEM file of extra CA certificates trusted for this template, and the SHA-256 (hex)
    /// of its bytes as the sealed copy holds it: the file is read once per call, and those
    /// bytes are used only when their digest is this one (`http::read_ca_file`).
    pub ca: Option<(PathBuf, String)>,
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
            ca: None,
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

/// Allows everything (tests, and the connection test of the Vault section, which
/// the user started with a click).
pub struct AllowAll;

impl Gate for AllowAll {
    fn decide(&self, _: &Prepared) -> Decision {
        Decision::Allow
    }
}

/// Allows only the request the user approved (or the rule allowed), byte for byte: method,
/// URL, headers, body and every other member of [`Prepared`]. Anything else is `Deny`, so a
/// worker never sends a request that differs from the one decided on, whatever changed
/// between the decision and the send.
pub struct ExactGate {
    pub approved: Prepared,
}

impl Gate for ExactGate {
    fn decide(&self, call: &Prepared) -> Decision {
        if *call == self.approved { Decision::Allow } else { Decision::Deny }
    }
}

/// Request headers that change the method a server acts on. A request carrying one (only
/// possible when the user listed it in the template's `agent_headers`) is a write, whatever
/// its method.
pub const METHOD_OVERRIDE_HEADERS: [&str; 3] = ["x-http-method-override", "x-http-method", "x-method-override"];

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
    /// A JSON body nested too deep to decode: its escaped strings were not checked by the
    /// mask (it was masked as bytes only). The agent is told so.
    pub escapes_unchecked: bool,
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
    /// The request of a program in a Vault terminal: it runs on workers of its own.
    pub terminal: bool,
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
    /// Where the call log goes (`<config>/vault/log`); None: no log.
    pub log_dir: Option<PathBuf>,
    /// For `User-Agent: Ferrum/<version>`.
    pub version: String,
    /// Requests at once over all templates, and the most workers: 3 to 8 (a smaller value is
    /// 3: the user's reserve and one worker for agents).
    pub workers: usize,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig { os_roots: true, log_dir: None, version: env!("CARGO_PKG_VERSION").to_string(), workers: 8 }
    }
}

// ---------------------------------------------------------------------------------------
// The engine.

/// A call's result and its call-log entry (built whether or not the line was written).
type Done = Box<dyn FnOnce(Result<Response, CallError>, LogEntry) + Send>;

/// Work for a worker: one call, or a task of the vault service's (an OpenAPI document fetched
/// or reduced: nothing slow on the service thread). Moved once: the size does not matter.
#[allow(clippy::large_enum_variant)]
enum Job {
    Call { target: Target, req: AgentRequest, ctx: CallContext, gate: Arc<dyn Gate>, done: Done },
    Task(Box<dyn FnOnce() + Send>),
}

impl Job {
    /// An agent's single `fetch` ([`CallContext::single_fetch`]): it may use only part of the
    /// pool ([`USER_WORKERS`] are kept for the rest).
    fn agents(&self) -> bool {
        matches!(self, Job::Call { ctx, .. } if ctx.single_fetch)
    }

    fn terminal(&self) -> bool {
        matches!(self, Job::Call { ctx, .. } if ctx.terminal)
    }

    fn run(self, engine: &Engine) {
        match self {
            Job::Call { target, req, ctx, gate, done } => {
                let (result, entry) = engine.call_logged(&target, &req, &ctx, &*gate);
                done(result, entry)
            }
            Job::Task(f) => f(),
        }
    }
}

/// An OpenAPI document's whole fetch.
pub const DOCUMENT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Default)]
struct PoolState {
    queue: VecDeque<Job>,
    /// Agents' calls running now (at most [`agent_workers`]).
    agents: usize,
    workers: usize,
}

/// Workers kept for the user's own work (a Test, an OpenAPI document): the agents' `fetch`
/// calls never take them, so a user's call starts at once however many agent calls run or wait.
pub const USER_WORKERS: usize = 2;

/// The most requests of Vault terminals running at once, on workers beside the pool: as many as
/// one key can have at once. None of them is a worker of an agent or of the user's.
pub const TERMINAL_WORKERS: usize = 8;

/// The most agents' calls running at once in a pool of `workers` (at least 1).
fn agent_workers(workers: usize) -> usize {
    workers.saturating_sub(USER_WORKERS).max(1)
}

/// The pool's size (and the requests at once over all templates) for `workers` configured:
/// at most 8, and at least [`USER_WORKERS`] + 1, so a pool configured smaller still keeps the
/// user's reserve beside its one agent worker.
fn pool_size(workers: usize) -> usize {
    workers.clamp(USER_WORKERS + 1, 8)
}

/// The request engine.
pub struct Engine {
    secrets: SharedSecrets,
    clock: Arc<dyn Clock>,
    config: EngineConfig,
    limits: limits::Limits,
    client: http::Client,
    log: Option<CallLog>,
    /// Why the last call-log write failed (no path); None after one that succeeded.
    log_error: Mutex<Option<String>>,
    masker: Mutex<Option<(u64, Arc<Masker>)>>,
    pool: Mutex<PoolState>,
    /// The Vault terminals' queue and workers.
    terminals: Mutex<PoolState>,
}

impl Engine {
    pub fn new(secrets: SharedSecrets, clock: Arc<dyn Clock>, config: EngineConfig) -> Arc<Engine> {
        let workers = pool_size(config.workers);
        Arc::new(Engine {
            secrets,
            clock,
            limits: limits::Limits::new(workers),
            client: http::Client::new(config.os_roots),
            log: config.log_dir.clone().map(CallLog::new),
            log_error: Mutex::new(None),
            config,
            masker: Mutex::new(None),
            pool: Mutex::new(PoolState::default()),
            terminals: Mutex::new(PoolState::default()),
        })
    }

    /// Why the last call-log write failed (none: it succeeded, or nothing was written yet).
    pub fn log_error(&self) -> Option<String> {
        self.log_error.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// The masker for the vault's current generation, rebuilt when it changed.
    /// Every value of the vault, current and previous (`for_each_secret`), of every instance
    /// and MCP token, not only the one being used.
    pub fn masker(&self) -> Arc<Masker> {
        let generation = self.secrets.generation();
        let mut slot = self.masker.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((g, m)) = slot.as_ref()
            && *g == generation
        {
            return m.clone();
        }
        let mut items: Vec<MaskItem> = Vec::new();
        self.secrets.for_each_secret(&mut |id, value| {
            let label = id.mask_label();
            let label = label.strip_prefix("[masked:").and_then(|l| l.strip_suffix(']')).unwrap_or(id.as_str());
            items.push(MaskItem::new(label, value.expose().as_bytes()));
        });
        let m = Arc::new(Masker::new(items));
        *slot = Some((generation, m.clone()));
        m
    }

    /// The masks of one call: the vault's, and the call's own `basic` pair `user:password`
    /// (`SecretSource` has no pairs, so the engine adds the one it sends) with the
    /// credential it sends, `base64(user:password)` (`mask::sent_items`), so one encoding step
    /// of the header value `Basic <base64(pair)>` is masked too. Every other credential header
    /// value is a vault value with text before it, whose forms the vault's masker finds inside
    /// any encoding of the whole.
    fn masks(&self, target: &Target) -> Masks {
        let items = self.pair_items(target);
        let pair = if items.is_empty() { None } else { Some(Masker::new(items)) };
        Masks { vault: self.masker(), pair }
    }

    /// The `basic` pair `user:password` of `target` and the credential sent for it (none for
    /// another scheme, or a pair that cannot be read).
    fn pair_items(&self, target: &Target) -> Vec<MaskItem> {
        use base64::Engine as _;
        match &target.auth {
            Auth::Basic { user, password_field } => {
                let u = match user {
                    BasicUser::Secret(f) => self.secret_value(target, f).map(|v| v.expose().to_string()),
                    BasicUser::Plain(u) => Some(u.clone()),
                };
                // (an empty password field: the user name is the key and the pair is `<key>:`)
                let p = if password_field.is_empty() {
                    matches!(user, BasicUser::Secret(_)).then(|| Zeroizing::new(String::new()))
                } else {
                    self.secret_value(target, password_field).map(|v| Zeroizing::new(v.expose().to_string()))
                };
                match (u.map(Zeroizing::new), p) {
                    (Some(u), Some(p)) => {
                        let pair = Zeroizing::new(format!("{}:{}", u.as_str(), p.as_str()));
                        let label = format!("{}#{}:{}", target.reference, basic_user_label(user), password_field);
                        let sent = Zeroizing::new(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(pair.as_bytes())));
                        let mut items = vec![MaskItem::new(label.clone(), pair.as_bytes())];
                        items.extend(mask::sent_items(&label, sent.as_bytes()));
                        items
                    }
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        }
    }

    fn secret_value(&self, target: &Target, field: &str) -> Option<SecretValue> {
        let r = Reference::parse(&target.reference).ok()?;
        self.secrets.secret(&SecretId::conn(&r, field))
    }

    /// The call log, when the engine has one.
    pub fn log(&self) -> Option<&CallLog> {
        self.log.as_ref()
    }

    /// Run one call on this thread (a worker's; never the UI thread).
    pub fn call(&self, target: &Target, req: &AgentRequest, ctx: &CallContext, gate: &dyn Gate) -> Result<Response, CallError> {
        self.call_logged(target, req, ctx, gate).0
    }

    /// [`Engine::call`], with the call-log entry of the call (the vault service's record of a
    /// hub call is built from it).
    pub fn call_logged(&self, target: &Target, req: &AgentRequest, ctx: &CallContext, gate: &dyn Gate) -> (Result<Response, CallError>, LogEntry) {
        let started = std::time::Instant::now();
        let mut logged_path = None;
        // The binding first: a target whose keys are not bound to its base reads none of
        // them (not even the `basic` pair for the masks).
        let bound = self.binding(target);
        let masks = match bound {
            Ok(()) => self.masks(target),
            Err(_) => Masks { vault: self.masker(), pair: None },
        };
        let mut result = match bound {
            Ok(()) => self.call_inner(target, req, ctx, gate, &masks, &mut logged_path),
            Err(e) => Err(e),
        };
        // Every text that leaves the engine is masked, errors included.
        if let Err(e) = &mut result {
            masks.mask_error(e);
        }
        let entry = self.write_log(target, req, ctx, &masks, logged_path, &result, started);
        (result, entry)
    }

    /// The request rules, the secret check and the sealed-base-URL and CA check, with no network: the
    /// binding (`bad_base_url` when the keys are not bound to the target's base), the request
    /// built from the agent's (one grammar with [`Engine::call`]: `call` runs the same checks
    /// again on its worker), `vault_locked` when the masks cannot be built, `secret_in_request`
    /// when any form of any stored secret is in the URL, a header or the body, the CA file's
    /// digest (`bad_base_url` when it is not the sealed one), and `no_keys` when the target's
    /// keys are missing. The credentials read for that last check are wiped at once. Errors
    /// are masked. Nothing is logged: a caller that refuses the call on this answer logs it
    /// with [`Engine::log_refused`].
    pub fn check(&self, target: &Target, req: &AgentRequest) -> Result<Prepared, CallError> {
        self.check_in(target, req, false)
    }

    /// Does any string the agent supplied hold a form of any stored secret?
    /// `req`: a `fetch`'s request, checked like the agent's path (its pieces raw and decoded,
    /// every JSON member name and string at any depth); `strings`: every other argument. Run
    /// before anything is built from them, so no answer can echo a key the masker would label.
    /// A masker that could not be built answers false here (every tool then refuses anyway).
    pub fn holds_secret(&self, req: Option<&AgentRequest>, strings: &[&str]) -> bool {
        self.holds_secret_in(&[], req, strings)
    }

    /// [`Engine::holds_secret`] with the `basic` pair and sent credential of each of `targets`
    /// (bound to their base) too: one encoding step of a sent Basic value is a key in the
    /// request where no request is built.
    pub fn holds_secret_in(&self, targets: &[Target], req: Option<&AgentRequest>, strings: &[&str]) -> bool {
        let items: Vec<MaskItem> = targets.iter().filter(|t| self.binding(t).is_ok()).flat_map(|t| self.pair_items(t)).collect();
        let m = Masks { vault: self.masker(), pair: (!items.is_empty()).then(|| Masker::new(items)) };
        if m.is_broken() {
            return false;
        }
        strings.iter().any(|s| m.find(s.as_bytes()).is_some() || m.find(&percent_encoding::percent_decode_str(s).collect::<Vec<u8>>()).is_some())
            || req.is_some_and(|r| raw_secret(r, &m).is_some() || m.find(r.method.as_bytes()).is_some())
    }

    /// The request's access as the agent gave it, before it is built: the
    /// method and path against the template's read POSTs, a method-override header (the
    /// agent's or a fixed one) or a `_method` parameter making it a write. A Plan chat's write is refused on this, before
    /// any other check, so its answer is the same whatever the arguments hold.
    pub fn access_of(target: &Target, req: &AgentRequest) -> Access {
        let overrides = |k: &String| METHOD_OVERRIDE_HEADERS.iter().any(|o| k.eq_ignore_ascii_case(o));
        // the template's fixed headers too, as `checked` reads them
        if req.headers.iter().any(|(k, _)| overrides(k)) || target.fixed_headers.iter().any(|(k, _)| overrides(k)) || method_parameter(req) {
            return Access::Write;
        }
        request::classify(&req.method, &req.path, &target.read_posts)
    }

    /// [`Engine::check`] for a chat that changes nothing (`read_only`): a write is refused
    /// `read_only_mode` BEFORE the secret check, so a write's answer in Plan
    /// says nothing about whether it held a stored key.
    pub fn check_in(&self, target: &Target, req: &AgentRequest, read_only: bool) -> Result<Prepared, CallError> {
        let bound = self.binding(target);
        let masks = match bound {
            Ok(()) => self.masks(target),
            Err(_) => Masks { vault: self.masker(), pair: None },
        };
        let result = bound.and_then(|()| self.checked(target, req, &masks, &mut None, read_only).map(|(p, _, _)| p));
        result.map_err(|mut e| {
            let before = e.message.clone();
            masks.mask_error(&mut e);
            // A message the masker changed (the vault's masks or this call's own pair
            // masks) echoed the agent's own text with a key in it: that is a key in the request,
            // answered as one (the service spends the turn, the app shows its row), never by a
            // sentence that would differ from a miss's at no cost
            if e.message != before {
                e.code = Code::SecretInRequest;
                e.message = SECRET_IN_REQUEST.to_string();
            }
            e
        })
    }

    /// Write the call-log line of a call refused before it reached a worker (the answer of
    /// [`Engine::check`], or the caller's own refusal of the prepared request), as
    /// [`Engine::call`] writes its own: the outcome's code, the path masked, never a body. The
    /// entry is returned, written or not.
    pub fn log_refused(&self, target: &Target, req: &AgentRequest, ctx: &CallContext, e: &CallError) -> LogEntry {
        let masks = match self.binding(target) {
            Ok(()) => self.masks(target),
            Err(_) => Masks { vault: self.masker(), pair: None },
        };
        let mut e = e.clone();
        masks.mask_error(&mut e);
        self.write_log(target, req, ctx, &masks, None, &Err(e), std::time::Instant::now())
    }

    /// The call-log entry [`Engine::log_refused`] would write for a call that ends with `e`
    /// after its request was prepared (`path_and_query`), NOT written: the record of a hub call
    /// the vault service ends itself (a cancel).
    pub fn entry_of(&self, target: &Target, req: &AgentRequest, path_and_query: &str, e: &CallError) -> LogEntry {
        let masks = match self.binding(target) {
            Ok(()) => self.masks(target),
            Err(_) => Masks { vault: self.masker(), pair: None },
        };
        let mut e = e.clone();
        masks.mask_error(&mut e);
        self.entry(target, req, &CallContext::default(), &masks, Some(path_and_query.to_string()), &Err(e), std::time::Instant::now())
    }

    #[allow(clippy::too_many_arguments)]
    fn write_log(
        &self,
        target: &Target,
        req: &AgentRequest,
        ctx: &CallContext,
        masks: &Masks,
        logged_path: Option<String>,
        result: &Result<Response, CallError>,
        started: std::time::Instant,
    ) -> LogEntry {
        let entry = self.entry(target, req, ctx, masks, logged_path, result, started);
        let Some(log) = &self.log else { return entry };
        // The call is not held back by its log line: the failure is kept
        // for the Vault view, in words with no path, until a write succeeds again.
        let failed = log.append(&target.template, &entry).err().map(|e| {
            log::warn!("vault: the call log could not be written: {e}");
            log_failure(&e)
        });
        *self.log_error.lock().unwrap_or_else(|p| p.into_inner()) = failed;
        entry
    }

    /// The call-log entry of a call: every text masked, query values elided unless the
    /// template keeps them, no path for a request refused for carrying a key.
    #[allow(clippy::too_many_arguments)]
    fn entry(
        &self,
        target: &Target,
        req: &AgentRequest,
        ctx: &CallContext,
        masks: &Masks,
        logged_path: Option<String>,
        result: &Result<Response, CallError>,
        started: std::time::Instant,
    ) -> LogEntry {
        // A request refused for carrying a key logs no path and no query: Ferrum's encoding of
        // the agent's text (base64's `+` and `/` as `%2B`, `%2F`) can hide a key from the mask.
        let path = if result.as_ref().is_err_and(|e| e.code == Code::SecretInRequest) {
            REFUSED_PATH.to_string()
        } else {
            let path = logged_path.unwrap_or_else(|| request::printable(&req.path));
            let path = crate::log::log_path(&path, target.log_query_values);
            masks.mask_text(&path).0
        };
        let (status, outcome, bytes, masked) = match result {
            Ok(r) => (Some(r.status), "ok".to_string(), Some(r.bytes), r.masked),
            Err(e) => (e.status, e.code.as_str().to_string(), None, 0),
        };
        let reached = result.is_ok() || result.as_ref().is_err_and(|e| e.status.is_some());
        LogEntry {
            at: crate::log::now_utc(),
            connection: target.reference.clone(),
            method: request::printable(&req.method),
            path,
            status,
            outcome,
            ms: reached.then(|| started.elapsed().as_millis() as u64),
            bytes,
            masked,
            who: masks.mask_text(&ctx.who).0,
            why: masks.mask_text(&ctx.why).0,
        }
    }

    /// The checks [`Engine::check`] and [`Engine::call`] share (one grammar): the prepared
    /// request, the CA bytes to use, and the credentials.
    /// `logged_path`: set to the built path and query once the request is built.
    fn checked(&self, target: &Target, req: &AgentRequest, masker: &Masks, logged_path: &mut Option<String>, read_only: bool) -> Result<(Prepared, Option<Vec<u8>>, Creds), CallError> {
        let mut prepared = request::prepare(target, req, &self.config.version)?;
        *logged_path = Some(prepared.path_and_query.clone());
        // A header or a `_method` parameter that changes the method the server acts on makes
        // the request a write.
        if prepared.headers.iter().any(|(k, _)| METHOD_OVERRIDE_HEADERS.iter().any(|o| k.eq_ignore_ascii_case(o))) || method_parameter(req) {
            prepared.access = Access::Write;
        }
        // The chat's mode first: a write in Plan is refused alike whatever it holds.
        if read_only && prepared.access == Access::Write {
            return Err(CallError::new(Code::ReadOnlyMode, "the chat is in a mode that changes nothing"));
        }
        if masker.is_broken() {
            return Err(CallError::new(Code::VaultLocked, "the secrets could not be prepared for masking"));
        }
        // A request that carries any form of any stored secret is refused: in the agent's
        // pieces as given (before Ferrum percent-encodes or serialises them, which would hide a
        // form with a byte outside `-._~` and letters and digits), and in the request as sent.
        let carried = raw_secret(req, masker)
            .or_else(|| masker.find(prepared.url.as_bytes()))
            .or_else(|| prepared.headers.iter().find_map(|(k, v)| masker.find(k.as_bytes()).or_else(|| masker.find(v.as_bytes()))))
            .or_else(|| prepared.body.as_deref().and_then(|b| masker.find(b)));
        if let Some(label) = carried {
            // The label (reference and field) is for the log: telling the agent would say which
            // key a guessed string is, of any connection.
            log::warn!("vault: a request to {} carried a stored secret ({label}); refused", target.reference);
            return Err(CallError::new(Code::SecretInRequest, SECRET_IN_REQUEST));
        }
        // The CA file: ONE read, its digest checked against the copy's, and those bytes used.
        let ca = match &target.ca {
            Some((p, digest)) => Some(http::read_ca_file(p, digest, &target.template).map_err(send_error)?),
            None => None,
        };
        // used for `https` only: then it must hold a certificate (never the OS roots alone)
        if let Some(b) = &ca
            && prepared.url.starts_with("https://")
        {
            http::check_ca_certificates(b, &target.template).map_err(send_error)?;
        }
        let creds = self.credentials(target)?;
        Ok((prepared, ca, creds))
    }

    fn call_inner(
        &self,
        target: &Target,
        req: &AgentRequest,
        ctx: &CallContext,
        gate: &dyn Gate,
        masker: &Masks,
        logged_path: &mut Option<String>,
    ) -> Result<Response, CallError> {
        let started = std::time::Instant::now();
        let cancelled = || CallError::new(Code::Cancelled, "the call was cancelled");
        if ctx.cancelled() {
            return Err(cancelled());
        }
        let (prepared, ca, creds) = self.checked(target, req, masker, logged_path, false)?;
        match gate.decide(&prepared) {
            Decision::Allow => {}
            Decision::Deny => return Err(CallError::new(Code::Denied, "the request was denied")),
            Decision::ReadOnly => {
                return Err(CallError::new(Code::ReadOnlyMode, "the chat is in a mode that changes nothing"));
            }
            Decision::Cancelled => return Err(cancelled()),
        }
        if ctx.cancelled() {
            return Err(cancelled());
        }
        let max_wait = ctx.single_fetch.then_some(Duration::from_secs(10));
        let _permit = self
            .limits
            .acquire_as(if ctx.terminal { limits::Class::Terminal } else { limits::Class::Main }, &target.template, target.limits, max_wait, &*self.clock)
            .map_err(|_| CallError::new(Code::RateLimited, format!("{} is rate limited; try again later", target.template)))?;

        let mut url = Zeroizing::new(prepared.url.clone());
        if let Some((param, value)) = &creds.query {
            let sep = if url.contains('?') { '&' } else { '?' };
            url.push(sep);
            // `append_query` puts no `&` before the first pair of an empty string.
            let mut pair = String::new();
            url::append_query(&mut pair, param, value);
            url.push_str(&pair);
            zeroize::Zeroize::zeroize(&mut pair);
        }
        let mut headers = prepared.headers.clone();
        for (k, v) in &creds.headers {
            headers.push((k.clone(), v.to_string()));
        }
        let wire = http::Wire {
            method: &prepared.method,
            url: &url,
            headers: &headers,
            body: prepared.body.as_deref(),
            limit: http::MAX_READ,
            timeout: Duration::from_secs(target.timeout_secs.clamp(1, 120)),
            https: url.starts_with("https://"),
            ca: ca.as_deref(),
        };
        let mut retries = 0;
        let raw = loop {
            if ctx.cancelled() {
                break Err(cancelled());
            }
            let r = match self.client.send(&wire) {
                Ok(r) => r,
                Err(e) => break Err(send_error(e)),
            };
            if !(ctx.retry_rate_limited && (r.status == 429 || r.status == 503)) {
                break Ok(r);
            }
            // Plans and bulk tests: wait what the service says, at most 60 s, 3 times.
            let wait = r.headers.iter().find(|(k, _)| k == "retry-after").and_then(|(_, v)| v.trim().parse::<u64>().ok());
            match wait {
                Some(s) if s <= 60 && retries < 3 => {
                    retries += 1;
                    // In slices of a second, so that a cancel (Vault turned off, Stop) ends the
                    // wait at the next slice, not after up to a minute.
                    for _ in 0..s {
                        if ctx.cancelled() {
                            break;
                        }
                        self.clock.sleep(Duration::from_secs(1));
                    }
                }
                Some(_) => {
                    break Err(CallError {
                        code: Code::RateLimited,
                        message: "rate limited by the service".into(),
                        status: Some(r.status),
                        headers: returned_headers(&r.headers),
                    });
                }
                None => break Ok(r),
            }
        };
        for (_, v) in &mut headers {
            zeroize::Zeroize::zeroize(v);
        }
        drop(creds);
        let raw = raw?;
        if ctx.cancelled() {
            return Err(cancelled());
        }
        Ok(self.response(masker, &prepared, raw, started.elapsed().as_millis() as u64))
    }

    /// Where the source binds the target's keys: refused,
    /// before any secret is read, when they are bound to no base (`Unsealed`: not in the
    /// sealed copy) or to another base than the target's (an edit outside Ferrum). The
    /// service builds targets from the copy; this is the second line.
    fn binding(&self, target: &Target) -> Result<(), CallError> {
        let ok = match self.secrets.bound(&target.reference) {
            Bound::NotBound => true,
            Bound::Unsealed => false,
            Bound::Sealed { base } => crate::seal::normalise_base(&target.base_url).is_some_and(|b| b == base),
        };
        if ok {
            Ok(())
        } else {
            Err(CallError::new(Code::BadBaseUrl, format!("{} changed since you last confirmed it; open Vault to review it", target.reference)))
        }
    }

    /// The credentials of a target, read from the vault (after [`Engine::binding`]).
    fn credentials(&self, target: &Target) -> Result<Creds, CallError> {
        let reference = Reference::parse(&target.reference)
            .map_err(|e| CallError::new(Code::BadRequest, format!("{} is not a connection reference: {e}", target.reference)))?;
        let get = |field: &str| -> Result<Zeroizing<String>, CallError> {
            match self.secrets.secret(&SecretId::conn(&reference, field)) {
                Some(v) => Ok(Zeroizing::new(v.expose().to_string())),
                None => Err(CallError::new(Code::NoKeys, format!("{} has no value for {field}", target.reference))),
            }
        };
        let mut c = Creds { headers: Vec::new(), query: None };
        match &target.auth {
            Auth::None => {}
            Auth::Bearer { field } => {
                let v = get(field)?;
                c.headers.push(("Authorization".into(), Zeroizing::new(format!("Bearer {}", v.as_str()))));
            }
            Auth::Basic { user, password_field } => {
                let u = match user {
                    BasicUser::Secret(f) => get(f)?,
                    BasicUser::Plain(u) => Zeroizing::new(u.clone()),
                };
                let p = match (password_field.is_empty(), user) {
                    // the key as the user name (`curl -u <key>:`): the empty password is sent
                    (true, BasicUser::Secret(_)) => Zeroizing::new(String::new()),
                    // a plain user name and no password: no key at all, nothing is sent
                    (true, BasicUser::Plain(_)) => return Err(CallError::new(Code::NoKeys, format!("{} has no key", target.reference))),
                    (false, _) => get(password_field)?,
                };
                let pair = Zeroizing::new(format!("{}:{}", u.as_str(), p.as_str()));
                use base64::Engine as _;
                let enc = Zeroizing::new(base64::engine::general_purpose::STANDARD.encode(pair.as_bytes()));
                c.headers.push(("Authorization".into(), Zeroizing::new(format!("Basic {}", enc.as_str()))));
            }
            Auth::Header { header, prefix, field } => {
                let v = get(field)?;
                c.headers.push((header.clone(), Zeroizing::new(format!("{prefix}{}", v.as_str()))));
            }
            Auth::Query { param, field } => c.query = Some((param.clone(), get(field)?)),
        }
        for (header, field) in target.extra_secret_headers.iter().take(3) {
            c.headers.push((header.clone(), get(field)?));
        }
        Ok(c)
    }

    /// The agent's view of a response: listed headers, a text body masked and cut, or a
    /// note for a binary one.
    fn response(&self, masker: &Masks, p: &Prepared, raw: http::RawResponse, elapsed_ms: u64) -> Response {
        let mut masked = 0;
        let mut headers = returned_headers(&raw.headers);
        for (_, v) in &mut headers {
            let (m, n) = masker.mask_text(v);
            *v = m;
            masked += n;
        }
        let ctype = raw
            .headers
            .iter()
            .find(|(k, _)| k == "content-type")
            .map(|(_, v)| v.split(';').next().unwrap_or("").trim().to_ascii_lowercase());
        let bytes = raw.body.len() as u64;
        let text = match &ctype {
            Some(t) => is_text_type(t),
            None => std::str::from_utf8(&raw.body).is_ok(),
        };
        let mut escapes_unchecked = false;
        let (body, note, truncated) = if p.method == "HEAD" {
            (None, None, false)
        } else if text {
            let (m, n) = masker.mask(&raw.body);
            masked += n;
            // A JSON body: its decoded strings too (a key in `\uXXXX` escapes; the agent's own
            // parse would decode it).
            let (m, k, deep) = masker.mask_decoded(&raw.body, m);
            masked += k;
            escapes_unchecked = deep;
            let mut s = String::from_utf8_lossy(&m).into_owned();
            let truncated = s.len() > p.max_response_bytes;
            if truncated {
                let mut cut = p.max_response_bytes;
                while !s.is_char_boundary(cut) {
                    cut -= 1;
                }
                s.truncate(cut);
            }
            (Some(s), None, truncated)
        } else {
            // the service's own type, masked as every returned header is before it is cut and
            // lower-cased (a hostile service can write a key there)
            let raw_type = raw.headers.iter().find(|(k, _)| k == "content-type").map(|(_, v)| v.as_str());
            let t = match raw_type {
                Some(v) => {
                    let (m, n) = masker.mask_text(v);
                    masked += n;
                    m.split(';').next().unwrap_or("").trim().to_ascii_lowercase()
                }
                None => "unknown type".into(),
            };
            (None, Some(format!("binary response ({t}, {} bytes) not shown", group_thousands(bytes))), false)
        };
        Response { status: raw.status, headers, body, note, escapes_unchecked, bytes, truncated, masked, elapsed_ms }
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
        self.submit_logged(target, req, ctx, gate, move |r, _| done(r));
    }

    /// [`Engine::submit`], `done` getting the call's call-log entry too.
    pub fn submit_logged(
        self: &Arc<Self>,
        target: Target,
        req: AgentRequest,
        ctx: CallContext,
        gate: Arc<dyn Gate>,
        done: impl FnOnce(Result<Response, CallError>, LogEntry) + Send + 'static,
    ) {
        self.queue(Job::Call { target, req, ctx, gate, done: Box::new(done) });
    }

    /// Run `f` on a worker of the same pool (at most 8 threads, started on demand, none left
    /// when idle): work of the vault service's that must not run on its thread.
    pub fn submit_task(self: &Arc<Self>, f: impl FnOnce() + Send + 'static) {
        self.queue(Job::Task(Box::new(f)));
    }

    /// The queue of a class of work, and its most workers.
    fn pool_of(&self, terminal: bool) -> (&Mutex<PoolState>, usize) {
        if terminal { (&self.terminals, TERMINAL_WORKERS) } else { (&self.pool, pool_size(self.config.workers)) }
    }

    fn queue(self: &Arc<Self>, job: Job) {
        let terminal = job.terminal();
        let (pool, size) = self.pool_of(terminal);
        let spawn = {
            let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
            p.queue.push_back(job);
            if p.workers < size {
                p.workers += 1;
                true
            } else {
                false
            }
        };
        if spawn {
            let me = self.clone();
            let started = std::thread::Builder::new().name("vault-worker".into()).spawn(move || me.work(terminal));
            if started.is_err() {
                // No thread: run what is queued here rather than lose it.
                let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
                p.workers -= 1;
                let jobs: Vec<Job> = p.queue.drain(..).collect();
                drop(p);
                for j in jobs {
                    j.run(self);
                }
            }
        }
    }

    /// A worker: the first queued job it may run (an agent's call only while fewer than
    /// [`agent_workers`] run), until none is left; then it ends. An agent's call left queued
    /// is taken by the worker of the next agent's call that ends.
    fn work(&self, terminal: bool) {
        let (pool, size) = self.pool_of(terminal);
        let most = if terminal { size } else { agent_workers(size) };
        loop {
            let (job, agents) = {
                let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
                let free = p.agents < most;
                match p.queue.iter().position(|j| free || !j.agents()).and_then(|i| p.queue.remove(i)) {
                    Some(j) => {
                        let a = j.agents();
                        if a {
                            p.agents += 1;
                        }
                        (j, a)
                    }
                    None => {
                        p.workers -= 1;
                        return;
                    }
                }
            };
            job.run(self);
            if agents {
                let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
                p.agents -= 1;
            }
        }
    }

    /// GET an OpenAPI document once on a worker; `done` gets
    /// the body on that worker. Only the vault service calls it, on the user's own command
    /// (`AttachOpenApi`): never on its thread, never for an agent's call, never by itself.
    ///
    /// No redirect is followed (a `3xx` is an error that does not repeat its `Location`), at most
    /// 16 MiB is read, the whole fetch takes at most 30 s, the body must be text (JSON, YAML,
    /// `text/*`, or no type and UTF-8), and it is masked with every key of the vault before
    /// `done` sees it. `cancel` set: the answer is `cancelled` and the body is not used.
    ///
    /// `creds`: the target of the instance whose keys the user chose, built by the service from
    /// the sealed copy. Then, again here, its keys must be bound to its base (`binding`) and the
    /// URL must be under that base ([`url::document_url`]: same scheme, host and port, the path
    /// as typed under the base path followed by `/`, the path grammar); the template's fixed
    /// headers and the credentials are added, through its CA file when it has one. Without
    /// `creds` nothing of any connection is sent. A URL carrying a form of any stored secret is
    /// refused. Every error text is masked.
    pub fn fetch_document(self: &Arc<Self>, url: &str, creds: Option<Target>, cancel: Arc<AtomicBool>, done: Box<dyn FnOnce(Result<Vec<u8>, CallError>) + Send>) {
        let me = self.clone();
        let url = url.to_string();
        self.submit_task(move || {
            let r = me.document(&url, creds.as_ref(), &cancel);
            done(r);
        });
    }

    /// [`Engine::fetch_document`] on this thread.
    /// A fetch that sends a connection's keys leaves one call-log line under its template (who
    /// `you`, why `OpenAPI document`, the path and query relative to the base, masked and with
    /// query values dropped as for any call); a keyless one belongs to no connection and leaves
    /// none.
    fn document(&self, url: &str, creds: Option<&Target>, cancel: &AtomicBool) -> Result<Vec<u8>, CallError> {
        let started = std::time::Instant::now();
        let bound = creds.map_or(Ok(()), |t| self.binding(t));
        let masks = match (creds, &bound) {
            (Some(t), Ok(())) => self.masks(t),
            _ => Masks { vault: self.masker(), pair: None },
        };
        let mut logged = None;
        let r = bound.and_then(|()| self.document_inner(url, creds, cancel, &masks, &mut logged));
        let r = r.map_err(|mut e| {
            masks.mask_error(&mut e);
            e
        });
        if let Some(t) = creds {
            let ctx = CallContext { who: "you".into(), why: DOCUMENT_WHY.into(), ..CallContext::default() };
            let req = AgentRequest::get(logged.as_deref().unwrap_or("/"));
            let shown = r.as_ref().map(|(status, body, masked)| Response {
                status: *status,
                headers: Vec::new(),
                body: None,
                note: None,
                escapes_unchecked: false,
                bytes: body.len() as u64,
                truncated: false,
                masked: *masked,
                elapsed_ms: started.elapsed().as_millis() as u64,
            });
            self.write_log(t, &req, &ctx, &masks, logged, &shown.map_err(|e| e.clone()), started);
        }
        r.map(|(_, body, _)| body)
    }

    /// The fetch: (status, the masked body, matches masked). `logged`: with keys, set to the path
    /// and query relative to the base once the URL is built (before the credentials are added).
    fn document_inner(&self, url: &str, creds: Option<&Target>, cancel: &AtomicBool, masks: &Masks, logged: &mut Option<String>) -> Result<(u16, Vec<u8>, usize), CallError> {
        let cancelled = || CallError::new(Code::Cancelled, "the fetch was cancelled");
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        if masks.is_broken() {
            return Err(CallError::new(Code::VaultLocked, "the secrets could not be prepared for masking"));
        }
        let bad = |e: url::UrlError| CallError::new(Code::BadRequest, e.reason());
        let under = match creds {
            Some(t) => Some((url::parse_base(&t.base_url, t.allow_http).map_err(|e| CallError::new(Code::BadBaseUrl, e.reason()))?, t.allow_encoded_slash)),
            None => None,
        };
        // Without keys the service applied the template's sealed `allow_http`; here only the
        // shape is checked again.
        let mut send = url::document_url(url, true, under.as_ref().map(|(b, s)| (b, *s))).map_err(bad)?;
        if let Some((b, _)) = &under {
            *logged = send.get(b.as_url().len()..).map(str::to_string);
        }
        let decoded = percent_encoding::percent_decode_str(&send).decode_utf8_lossy().into_owned();
        if masks.find(url.as_bytes()).or_else(|| masks.find(send.as_bytes())).or_else(|| masks.find(decoded.as_bytes())).is_some() {
            return Err(CallError::new(Code::SecretInRequest, DOCUMENT_SECRET));
        }
        let mut headers: Vec<(String, String)> = vec![
            ("Accept".into(), "application/json".into()),
            ("User-Agent".into(), format!("Ferrum/{}", self.config.version)),
            ("Accept-Encoding".into(), "identity".into()),
        ];
        let mut ca = None;
        if let Some(t) = creds {
            if let Some((p, digest)) = &t.ca {
                let b = http::read_ca_file(p, digest, &t.template).map_err(send_error)?;
                if send.starts_with("https://") {
                    http::check_ca_certificates(&b, &t.template).map_err(send_error)?;
                }
                ca = Some(b);
            }
            headers.extend(t.fixed_headers.iter().cloned());
            let c = self.credentials(t)?;
            if let Some((param, value)) = &c.query {
                let q = send.split_once('?').map_or("", |(_, q)| q);
                if q.split('&').any(|kv| kv.split('=').next().is_some_and(|n| n.eq_ignore_ascii_case(param))) {
                    return Err(CallError::new(Code::BadRequest, NOT_UNDER_BASE_QUERY));
                }
                send.push(if send.contains('?') { '&' } else { '?' });
                let mut pair = String::new();
                url::append_query(&mut pair, param, value);
                send.push_str(&pair);
                zeroize::Zeroize::zeroize(&mut pair);
            }
            for (k, v) in &c.headers {
                headers.push((k.clone(), v.to_string()));
            }
        }
        let send = Zeroizing::new(send);
        let wire = http::Wire {
            method: "GET",
            url: send.as_str(),
            headers: &headers,
            body: None,
            limit: crate::openapi::MAX_DOCUMENT_BYTES as u64,
            timeout: DOCUMENT_TIMEOUT,
            https: send.starts_with("https://"),
            ca: ca.as_deref(),
        };
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        let raw = self.client.send(&wire);
        for (_, v) in &mut headers {
            zeroize::Zeroize::zeroize(v);
        }
        let raw = raw.map_err(|e| match e {
            http::SendError::TooLarge { status, .. } => CallError { code: Code::TooLarge, message: "the document is over 16 MiB".into(), status: Some(status), headers: Vec::new() },
            e => send_error(e),
        })?;
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        if (300..400).contains(&raw.status) {
            return Err(CallError::new(Code::BadRequest, format!("the document URL answered with a redirect (status {}); Ferrum does not follow redirects", raw.status)));
        }
        if !(200..300).contains(&raw.status) {
            return Err(CallError::new(Code::BadRequest, format!("the document URL answered with status {}", raw.status)));
        }
        let ctype = raw.headers.iter().find(|(k, _)| k == "content-type").map(|(_, v)| v.split(';').next().unwrap_or("").trim().to_ascii_lowercase());
        let text = match &ctype {
            Some(t) => is_text_type(t) || t == "application/yaml" || t == "application/x-yaml",
            None => std::str::from_utf8(&raw.body).is_ok(),
        };
        if !text {
            let t = ctype.unwrap_or_default();
            return Err(CallError::new(Code::BadRequest, format!("the document is not text ({})", request::printable(&t))));
        }
        let (body, n) = masks.mask(&raw.body);
        Ok((raw.status, body, n))
    }

    /// Worker threads alive now (0 when idle).
    pub fn workers(&self) -> usize {
        self.pool.lock().map(|p| p.workers).unwrap_or(0)
    }
}

/// Tests (`test-hooks` only): how many response bodies were parsed for the decoded pass.
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub fn decoded_parses() -> usize {
    DECODED_PARSES.load(Ordering::SeqCst)
}

#[cfg(feature = "test-hooks")]
static DECODED_PARSES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The call log's why of a document fetch with a connection's keys.
pub const DOCUMENT_WHY: &str = "OpenAPI document";

/// A document URL carrying a form of a stored secret (the label goes nowhere).
pub const DOCUMENT_SECRET: &str = "the document URL contains a stored secret";
/// A document URL that already names the template's query auth parameter.
const NOT_UNDER_BASE_QUERY: &str = "the document URL already has this connection's key parameter";

/// The call log's path for a request refused with `secret_in_request`.
pub const REFUSED_PATH: &str = "[refused: it carried a stored secret]";

/// The one sentence an agent gets for `secret_in_request` (the matched key goes to the log).
/// An error whose message would have echoed the agent's text through the masker.
pub const ARGUMENTS_REFUSED: &str = "the request was refused";
/// `too_large` for a response read past 8 MiB (the service adds " (status <n>)"); the local
/// endpoint answers it `502`, not the request's `413`.
pub const RESPONSE_TOO_LARGE: &str = "the response is over 8 MiB";
pub const SECRET_IN_REQUEST: &str = "the request contains a stored secret; the agent never needs one";

/// A parameter that many servers act on instead of the request's method: `_method` (any
/// case) as a query name, a form-body name (split on `&` and `;`, `+` and percent-decoded) or
/// a multipart part's name (`name="_method"`, either quote or none), whatever the
/// Content-Type; query and form names as PHP reads them (leading spaces dropped; `.`, a space
/// and `[` turned into `_`, so `.method` counts); and a top-level JSON member (`body`, or a
/// `body_text` that parses as JSON) named exactly `_method`, any case. Fail closed: a false
/// match only turns a read by rule into a card.
pub fn method_parameter(req: &AgentRequest) -> bool {
    let exact = |k: &str| k.eq_ignore_ascii_case("_method");
    let as_php = |k: &str| {
        let k: String = k.trim().chars().map(|c| if matches!(c, '.' | ' ' | '[') { '_' } else { c }).collect();
        exact(&k)
    };
    if req.query.as_ref().is_some_and(|q| q.keys().any(|k| as_php(k))) {
        return true;
    }
    if req.body.as_ref().and_then(|b| b.as_object()).is_some_and(|o| o.keys().any(|k| exact(k))) {
        return true;
    }
    let Some(t) = &req.body_text else { return false };
    let json = serde_json::from_str::<serde_json::Value>(t).ok();
    json.as_ref().and_then(|b| b.as_object()).is_some_and(|o| o.keys().any(|k| exact(k)))
        || t.split(['&', ';']).any(|pair| {
            let name = pair.split('=').next().unwrap_or("").replace('+', " ");
            percent_encoding::percent_decode_str(&name).decode_utf8().is_ok_and(|n| as_php(&n))
        })
        || multipart_method(t)
}

/// A multipart part named `_method`: `name=` (any case) followed by `_method`, quoted with
/// `"` or `'` or not at all, and then no further name character.
fn multipart_method(t: &str) -> bool {
    let lower = t.to_ascii_lowercase();
    lower.match_indices("name=").any(|(i, m)| {
        let rest = &lower[i + m.len()..];
        let rest = rest.strip_prefix(['"', '\'']).unwrap_or(rest);
        rest.strip_prefix("_method").is_some_and(|after| !after.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' || c == '['))
    })
}

/// The first stored secret found in the agent's own pieces as given: the path (and the path
/// percent-decoded), each query name and value, each header name and value, the body text,
/// and every name and string of a JSON body (and of a form body, decoded).
fn raw_secret<'a>(req: &AgentRequest, m: &'a Masks) -> Option<&'a str> {
    let decoded = |s: &str| percent_encoding::percent_decode_str(s).collect::<Vec<u8>>();
    if let Some(l) = m.find(req.path.as_bytes()).or_else(|| m.find(&decoded(&req.path))) {
        return Some(l);
    }
    if let Some(q) = &req.query {
        for (k, v) in q {
            if let Some(l) = m.find(k.as_bytes()) {
                return Some(l);
            }
            let items: Vec<&serde_json::Value> = match v {
                serde_json::Value::Array(a) => a.iter().collect(),
                v => vec![v],
            };
            for it in items {
                let text = match it {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                if let Some(l) = m.find(text.as_bytes()) {
                    return Some(l);
                }
            }
        }
    }
    if let Some(l) = req.headers.iter().find_map(|(k, v)| m.find(k.as_bytes()).or_else(|| m.find(v.as_bytes()))) {
        return Some(l);
    }
    if let Some(t) = &req.body_text {
        if let Some(l) = m.find(t.as_bytes()) {
            return Some(l);
        }
        for pair in t.split('&') {
            if let Some(l) = m.find(&decoded(&pair.replace('+', " "))) {
                return Some(l);
            }
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(t)
            && let Some(l) = json_secret(&v, m)
        {
            return Some(l);
        }
    }
    req.body.as_ref().and_then(|b| json_secret(b, m))
}

/// Every member name and string of a JSON value, raw (iterative: no recursion on agent data).
fn json_secret<'a>(v: &serde_json::Value, m: &'a Masks) -> Option<&'a str> {
    let mut stack = vec![v];
    while let Some(v) = stack.pop() {
        match v {
            serde_json::Value::String(s) => {
                if let Some(l) = m.find(s.as_bytes()) {
                    return Some(l);
                }
            }
            serde_json::Value::Array(a) => stack.extend(a),
            serde_json::Value::Object(o) => {
                for (k, x) in o {
                    if let Some(l) = m.find(k.as_bytes()) {
                        return Some(l);
                    }
                    stack.push(x);
                }
            }
            _ => {}
        }
    }
    None
}

/// The credentials of one call, wiped when dropped.
struct Creds {
    headers: Vec<(String, Zeroizing<String>)>,
    query: Option<(String, Zeroizing<String>)>,
}

/// The vault's masker and the call's own `basic` pair and sent credential, applied those first
/// (so the pair is replaced whole before its halves would be).
struct Masks {
    vault: Arc<Masker>,
    pair: Option<Masker>,
}

impl Masks {
    fn is_broken(&self) -> bool {
        self.vault.is_broken() || self.pair.as_ref().is_some_and(|p| p.is_broken())
    }
    fn mask(&self, data: &[u8]) -> (Vec<u8>, usize) {
        match &self.pair {
            Some(p) => {
                let (a, n) = p.mask(data);
                let (b, m) = self.vault.mask(&a);
                (b, n + m)
            }
            None => self.vault.mask(data),
        }
    }
    fn mask_text(&self, s: &str) -> (String, usize) {
        let (b, n) = self.mask(s.as_bytes());
        (String::from_utf8_lossy(&b).into_owned(), n)
    }
    /// An error's message and headers, masked.
    fn mask_error(&self, e: &mut CallError) {
        e.message = self.mask_text(&e.message).0;
        for (_, v) in &mut e.headers {
            *v = self.mask_text(v).0;
        }
    }
    fn find(&self, data: &[u8]) -> Option<&str> {
        self.pair.as_ref().and_then(|p| p.find(data)).or_else(|| self.vault.find(data))
    }
    /// [`Masker::mask_json`] with the call's pair, then the vault's.
    fn mask_json(&self, v: serde_json::Value) -> (serde_json::Value, usize) {
        let (v, n) = match &self.pair {
            Some(p) => p.mask_json(v),
            None => (v, 0),
        };
        let (v, m) = self.vault.mask_json(v);
        (v, n + m)
    }
    /// The decoded pass over a JSON body (`original`, as received; `masked`, after
    /// [`Masks::mask`]): its decoded strings, member names included, masked too
    /// ([`Masks::mask_json`]), since a key written with escapes is no listed byte form and the
    /// agent's own parse would give it back. Returns the body to give and the matches the decoded
    /// pass found.
    ///
    /// * Run only when `original` holds `\u` or `\/` ([`could_hide_a_key`]): no other escape
    ///   can change a key's bytes away from a listed form, so a body without one is left to the
    ///   byte mask and no tree of it is built.
    /// * The byte-masked body parses: on a match it becomes the re-serialised (compact) masked
    ///   document, otherwise it stays as it was.
    /// * It does not parse (the byte mask broke it, e.g. a digit-only key echoed as a number):
    ///   `original` is parsed instead, its decoded strings masked, re-serialised, and that masked
    ///   as bytes again (which catches the number); the result may no longer be JSON, and holds
    ///   no key. Neither parses: each line on its own ([`Masks::mask_decoded_lines`]: NDJSON).
    ///
    /// The third member: `original` is one JSON document nested deeper than the parser's limit
    /// (128), so its escaped strings were not decoded: masked as bytes only, and the caller
    /// says so.
    fn mask_decoded(&self, original: &[u8], masked: Vec<u8>) -> (Vec<u8>, usize, bool) {
        if !could_hide_a_key(original) {
            return (masked, 0, false);
        }
        #[cfg(feature = "test-hooks")]
        DECODED_PARSES.fetch_add(1, Ordering::SeqCst);
        match self.decode_one(original, &masked) {
            Some((b, n)) => (b, n, false),
            None => {
                let deep = too_deep(original);
                let (b, n) = self.mask_decoded_lines(original, masked);
                (b, n, deep)
            }
        }
    }

    /// [`Masks::mask_decoded`] of one JSON document: None when neither `masked` nor
    /// `original` parses (each is parsed at most once).
    fn decode_one(&self, original: &[u8], masked: &[u8]) -> Option<(Vec<u8>, usize)> {
        let (v, again) = match serde_json::from_slice::<serde_json::Value>(masked) {
            Ok(v) => (v, false),
            Err(_) => (serde_json::from_slice::<serde_json::Value>(original).ok()?, true),
        };
        let (v, n) = self.mask_json(v);
        if n == 0 && !again {
            return Some((masked.to_vec(), 0));
        }
        Some(match serde_json::to_vec(&v) {
            Ok(b) if again => (self.mask(&b).0, n),
            Ok(b) => (b, n),
            // Never the unmasked decode: nothing at all.
            Err(_) => (b"[masked]".to_vec(), n.max(1)),
        })
    }
}

impl Masks {
    /// A body that is no one JSON document either way (NDJSON, JSON lines, a log): each line
    /// through [`Masks::mask_decoded`] on its own, joined by `\n` again. A line
    /// of the masked body is paired with the original's line of the same number (the byte mask
    /// never removes a `\n`: no form of a key holds one); when the counts differ the masked
    /// line is its own original. Each line is parsed at most twice: linear in the body.
    fn mask_decoded_lines(&self, original: &[u8], masked: Vec<u8>) -> (Vec<u8>, usize) {
        if !masked.contains(&b'\n') {
            return (masked, 0);
        }
        // no vector of lines: the two bodies are walked side by side
        let lines = |b: &[u8]| b.iter().filter(|c| **c == b'\n').count();
        let paired = lines(&masked) == lines(original);
        let mut originals = original.split(|b| *b == b'\n');
        let mut out = Vec::with_capacity(masked.len());
        let mut n = 0;
        for (i, m) in masked.split(|b| *b == b'\n').enumerate() {
            if i > 0 {
                out.push(b'\n');
            }
            let o = if paired { originals.next().unwrap_or(m) } else { m };
            // a line with no escape that could hide a key, or that is no JSON: as it is
            match could_hide_a_key(o).then(|| self.decode_one(o, m)).flatten() {
                Some((b, k)) => {
                    n += k;
                    out.extend_from_slice(&b);
                }
                None => out.extend_from_slice(m),
            }
        }
        (out, n)
    }
}

/// A call-log write error in words, never a path: a link or another kind of file where the
/// log folder or file should be, else the kind of the OS error.
fn log_failure(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::InvalidInput => "the log folder or file is not a plain folder or file".to_string(),
        k => k.to_string(),
    }
}

/// Does a JSON text hold an escape whose decoding can turn a key into a form the byte mask
/// missed? Only `\u` and `\/` (see `mask::json_escape`, the forms listed): `\"` and `\\`
/// are the only ways to write `"` and `\` in a JSON string, so a key holding them is always in
/// a listed form; `\b \f \n \r \t` stand for control characters, which no key holds
/// (`check_secret_value`). `/` may be written plain or as `\/` and any character as `\uXXXX`,
/// mixed within one key: those two are the ones that matter. (`\\u`, an escaped backslash
/// followed by `u`, also counts: a needless parse, never a missed one.)
/// `b` fails to parse as JSON for the parser's recursion limit. Asked only after the decoded
/// pass failed to parse it (`IgnoredAny` skips values without the limit, so a tree is tried).
fn too_deep(b: &[u8]) -> bool {
    matches!(serde_json::from_slice::<serde_json::Value>(b), Err(e) if e.to_string().contains("recursion limit"))
}

fn could_hide_a_key(body: &[u8]) -> bool {
    body.windows(2).any(|w| w[0] == b'\\' && (w[1] == b'u' || w[1] == b'/'))
}

fn basic_user_label(u: &BasicUser) -> &str {
    match u {
        BasicUser::Secret(f) => f,
        BasicUser::Plain(_) => "user",
    }
}

fn send_error(e: http::SendError) -> CallError {
    use http::SendError as S;
    match e {
        S::Timeout(m) => CallError::new(Code::Timeout, m),
        S::Connect(m) => CallError::new(Code::ConnectFailed, m),
        S::Lost(m) => CallError::new(Code::ConnectionLost, m),
        S::Tls(m) => CallError::new(Code::TlsFailed, m),
        // read before any connection (and its PEM parsed before one): nothing was sent, so it
        // is the connection's own data refused, never a failure that may follow a sent
        // request
        S::CaFile(m) => CallError::new(Code::BadBaseUrl, m),
        S::CaChanged(m) => CallError::new(Code::BadBaseUrl, m),
        S::Other(m) => CallError::new(Code::ConnectionLost, m),
        S::TooLarge { status, headers } => CallError {
            code: Code::TooLarge,
            message: RESPONSE_TOO_LARGE.into(),
            status: Some(status),
            headers: returned_headers(&headers),
        },
        S::Encoding { status, headers, encoding } => CallError {
            code: Code::UnsupportedEncoding,
            message: format!("the response is encoded ({}); Ferrum does not decompress", request::printable(&encoding)),
            status: Some(status),
            headers: returned_headers(&headers),
        },
    }
}

/// Only these response headers reach the agent.
fn returned_header(name: &str) -> bool {
    matches!(
        name,
        "content-type" | "content-length" | "location" | "etag" | "last-modified" | "link" | "retry-after"
            | "x-request-id" | "request-id"
    ) || ["x-ratelimit-", "ratelimit-", "x-total-", "x-page", "x-next-", "x-per-page"].iter().any(|p| name.starts_with(p))
}

fn returned_headers(h: &[(String, String)]) -> Vec<(String, String)> {
    h.iter().filter(|(k, _)| returned_header(k)).cloned().collect()
}

/// The types whose body the agent gets as text.
fn is_text_type(t: &str) -> bool {
    let Some((top, sub)) = t.split_once('/') else { return false };
    top == "text"
        || (top == "application"
            && (sub == "json"
                || sub.ends_with("+json")
                || sub == "xml"
                || sub.ends_with("+xml")
                || sub == "x-ndjson"
                || sub == "x-www-form-urlencoded"))
}

/// `48213` -> `48 213`.
fn group_thousands(n: u64) -> String {
    let s = n.to_string();
    let mut o = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            o.push(' ');
        }
        o.push(c);
    }
    o
}
