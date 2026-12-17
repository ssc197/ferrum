//! The agent's request: method, path, query, headers and body,
//! checked and built into the exact request Ferrum will send (without the credentials).

use serde_json::{Map, Value};

use super::{url, Access, Auth, CallError, Code, ReadPolicy, Target};

/// The longest URL a request may have: scheme, host, path and the encoded query (the
/// credential a `query` auth adds comes after).
pub const MAX_URL: usize = 16 * 1024;

/// The most a request body may be.
pub const MAX_BODY: usize = 1 << 20;
/// The default and the most of `max_response_bytes`.
pub const DEFAULT_RESPONSE_BYTES: usize = 256 << 10;
pub const MAX_RESPONSE_BYTES: usize = 1 << 20;

/// What the agent asked for (the `fetch` tool's arguments).
#[derive(Clone, Debug, PartialEq)]
pub struct AgentRequest {
    pub method: String,
    pub path: String,
    pub query: Option<Map<String, Value>>,
    pub headers: Vec<(String, String)>,
    /// The local endpoint's door: a header the agent may not
    /// set is left out and named in [`Prepared::dropped`] instead of refusing the request,
    /// except [`NEVER_DROPPED`]. The MCP door leaves it false (strict).
    pub lenient_headers: bool,
    pub body: Option<Value>,
    pub body_text: Option<String>,
    pub max_response_bytes: usize,
}

impl AgentRequest {
    pub fn new(method: &str, path: &str) -> AgentRequest {
        AgentRequest {
            method: method.to_string(),
            path: path.to_string(),
            query: None,
            headers: Vec::new(),
            lenient_headers: false,
            body: None,
            body_text: None,
            max_response_bytes: DEFAULT_RESPONSE_BYTES,
        }
    }
    pub fn get(path: &str) -> AgentRequest {
        AgentRequest::new("GET", path)
    }
}

/// The exact request as it will be sent, without the credentials: what a card shows and its
/// signature covers, and what the gate decides on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    pub reference: String,
    pub method: String,
    /// The full URL (without a `query` auth parameter).
    pub url: String,
    /// Path and encoded query under the base, for the log.
    pub path_and_query: String,
    /// Every header Ferrum sends except the credentials, in order: fixed headers,
    /// `User-Agent`, `Accept-Encoding`, then the agent's.
    pub headers: Vec<(String, String)>,
    /// The names (lower case) of the agent's headers left out under
    /// [`AgentRequest::lenient_headers`], never their values: each once, at most
    /// [`MAX_DROPPED_NAMES`], then one last item "and <n> more". Empty for the MCP door.
    pub dropped: Vec<String>,
    pub body: Option<Vec<u8>>,
    pub access: Access,
    pub reads: ReadPolicy,
    pub protected: bool,
    pub max_response_bytes: usize,
}

impl Prepared {
    /// The path under the key's base, without the query, as it will be sent: what the key's
    /// path rules are matched against. (A path holds no `?`, so everything before the first
    /// one of `path_and_query` is the path.)
    pub fn path(&self) -> &str {
        self.path_and_query.split('?').next().unwrap_or("")
    }
}

/// 2: read or write. `GET` / `HEAD` read; a `POST` whose path matches a `read_posts` pattern
/// (`*` = one segment) reads; everything else writes.
pub fn classify(method: &str, path: &str, read_posts: &[String]) -> Access {
    match method {
        "GET" | "HEAD" => Access::Read,
        "POST" if read_posts.iter().any(|p| path_matches(p, path)) => Access::Read,
        _ => Access::Write,
    }
}

/// A `read_posts` pattern: segments compared exactly, `*` matches one non-empty segment.
fn path_matches(pattern: &str, path: &str) -> bool {
    super::path_rules::read_post_matches(pattern, path)
}

/// Headers the agent may set, besides the template's `agent_headers`.
const AGENT_HEADERS: &[&str] = &["accept", "content-type", "idempotency-key", "if-match", "if-none-match", "prefer"];

/// Headers that are refused, not left out, in lenient mode too (unless the connection lists
/// them in `agent_headers`): leaving one out changes what the request does (a method override
/// would make `Engine::access_of`, which reads the request as given, and the prepared request
/// disagree; a dropped `Content-Range` or `If-Unmodified-Since` turns a partial or guarded
/// write into a whole or unguarded one).
pub const NEVER_DROPPED: [&str; 7] = ["x-http-method-override", "x-http-method", "x-method-override", "content-encoding", "content-range", "if-unmodified-since", "if-range"];

/// The most header names [`Prepared::dropped`] lists; the rest are counted.
pub const MAX_DROPPED_NAMES: usize = 16;

/// Never from the agent, whatever the template says.
fn forbidden_header(lower: &str) -> bool {
    matches!(
        lower,
        "authorization" | "host" | "cookie" | "content-length" | "transfer-encoding" | "connection" | "forwarded"
            | "user-agent" | "accept-encoding" | "te" | "upgrade" | "expect" | "trailer" | "keep-alive"
    ) || lower.starts_with("proxy-")
        || lower.starts_with("x-forwarded-")
}

fn valid_header_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 64 && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn bad_header(msg: String) -> CallError {
    CallError::new(Code::BadHeader, msg)
}

/// Check and build the agent's request against the target.
pub fn prepare(target: &Target, req: &AgentRequest, version: &str) -> Result<Prepared, CallError> {
    if !target.methods.iter().any(|m| m == &req.method) {
        return Err(CallError::new(
            Code::NotAllowed,
            format!("the method {} is not allowed for {}", printable(&req.method), target.reference),
        ));
    }
    let base = url::parse_base(&target.base_url, target.allow_http)
        .map_err(|e| CallError::new(Code::BadBaseUrl, format!("the connection's base URL is not valid: {}", e.reason())))?;
    if !(1024..=MAX_RESPONSE_BYTES).contains(&req.max_response_bytes) {
        return Err(CallError::new(Code::BadRequest, "max_response_bytes must be 1024 to 1048576"));
    }
    let reserved = match &target.auth {
        Auth::Query { param, .. } => Some(param.as_str()),
        _ => None,
    };
    let query = match &req.query {
        Some(q) => url::encode_query(q, reserved).map_err(url_error)?,
        None => String::new(),
    };
    let full = url::build(&base, &req.path, &query, target.allow_encoded_slash).map_err(url_error)?;
    // The URL as sent has a stated maximum: a query of many long values
    // would otherwise make a card and a request line of megabytes.
    if full.len() > MAX_URL {
        return Err(CallError::new(Code::TooLarge, "the URL is over 16 KiB"));
    }

    // Headers: the agent's, checked. Strict (the MCP door): anything the agent may not set is
    // refused. Lenient (the local endpoint): it is left out and named in
    // `dropped`, except NEVER_DROPPED (refused unless listed); the limit of 8 and "set twice"
    // count the kept headers. The secret check reads the request as given, dropped ones too.
    if !req.lenient_headers && req.headers.len() > 8 {
        return Err(bad_header("at most 8 headers".into()));
    }
    let mut own: Vec<String> = Vec::new();
    if let Auth::Header { header, .. } = &target.auth {
        own.push(header.to_ascii_lowercase());
    }
    own.extend(target.extra_secret_headers.iter().map(|(h, _)| h.to_ascii_lowercase()));
    own.extend(target.fixed_headers.iter().map(|(h, _)| h.to_ascii_lowercase()));
    let mut agent_headers: Vec<(String, String)> = Vec::new();
    let mut dropped: Vec<String> = Vec::new();
    for (name, value) in &req.headers {
        if !valid_header_name(name) {
            return Err(bad_header(format!("{} is not a header name", printable(name))));
        }
        let lower = name.to_ascii_lowercase();
        let listed = target.agent_headers.iter().any(|h| h.eq_ignore_ascii_case(name));
        if req.lenient_headers {
            if let Some(n) = NEVER_DROPPED.iter().find(|n| **n == lower)
                && !listed
            {
                return Err(bad_header(format!("the header {n} changes what the request does and is not on the connection's allow-list")));
            }
            if forbidden_header(&lower) || own.contains(&lower) || !(AGENT_HEADERS.contains(&lower.as_str()) || listed) {
                if !dropped.contains(&lower) {
                    dropped.push(lower);
                }
                continue;
            }
        }
        if forbidden_header(&lower) || own.contains(&lower) {
            return Err(bad_header(format!("the header {name} is set by Ferrum, not by the agent")));
        }
        if !AGENT_HEADERS.contains(&lower.as_str()) && !listed {
            return Err(bad_header(format!("the header {name} is not on the connection's allow-list")));
        }
        if agent_headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name)) {
            return Err(bad_header(format!("the header {name} is set twice")));
        }
        if value.len() > 1024 || value.bytes().any(|b| !(0x20..=0x7e).contains(&b)) {
            return Err(bad_header(format!("the value of {name} must be at most 1024 bytes of visible ASCII")));
        }
        agent_headers.push((name.clone(), value.clone()));
    }
    if agent_headers.len() > 8 {
        return Err(bad_header("at most 8 headers".into()));
    }
    if dropped.len() > MAX_DROPPED_NAMES {
        let more = dropped.len() - MAX_DROPPED_NAMES;
        dropped.truncate(MAX_DROPPED_NAMES);
        dropped.push(format!("and {more} more"));
    }
    let has_type = agent_headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type"));

    // The body.
    let body = match (&req.body, &req.body_text) {
        (Some(_), Some(_)) => return Err(CallError::new(Code::BadRequest, "give body or body_text, not both")),
        (None, None) => None,
        (Some(v), None) => {
            let b = serde_json::to_vec(v).map_err(|e| CallError::new(Code::BadRequest, format!("the body is not JSON: {e}")))?;
            if !has_type {
                agent_headers.push(("Content-Type".into(), "application/json".into()));
            }
            Some(b)
        }
        (None, Some(t)) => {
            if !has_type {
                return Err(CallError::new(Code::BadRequest, "body_text needs a Content-Type header"));
            }
            Some(t.as_bytes().to_vec())
        }
    };
    if body.is_some() && (req.method == "GET" || req.method == "HEAD") {
        return Err(CallError::new(Code::BadRequest, format!("a {} request has no body", req.method)));
    }
    if body.as_ref().is_some_and(|b| b.len() > MAX_BODY) {
        return Err(CallError::new(Code::TooLarge, "the request body is over 1 MiB"));
    }

    let mut headers: Vec<(String, String)> = target.fixed_headers.clone();
    headers.push(("User-Agent".into(), format!("Ferrum/{version}")));
    headers.push(("Accept-Encoding".into(), "identity".into()));
    headers.extend(agent_headers);
    let path_and_query = if query.is_empty() { req.path.clone() } else { format!("{}?{}", req.path, query) };
    Ok(Prepared {
        reference: target.reference.clone(),
        method: req.method.clone(),
        url: full,
        path_and_query,
        headers,
        dropped,
        body,
        access: classify(&req.method, &req.path, &target.read_posts),
        reads: target.reads,
        protected: target.protected,
        max_response_bytes: req.max_response_bytes,
    })
}

fn url_error(e: url::UrlError) -> CallError {
    match e {
        url::UrlError::BadPath(r) => CallError::new(Code::BadPath, r),
        url::UrlError::BadRequest(r) => CallError::new(Code::BadRequest, r),
        url::UrlError::BadBase(r) => CallError::new(Code::BadBaseUrl, r),
    }
}

/// Text from the agent for a message: printable ASCII, at most 64 characters.
pub fn printable(s: &str) -> String {
    let mut o: String = s.chars().take(64).map(|c| if (' '..='~').contains(&c) { c } else { '?' }).collect();
    if s.chars().count() > 64 {
        o.push('…');
    }
    o
}
