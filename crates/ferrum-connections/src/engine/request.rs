//! The agent's request: method, path, query, headers and body,
//! checked and built into the exact request Ferrum will send (without the credentials).

use serde_json::{Map, Value};

use super::{Access, CallError, ReadPolicy, Target};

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
    pub body: Option<Vec<u8>>,
    pub access: Access,
    pub reads: ReadPolicy,
    pub protected: bool,
    pub max_response_bytes: usize,
}

/// 2: read or write. `GET` / `HEAD` read; a `POST` whose path matches a `read_posts` pattern
/// (`*` = one segment) reads; everything else writes.
pub fn classify(method: &str, path: &str, read_posts: &[String]) -> Access {
    let _ = (method, path, read_posts);
    todo!()
}

/// Check and build the agent's request against the target.
pub fn prepare(target: &Target, req: &AgentRequest, version: &str) -> Result<Prepared, CallError> {
    let _ = (target, req, version);
    todo!()
}
