//! Between an HTTP request of the local endpoint and the hub's tool call.
//!
//! Pure and total: no thread, no socket, no clock, no log, no panic for any input (the app is
//! built with `panic = "abort"`, and every input here comes from a local program or from the
//! service's answer to it). No rule about methods, paths, folders, keys or cards lives here:
//! [`to_call`] produces the hub's [`ToolCall`] and the service decides; [`of_rpc`] turns the
//! tool's JSON-RPC answer back into an HTTP response.
//!
//! * The path is the request's `rest`, byte for byte: the engine applies the path rule (`url::check_path`).
//! * The query is split and percent-decoded once ([`parse_query`]); the engine encodes it again.
//! * Every header is passed on as received, duplicates and order kept, the nine the endpoint
//!   consumes included, so the service's secret check reads all of them ("over every
//!   header as sent"); the engine never sends one of the nine. `lenient_headers` is set here
//!   only.
//! * Nothing of the request is put in a refusal, and a refusal from the service says only its
//!   code's fixed sentence (or one of the service's fixed public sentences): a service message
//!   can quote the agent's text (a header or parameter name, a connection name).
//! * The proposal's route (`/_propose`) is the one place a request rule
//!   lives here ([`to_call`]): every refusal of it is a refused proposal, never a response.
//! * Of the service's answer only a fixed list of headers is passed (without
//!   `content-length`); never a service header named `Ferrum-*`, so `Ferrum-Vault: refused` and
//!   `Ferrum-Dropped` are always Ferrum's own.

// The whole `endpoint` module gets this at its root; said here too so this
// file is checked on its own branch.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::arithmetic_side_effects)]

use serde_json::{Map, Value};

use super::http::{Method, Response};
// the start of the engine's `too_large` for a response it read (the service adds the status)
use crate::engine::RESPONSE_TOO_LARGE;
use crate::engine::request::{AgentRequest, MAX_RESPONSE_BYTES};
use crate::hub::{DescribeArgs, FetchArgs, ListArgs, ToolCall};
use crate::propose::{self, Refused};

/// The answer to a tool message of any shape Ferrum does not know: `502` `connection_lost`.
const UNREADABLE: &str = "Ferrum could not read its own answer; nothing can be said about the request";

/// A query part that is a bare name.
const WRITE_NAME_VALUE: &str = "write name=value";
const BAD_ESCAPE: &str = "the query has a % not followed by two hex digits, or is not UTF-8 once decoded; nothing was sent";
const TOO_MANY_NAMES: &str = "the query has more than 64 names; nothing was sent";
const INDEX_GET_ONLY: &str = "the address alone and /<name> alone take GET only; nothing was sent";
const INDEX_NO_QUERY: &str = "the address alone and /<name> alone take no query and no body; nothing was sent";
const NO_NAME: &str = "write the connection's name before the path: /<name>/<path>; nothing was sent";

/// The most names a query may have.
const MAX_QUERY_NAMES: usize = 64;
/// The listing an index address asks for: the hub's own default page.
const LIST_LIMIT: usize = 50;

/// Headers the endpoint consumes. They go to the service
/// for its secret check like every other header (the engine never sends them: `Host`,
/// `Content-Length`, `Connection`, `User-Agent`, `Accept-Encoding` are its own), and are never
/// listed in `Ferrum-Dropped`: every `curl` sends `Host` and `User-Agent`.
const CONSUMED: [&str; 9] = ["host", "content-length", "connection", "expect", "user-agent", "accept-encoding", "te", "upgrade", "keep-alive"];

/// The longest header value built here; a longer one is left out.
const MAX_VALUE: usize = 2048;
/// The most names `Ferrum-Dropped` lists (the service's 16 and its "and <n> more").
const MAX_DROPPED: usize = 17;

/// The service's response headers that reach the agent (the fixed list, masked by the engine),
/// by name as written: `content-type` goes to [`Response::content_type`]; `content-length`
/// is never one (the writer writes the one length, of the body sent). A name the
/// engine passes under a prefix (`x-ratelimit-`, `ratelimit-`, `x-total-`, `x-page`, `x-next-`,
/// `x-per-page`) reaches the agent only when it is one of these.
const PASSED: [&str; 24] = [
    "Location",
    "ETag",
    "Last-Modified",
    "Link",
    "Retry-After",
    "X-Request-Id",
    "Request-Id",
    "X-RateLimit-Limit",
    "X-RateLimit-Remaining",
    "X-RateLimit-Reset",
    "X-RateLimit-Used",
    "X-RateLimit-Resource",
    "RateLimit-Limit",
    "RateLimit-Remaining",
    "RateLimit-Reset",
    "RateLimit-Policy",
    "X-Total-Count",
    "X-Total-Pages",
    "X-Total",
    "X-Page",
    "X-Page-Count",
    "X-Per-Page",
    "X-Next-Page",
    "X-Next-Cursor",
];

// ---------------------------------------------------------------- the request

/// The request as the hub's tool call: no name → `list_connections`; a name and no
/// rest → `describe_connection`; both `GET` only, without a query or a body. A rest →
/// `fetch` of the connection `name` (resolved by the service, never here), `path` the rest
/// untouched, the query decoded once, every header as received, the body as
/// `body_text`, lenient headers. The name [`propose::SEGMENT`] is the proposal's route
/// ([`to_proposal`]): always a `propose_connection` call, never `Err`. The JSON-RPC id is not
/// made here: the caller binds the call to an id of its own.
pub fn to_call(method: Method, name: Option<&str>, rest: Option<&str>, raw_query: Option<&str>, headers: &[(String, String)], body: Option<String>) -> Result<ToolCall, Response> {
    to_call_flagged(method, name, rest, raw_query, headers, body, false)
}

/// [`to_call`] with the listener's mark of the request (`listener::Request::key_in_header`,
/// from [`key_in_credential_header`]): a proposal refused for its headers
/// is then [`Refused::HeaderKey`] (the same answer, and the user's key notice). The app's call.
pub fn to_call_flagged(
    method: Method,
    name: Option<&str>,
    rest: Option<&str>,
    raw_query: Option<&str>,
    headers: &[(String, String)],
    body: Option<String>,
    key_in_header: bool,
) -> Result<ToolCall, Response> {
    // before the index addresses: else the segment would be described as a connection's name
    if name == Some(propose::SEGMENT) {
        return Ok(ToolCall::Propose(to_proposal(method, rest, raw_query, headers, body.as_deref(), key_in_header).map(Box::new)));
    }
    let Some(rest) = rest else {
        if method != Method::Get {
            return Err(refusal("not_allowed", INDEX_GET_ONLY));
        }
        if raw_query.is_some() || body.is_some() {
            return Err(refusal("bad_request", INDEX_NO_QUERY));
        }
        // every header goes with the call, only for the service's secret check: an index call sends nothing anywhere, yet a stored key in its headers spends the
        // turn as in a `fetch`
        return Ok(match name {
            None => ToolCall::List(ListArgs { limit: LIST_LIMIT, single_only: true, headers: headers.to_vec(), ..ListArgs::default() }),
            Some(n) => ToolCall::Describe(DescribeArgs { template: n.to_string(), search: None, headers: headers.to_vec(), single_only: true, operation: None, cursor: None }),
        });
    };
    let Some(name) = name else {
        return Err(refusal("bad_request", NO_NAME));
    };
    let query = match raw_query {
        Some(raw) => Some(parse_query(raw)?).filter(|q| !q.is_empty()),
        None => None,
    };
    let headers: Vec<(String, String)> = headers.to_vec();
    Ok(ToolCall::Fetch(Box::new(FetchArgs {
        connection: name.to_string(),
        request: AgentRequest {
            method: method.as_str().to_string(),
            path: rest.to_string(),
            query,
            headers,
            lenient_headers: true,
            body: None,
            body_text: body,
            max_response_bytes: MAX_RESPONSE_BYTES,
        },
        reason: None,
    })))
}

/// The call for a request of a Vault terminal that is refused before the service sees it: a
/// `fetch` of no connection (the empty name is none's), so it can send nothing. The service
/// answers `secret_in_request` when any part of the request holds a stored key, as for every
/// `fetch` of a terminal, and then ends the terminal's address; its other answer is not used.
pub fn to_check(target: String, headers: Vec<(String, String)>, body: Option<String>) -> ToolCall {
    let request = AgentRequest { headers, body_text: body, lenient_headers: true, ..AgentRequest::new("GET", &target) };
    ToolCall::Fetch(Box::new(FetchArgs { connection: String::new(), request, reason: None }))
}

/// The headers the proposal's route takes besides the [`CONSUMED`] ones.
const PROPOSE_HEADERS: [&str; 2] = ["content-type", "accept"];

/// `POST /k/<token>/_propose`: one JSON object by `POST`, no query, no
/// header but the consumed ones, `Content-Type: application/json` (parameters allowed) and
/// `Accept`, at most [`propose::MAX_ARGS_BYTES`] as received; then [`propose::check`]. Each
/// refusal of the request itself is a refused proposal, never a response, so the
/// app counts it and makes no `fetch` record of it. This route drops nothing silently.
fn to_proposal(method: Method, rest: Option<&str>, raw_query: Option<&str>, headers: &[(String, String)], body: Option<&str>, key_in_header: bool) -> Result<propose::Checked, Refused> {
    if method != Method::Post {
        return Err(Refused::Method);
    }
    // the reader never gives the segment a rest; a caller that does is refused (fail closed)
    if rest.is_some() {
        return Err(Refused::Unreadable);
    }
    if raw_query.is_some() {
        return Err(Refused::Query);
    }
    // the headers refusal; with a key in a credential-named header, the same answer and the
    // user's key notice
    let headers_refused = if key_in_header { Refused::HeaderKey } else { Refused::Headers };
    let mut json = 0usize;
    for (n, v) in headers {
        let n = n.to_ascii_lowercase();
        // the two headers the route takes are judged whole, parameters included: a key's shape
        // there refuses the proposal as a key in a member does (the user's chat gets the
        // key notice), never dropped unseen
        if PROPOSE_HEADERS.contains(&n.as_str()) && propose::key_shaped(v, true) {
            return Err(Refused::HoldsKey);
        }
        if CONSUMED.contains(&n.as_str()) || n == "accept" {
            continue;
        }
        if !PROPOSE_HEADERS.contains(&n.as_str()) {
            return Err(headers_refused);
        }
        let media = v.split(';').next().unwrap_or("").trim();
        if !media.eq_ignore_ascii_case("application/json") {
            return Err(headers_refused);
        }
        json = json.saturating_add(1);
    }
    if json != 1 {
        return Err(headers_refused);
    }
    let Some(body) = body else {
        return Err(Refused::Body);
    };
    if body.len() > propose::MAX_ARGS_BYTES {
        return Err(Refused::TooLarge);
    }
    match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(args)) => propose::check(&args),
        _ => Err(Refused::Body),
    }
}

/// Whether a header of a proposal request named like a credential (`Authorization`,
/// `Proxy-Authorization`, `Cookie`, or a name holding a part of
/// [`crate::curl::CREDENTIAL_NAME_PARTS`]) holds a key's shape. Guard 1:
/// only such a name (a `traceparent` has a key's shape too), never a consumed header or one of
/// the two the route takes (judged in [`to_proposal`]). Guard 2: a piece equal to `own_token`,
/// the request's own address token, is no key (a model may send it as a bearer). Called by the
/// listener, the one place that holds the token; the value is read here and kept nowhere.
pub fn key_in_credential_header(headers: &[(String, String)], own_token: &str) -> bool {
    headers.iter().any(|(n, v)| {
        let n = n.to_ascii_lowercase();
        let credential = matches!(n.as_str(), "authorization" | "proxy-authorization" | "cookie") || crate::curl::CREDENTIAL_NAME_PARTS.iter().any(|p| n.contains(p));
        credential && !CONSUMED.contains(&n.as_str()) && !PROPOSE_HEADERS.contains(&n.as_str()) && propose::key_shaped_but(v, true, Some(own_token))
    })
}

/// The raw query (after `?`) as the `fetch` tool's `query`: split on `&`; an empty
/// part skipped; each other part `name=value` split at its first `=` (a bare name, or an empty
/// one: "write name=value"); name and value percent-decoded once, `+` a space, `%XX` (two hex
/// digits, either case) one byte, nothing else changed; the bytes must be UTF-8 (`%00`
/// decodes to NUL like any other byte: the engine encodes the query again); a repeated
/// name becomes an array in order; at most 64 names.
pub fn parse_query(raw: &str) -> Result<Map<String, Value>, Response> {
    let mut out: Map<String, Value> = Map::new();
    for part in raw.split('&') {
        if part.is_empty() {
            continue;
        }
        let Some((n, v)) = part.split_once('=') else {
            return Err(refusal("bad_request", WRITE_NAME_VALUE));
        };
        if n.is_empty() {
            return Err(refusal("bad_request", WRITE_NAME_VALUE));
        }
        let (Some(n), Some(v)) = (decode(n), decode(v)) else {
            return Err(refusal("bad_request", BAD_ESCAPE));
        };
        match out.get_mut(&n) {
            Some(Value::Array(items)) => items.push(Value::String(v)),
            Some(first) => {
                let was = first.take();
                *first = Value::Array(vec![was, Value::String(v)]);
            }
            None => {
                if out.len() >= MAX_QUERY_NAMES {
                    return Err(refusal("bad_request", TOO_MANY_NAMES));
                }
                out.insert(n, Value::String(v));
            }
        }
    }
    Ok(out)
}

/// One percent-decoding (`+` a space); None for a bad escape or bytes that are not UTF-8.
fn decode(s: &str) -> Option<String> {
    let mut out: Vec<u8> = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        match b {
            b'+' => out.push(b' '),
            b'%' => {
                let pair = [bytes.next()?, bytes.next()?];
                // two hex digits only: `from_str_radix` alone would take a sign
                if !pair.iter().all(u8::is_ascii_hexdigit) {
                    return None;
                }
                out.push(u8::from_str_radix(std::str::from_utf8(&pair).ok()?, 16).ok()?);
            }
            b => out.push(b),
        }
    }
    String::from_utf8(out).ok()
}

// ---------------------------------------------------------------- the answer

/// The status of a refusal with `code` (see the table below); a code not in it: `502`, never a
/// success. `too_large` is the request's (`413`); [`of_rpc`] answers the response's `502`.
pub fn status_of(code: &str) -> u16 {
    known_status(code).unwrap_or(502)
}

fn known_status(code: &str) -> Option<u16> {
    STATUS.iter().find(|(c, _)| *c == code).map(|(_, s)| *s)
}

/// The status of each tool code, one row per code ([`crate::hub_tools::ToolCode`]).
const STATUS: [(&str, u16); 22] = [
    ("denied", 403),
    ("off_in_this_folder", 403),
    ("read_only_mode", 403),
    ("secret_in_request", 403),
    ("no_keys", 403),
    ("unknown_connection", 404),
    ("not_allowed", 405),
    ("bad_path", 400),
    ("bad_header", 400),
    ("bad_request", 400),
    ("unsupported_encoding", 400),
    ("too_large", 413),
    ("rate_limited", 429),
    ("vault_locked", 423),
    ("connect_failed", 502),
    ("tls_failed", 502),
    ("connection_lost", 502),
    ("timeout", 504),
    ("cancelled", 499),
    // the plan tools' codes, not in the table above: no plan is made through this door
    ("plan_too_large", 413),
    ("unknown_plan", 404),
    ("plan_changed", 409),
];

/// What the local address answers for a path one of the key's path rules blocks: the same for
/// every blocked path, with no name in it.
pub const PATH_BLOCKED: &str = "that path is not allowed for this connection; nothing was sent";

/// The one sentence a refusal with `code` says. A service message can quote the agent's own
/// text (a header, parameter or connection name), so it is never passed on as it is, except
/// the fixed sentences of [`PASSED_SENTENCES`].
fn sentence(code: &str, message: &str) -> &'static str {
    if let Some(s) = PASSED_SENTENCES.iter().find(|s| **s == message) {
        return s;
    }
    // every refusal of a proposal: `Refused::ALL` is built from the enum's own list, so none can
    // be missing here
    if let Some(r) = Refused::ALL.iter().find(|r| r.sentence() == message) {
        return r.sentence();
    }
    match code {
        "denied" => "Ferrum refused this request; nothing was sent",
        "off_in_this_folder" => "that connection is not turned on for this folder; nothing was sent",
        "read_only_mode" => "the chat is in a mode that changes nothing; nothing was sent",
        "secret_in_request" => crate::engine::SECRET_IN_REQUEST,
        "no_keys" => "that connection has no stored key; the user can add one in Ferrum's Vault view; nothing was sent",
        "unknown_connection" if one_environment(message) => "that connection has more than one environment; the local address reaches connections that have one",
        "unknown_connection" => "no connection of that name is turned on for this folder; GET the address alone for the names",
        "not_allowed" if crate::service::is_path_blocked(message) => PATH_BLOCKED,
        "not_allowed" => "that method is not allowed for this connection; nothing was sent",
        "bad_path" => "the path is not allowed (no .., no //, no encoded slash, dot or backslash, no control character); nothing was sent",
        "bad_header" => "a header cannot be sent as it is: it changes what the request does, is sent twice, is over 1024 bytes or not visible ASCII, or more than 8 would be kept; nothing was sent",
        "bad_request" => "the request is not valid for this connection (a body needs a Content-Type; GET and HEAD have none); nothing was sent",
        "unsupported_encoding" => "the service's response is encoded (compressed) and Ferrum does not decompress it",
        "too_large" if message.starts_with(RESPONSE_TOO_LARGE) => "the service's response is over 8 MiB; it is not passed on",
        "too_large" => "the request is too large: the URL is over 16 KiB or the body over 1 MiB; nothing was sent",
        "rate_limited" => "too many requests at once or waiting; wait, then try again",
        "vault_locked" => "the vault is locked; the user can unlock it in Ferrum's Vault view",
        "timeout" => "the service did not answer in time",
        "connect_failed" => "Ferrum could not connect to the service",
        "tls_failed" => "the TLS connection to the service failed",
        "connection_lost" => "Ferrum could not confirm whether the request was sent or answered; it may have been applied, so check before sending it again",
        "cancelled" => "the call was cancelled",
        "plan_too_large" | "unknown_plan" | "plan_changed" => "plans are not made through the local address",
        _ => UNREADABLE,
    }
}

/// The service's and the app's door's fixed sentences, passed as they are (each an exact
/// `&'static` constant; none holds anything of a request).
const PASSED_SENTENCES: [&str; 32] = [
    // (a request that needs a card
    // waits on it, and its card's answers pass as they are)
    crate::hub::CARD_SENTENCES[0],
    crate::hub::CARD_SENTENCES[1],
    crate::hub::CARD_SENTENCES[2],
    crate::hub::CARD_SENTENCES[3],
    crate::hub::CARD_SENTENCES[4],
    crate::hub::CARD_SENTENCES[5],
    crate::hub::CARD_SENTENCES[6],
    crate::hub::CARD_SENTENCES[7],
    crate::hub::CARD_SENTENCES[8],
    crate::engine::SECRET_IN_REQUEST,
    crate::service::TURN_SPENT,
    crate::service::AGENT_MODE_OFF,
    crate::service::NOT_WAITING,
    crate::hub::DOOR_SENTENCES[0],
    crate::hub::DOOR_SENTENCES[1],
    crate::hub::DOOR_SENTENCES[2],
    crate::hub::DOOR_SENTENCES[3],
    crate::hub::DOOR_SENTENCES[4],
    crate::hub::DOOR_SENTENCES[5],
    crate::hub::DOOR_SENTENCES[6],
    crate::hub::DOOR_SENTENCES[7],
    crate::hub::DOOR_SENTENCES[8],
    crate::hub::DOOR_SENTENCES[9],
    crate::hub::TERMINAL_SENTENCES[0],
    crate::hub::TERMINAL_SENTENCES[1],
    crate::hub::TERMINAL_SENTENCES[2],
    crate::hub::TERMINAL_SENTENCES[3],
    crate::hub::TERMINAL_SENTENCES[4],
    crate::hub::TERMINAL_SENTENCES[5],
    crate::hub::TERMINAL_SENTENCES[6],
    crate::hub::TERMINAL_SENTENCES[7],
    crate::hub::TERMINAL_SENTENCES[8],
];

/// `service::ONE_ENVIRONMENT_ONLY` (`{name}` first), whatever the name.
fn one_environment(message: &str) -> bool {
    crate::service::ONE_ENVIRONMENT_ONLY.strip_prefix("{name}").is_some_and(|tail| message.ends_with(tail))
}

/// `{"ferrum_error":{"code","message"}}` with `Ferrum-Vault: refused`, at the code's status.
fn refusal(code: &'static str, message: &'static str) -> Response {
    refusal_at(status_of(code), code, message)
}

fn refusal_at(status: u16, code: &'static str, message: &'static str) -> Response {
    let body = serde_json::json!({"ferrum_error": {"code": code, "message": message}});
    Response {
        status,
        content_type: Some("application/json".to_string()),
        extra: vec![("Ferrum-Vault", "refused".to_string())],
        body: serde_json::to_vec(&body).unwrap_or_default(),
    }
}

fn unreadable() -> Response {
    refusal("connection_lost", UNREADABLE)
}

/// The tool's JSON-RPC answer (`hub::tool_result` / `hub::tool_error`) as the HTTP response
/// A `fetch` result: the service's status, its `Content-Type`, the listed
/// headers ([`PASSED`]), the masked body (none for `head_only`, `204`, `304` or a binary
/// body), `Ferrum-Vault: response`, `Ferrum-Masked`, `Ferrum-Truncated` when cut,
/// `Ferrum-Dropped` (the names the service left out), `Ferrum-Note` for a binary body. A
/// list or describe result: `200` and the tool's JSON. An error: [`status_of`] its code, the
/// code's fixed sentence, `Ferrum-Vault: refused`. Any other shape: `502` `connection_lost`
/// with a fixed body, never part of the answer.
pub fn of_rpc(message: &Value, head_only: bool) -> Response {
    read_answer(message, head_only).unwrap_or_else(unreadable)
}

fn read_answer(message: &Value, head_only: bool) -> Option<Response> {
    if message.get("jsonrpc")?.as_str()? != "2.0" {
        return None;
    }
    let result = message.get("result")?.as_object()?;
    let is_error = match result.get("isError") {
        None => false,
        Some(v) => v.as_bool()?,
    };
    let [item] = result.get("content")?.as_array()?.as_slice() else {
        return None;
    };
    if item.get("type")?.as_str()? != "text" {
        return None;
    }
    let text = item.get("text")?.as_str()?;
    let body: Value = serde_json::from_str(text).ok()?;
    let body = body.as_object()?;
    if is_error {
        return error_answer(body);
    }
    if body.contains_key("request_id") {
        return fetch_answer(body, head_only);
    }
    Some(Response { status: 200, content_type: Some("application/json".to_string()), extra: Vec::new(), body: text.as_bytes().to_vec() })
}

fn error_answer(body: &Map<String, Value>) -> Option<Response> {
    let e = body.get("error")?.as_object()?;
    let code = e.get("code")?.as_str()?;
    let message = e.get("message")?.as_str()?;
    // only a code of the table, as its own static string: nothing of the answer is copied
    let &(code, status) = STATUS.iter().find(|(c, _)| *c == code)?;
    let said = sentence(code, message);
    let status = if code == "too_large" && message.starts_with(RESPONSE_TOO_LARGE) { 502 } else { status };
    Some(refusal_at(status, code, said))
}

fn fetch_answer(r: &Map<String, Value>, head_only: bool) -> Option<Response> {
    let status = u16::try_from(r.get("status")?.as_u64()?).ok().filter(|s| (200..=599).contains(s))?;
    let headers = r.get("headers")?.as_object()?;
    let text = match r.get("body")? {
        Value::String(s) => Some(s.as_str()),
        Value::Null => None,
        _ => return None,
    };
    let masked = r.get("masked")?.as_u64()?;
    let truncated = match r.get("truncated") {
        None => false,
        Some(t) => t.as_bool()?,
    };
    let full = if truncated { Some(r.get("bytes")?.as_u64()?) } else { None };
    let dropped = match r.get("dropped") {
        None => Vec::new(),
        Some(d) => dropped_names(d.as_array()?),
    };
    let binary = match r.get("binary") {
        None => None,
        Some(b) => Some(b.as_str()?),
    };

    let mut content_type = None;
    let mut extra: Vec<(&'static str, String)> = Vec::new();
    for (name, value) in headers {
        let Some(v) = value.as_str().filter(|v| safe_value(v)) else { continue };
        if name.eq_ignore_ascii_case("content-type") {
            content_type = Some(v.to_string());
        } else if let Some(n) = PASSED.iter().find(|p| p.eq_ignore_ascii_case(name)) {
            extra.push((n, v.to_string()));
        }
    }
    extra.push(("Ferrum-Vault", "response".to_string()));
    extra.push(("Ferrum-Masked", masked.to_string()));
    if let Some(full) = full {
        extra.push(("Ferrum-Truncated", full.to_string()));
    }
    if !dropped.is_empty() {
        extra.push(("Ferrum-Dropped", dropped.join(", ")));
    }
    if text.is_none()
        && let Some(note) = binary
    {
        let note = if safe_value(note) { note } else { "binary response not shown" };
        extra.push(("Ferrum-Note", note.to_string()));
    }
    let empty = head_only || status == 204 || status == 304;
    let body = match text {
        Some(t) if !empty => t.as_bytes().to_vec(),
        _ => Vec::new(),
    };
    Some(Response { status, content_type, extra, body })
}

/// A value the writer writes as it is: visible ASCII and space, at most [`MAX_VALUE`] bytes.
fn safe_value(v: &str) -> bool {
    v.len() <= MAX_VALUE && v.bytes().all(|b| (0x20..0x7f).contains(&b))
}

/// The service's `dropped`: header names as the reader allows them (`[a-z0-9-]`, at most 64),
/// except the [`CONSUMED`] ones, and its last item "and <n> more"; anything else is left out;
/// at most [`MAX_DROPPED`].
fn dropped_names(items: &[Value]) -> Vec<&str> {
    items
        .iter()
        .filter_map(Value::as_str)
        .filter(|n| !CONSUMED.contains(n))
        .filter(|n| header_name(n) || n.strip_prefix("and ").and_then(|m| m.strip_suffix(" more")).is_some_and(|d| !d.is_empty() && d.len() <= 20 && d.bytes().all(|b| b.is_ascii_digit())))
        .take(MAX_DROPPED)
        .collect()
}

/// The most header names a card's "Not sent:" fact shows; the rest are counted (the names are the agent's, so a hostile list cannot fill Ferrum's fact line).
pub const CARD_NOT_SENT_NAMES: usize = 8;

/// The names a card says were not sent ("Not sent: …"): the service's
/// `dropped` filtered as `Ferrum-Dropped` is (never a consumed header such as `Host` or
/// `User-Agent`, which every `curl` sends; only header names of the reader's shape,
/// `[a-z0-9-]{1,64}`), at most [`CARD_NOT_SENT_NAMES`] of them, then one "and <n> more" that
/// counts the rest with the service's own "and <n> more".
pub fn not_sent(names: &[String]) -> Vec<String> {
    let mut shown: Vec<String> = Vec::new();
    let mut more: u64 = 0;
    for n in names.iter().map(String::as_str).filter(|n| !CONSUMED.contains(n)) {
        if header_name(n) {
            if shown.len() < CARD_NOT_SENT_NAMES {
                shown.push(n.to_string());
            } else {
                more = more.saturating_add(1);
            }
        } else if let Some(d) = n.strip_prefix("and ").and_then(|m| m.strip_suffix(" more")).filter(|d| !d.is_empty() && d.len() <= 20 && d.bytes().all(|b| b.is_ascii_digit())).and_then(|d| d.parse::<u64>().ok()) {
            more = more.saturating_add(d);
        }
    }
    if more > 0 {
        shown.push(format!("and {more} more"));
    }
    shown
}

fn header_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 64 && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
