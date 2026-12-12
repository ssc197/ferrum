//! The base URL rule and the agent's path and query.
//!
//! The final URL is built by **concatenation**, never by URL resolution:
//! `<scheme>://<host>[:port]<prefix><path>[?<query>]`, after the path passed a byte
//! allow-list, and the result is parsed back with the `url` crate and must give the same
//! scheme, host and port and a path under the prefix.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

/// Why a URL, a path or a query was refused. `BadBase` is a template or instance error (the
/// user's data); `BadPath` and `BadRequest` are the agent's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UrlError {
    BadBase(String),
    BadPath(String),
    BadRequest(String),
}

impl UrlError {
    pub fn reason(&self) -> &str {
        match self {
            UrlError::BadBase(r) | UrlError::BadPath(r) | UrlError::BadRequest(r) => r,
        }
    }
}

/// A checked base URL: scheme, host (IDNA ASCII, lower case, IPv6 in brackets), port (None
/// for the scheme's default) and the path prefix (empty, or `/a/b` without a trailing `/`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Base {
    https: bool,
    host: String,
    port: Option<u16>,
    prefix: String,
}

impl Base {
    pub fn is_https(&self) -> bool {
        self.https
    }
    pub fn scheme(&self) -> &'static str {
        if self.https { "https" } else { "http" }
    }
    pub fn host(&self) -> &str {
        &self.host
    }
    pub fn port(&self) -> Option<u16> {
        self.port
    }
    pub fn prefix(&self) -> &str {
        &self.prefix
    }
    /// `scheme://host[:port]`.
    pub fn origin(&self) -> String {
        match self.port {
            Some(p) => format!("{}://{}:{}", self.scheme(), self.host, p),
            None => format!("{}://{}", self.scheme(), self.host),
        }
    }
    /// The base as one URL: origin and prefix.
    pub fn as_url(&self) -> String {
        format!("{}{}", self.origin(), self.prefix)
    }
}

fn bad_base(r: impl Into<String>) -> UrlError {
    UrlError::BadBase(r.into())
}

fn bad_path(r: impl Into<String>) -> UrlError {
    UrlError::BadPath(r.into())
}

/// Path bytes allowed besides letters, digits and `%`. The base's prefix uses the
/// same set without `%`.
const PATH_PUNCT: &[u8] = b"-._~!$&'()*+,;=:@/";

fn is_path_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || PATH_PUNCT.contains(&b)
}

/// 6.1: parse and check a base URL (after placeholders were replaced).
pub fn parse_base(text: &str, allow_http: bool) -> Result<Base, UrlError> {
    let head = text.get(..8).unwrap_or(text).to_ascii_lowercase();
    let (https, rest) = if head.starts_with("https://") {
        (true, &text[8..])
    } else if head.starts_with("http://") {
        (false, &text[7..])
    } else {
        return Err(bad_base("the base URL must start with https://"));
    };
    if text.contains(['?', '#']) {
        return Err(bad_base("the base URL may not have a query or a fragment"));
    }
    if text.contains('\\') {
        return Err(bad_base("the base URL may not contain a backslash"));
    }
    if text.bytes().any(|b| b <= b' ' || b == 0x7f) {
        return Err(bad_base("the base URL may not contain spaces or control characters"));
    }
    let (authority, raw_path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err(bad_base("the base URL has no host"));
    }
    if authority.contains('@') {
        return Err(bad_base("the base URL may not contain a user name or password"));
    }
    if authority.contains(['{', '}']) {
        return Err(bad_base("the base URL has a placeholder that was not replaced"));
    }
    // The prefix, from the text as typed (the parser would resolve `.` and `..`).
    let prefix = raw_path.strip_suffix('/').unwrap_or(raw_path).to_string();
    if !prefix.is_empty() {
        for seg in prefix[1..].split('/') {
            if seg.is_empty() {
                return Err(bad_base("the base URL's path has an empty segment (//)"));
            }
            if seg == "." || seg == ".." {
                return Err(bad_base("the base URL's path has a . or .. segment"));
            }
            if let Some(b) = seg.bytes().find(|&b| !is_path_byte(b)) {
                return Err(bad_base(format!("the base URL's path may not contain {}", describe_byte(b))));
            }
        }
    }
    let parsed = ::url::Url::parse(text).map_err(|e| bad_base(format!("the base URL does not parse: {e}")))?;
    let host = match parsed.host() {
        Some(h) => h,
        None => return Err(bad_base("the base URL has no host")),
    };
    let loopback = match &host {
        ::url::Host::Domain(d) => d.eq_ignore_ascii_case("localhost"),
        ::url::Host::Ipv4(a) => a.is_loopback(),
        ::url::Host::Ipv6(a) => a.is_loopback(),
    };
    if !https && !loopback && !allow_http {
        return Err(bad_base(
            "plain http is allowed only for localhost or a loopback address, unless the template allows it",
        ));
    }
    let host_text = host_text(&host);
    if host_text.is_empty() {
        return Err(bad_base("the base URL has no host"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(bad_base("the base URL may not contain a user name or password"));
    }
    // The parser saw the same path (nothing was normalised away).
    let want = if prefix.is_empty() { "/".to_string() } else { prefix.clone() };
    let got = parsed.path();
    if got != want && got != format!("{want}/") {
        return Err(bad_base("the base URL's path is not in its plain form"));
    }
    Ok(Base { https, host: host_text, port: parsed.port(), prefix })
}

fn host_text(h: &::url::Host<&str>) -> String {
    match h {
        ::url::Host::Domain(d) => d.to_ascii_lowercase(),
        ::url::Host::Ipv4(a) => a.to_string(),
        ::url::Host::Ipv6(a) => format!("[{a}]"),
    }
}

fn describe_byte(b: u8) -> String {
    match b {
        b' ' => "a space".into(),
        b'\\' => "a backslash".into(),
        0..=0x1f | 0x7f => "a control character".into(),
        0x80..=0xff => "a non-ASCII byte (percent-encode UTF-8)".into(),
        _ => format!("{}", b as char),
    }
}

/// A placeholder value: `[a-z0-9][a-z0-9.-]{0,62}`.
fn valid_placeholder_value(v: &str) -> bool {
    let b = v.as_bytes();
    !b.is_empty()
        && b.len() <= 63
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'.' || c == b'-')
}

/// 4.2: replace `{project}`, `{env}` and `{<var>}` in a base URL. A value must match
/// `[a-z0-9][a-z0-9.-]{0,62}`; a placeholder may only stand after `://` (in the host, port
/// or path prefix); an unknown placeholder or a stray brace is an error. The result still
/// has to pass [`parse_base`].
pub fn substitute(
    text: &str,
    project: Option<&str>,
    env: &str,
    vars: &BTreeMap<String, String>,
) -> Result<String, UrlError> {
    let after_scheme = match text.find("://") {
        Some(i) => i + 3,
        None => return Err(bad_base("the base URL must start with https://")),
    };
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut consumed = 0;
    while let Some(open) = rest.find(['{', '}']) {
        if rest.as_bytes()[open] == b'}' {
            return Err(bad_base("the base URL has a } without {"));
        }
        if consumed + open < after_scheme {
            return Err(bad_base("a placeholder may only stand in the host or the path"));
        }
        let close = rest[open..].find('}').ok_or_else(|| bad_base("the base URL has a { without }"))? + open;
        let name = &rest[open + 1..close];
        let value = match name {
            "project" => project.ok_or_else(|| bad_base("{project} in a template without projects"))?,
            "env" => env,
            _ => vars
                .get(name)
                .map(String::as_str)
                .ok_or_else(|| bad_base(format!("unknown placeholder {}", crate::model::placeholder_shown(name))))?,
        };
        if !valid_placeholder_value(value) {
            return Err(bad_base(format!("the value of {} must match [a-z0-9][a-z0-9.-]{{0,62}}", crate::model::placeholder_shown(name))));
        }
        out.push_str(&rest[..open]);
        out.push_str(value);
        consumed += close + 1;
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// 6.2: the agent's path. `allow_encoded_slash` lets `%2F` through (the template's switch).
/// One trailing `/` is allowed (`/items/`); every other empty segment is `//`.
pub fn check_path(path: &str, allow_encoded_slash: bool) -> Result<(), UrlError> {
    let b = path.as_bytes();
    if b.is_empty() || b.len() > 2048 {
        return Err(bad_path("the path must be 1 to 2048 bytes"));
    }
    if b[0] != b'/' {
        return Err(bad_path("the path must start with /"));
    }
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'%' {
            let (h, l) = match (b.get(i + 1).copied().and_then(hex_val), b.get(i + 2).copied().and_then(hex_val)) {
                (Some(h), Some(l)) => (h, l),
                _ => return Err(bad_path("% must be followed by two hex digits")),
            };
            let v = h * 16 + l;
            let what = match v {
                b'/' if !allow_encoded_slash => Some("slash"),
                b'\\' => Some("backslash"),
                b'.' => Some("dot"),
                b'%' => Some("percent sign"),
                0x00..=0x1f | 0x7f => Some("control character"),
                _ => None,
            };
            if let Some(what) = what {
                return Err(bad_path(format!("the escape %{v:02X} (an encoded {what}) is not allowed")));
            }
            i += 3;
            continue;
        }
        if !is_path_byte(c) {
            return Err(bad_path(format!("the path may not contain {}", describe_byte(c))));
        }
        i += 1;
    }
    let segs: Vec<&str> = path[1..].split('/').collect();
    let last = segs.len() - 1;
    for (n, seg) in segs.iter().enumerate() {
        if seg.is_empty() && n != last {
            return Err(bad_path("the path may not contain an empty segment (//)"));
        }
        if *seg == "." || *seg == ".." {
            return Err(bad_path("the path may not contain a . or .. segment"));
        }
    }
    Ok(())
}

/// The bytes left as they are: letters, digits and `-._~`.
const COMPONENT: &percent_encoding::AsciiSet =
    &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

/// Percent-encode everything but letters, digits and `-._~`.
pub fn encode_component(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, COMPONENT).to_string()
}

fn scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn push_pair(out: &mut String, k: &str, v: &str) {
    if !out.is_empty() {
        out.push('&');
    }
    out.push_str(&encode_component(k));
    out.push('=');
    out.push_str(&encode_component(v));
}

/// 6.2: the agent's query, percent-encoded (everything but letters, digits and `-._~`).
/// `reserved` is the `query` auth scheme's parameter, refused here without regard to case.
/// Returns the encoded query without the `?` (empty for no members).
pub fn encode_query(query: &Map<String, Value>, reserved: Option<&str>) -> Result<String, UrlError> {
    if query.len() > 64 {
        return Err(UrlError::BadRequest("the query has more than 64 members".into()));
    }
    let mut out = String::new();
    for (k, v) in query {
        if k.is_empty() {
            return Err(UrlError::BadRequest("a query parameter has an empty name".into()));
        }
        if reserved.is_some_and(|r| r.eq_ignore_ascii_case(k)) {
            return Err(UrlError::BadRequest(format!("the query parameter {k} is set by Ferrum")));
        }
        let not_scalar = || {
            UrlError::BadRequest(format!(
                "the query parameter {k} must be a string, number, boolean or an array of those"
            ))
        };
        match v {
            Value::Array(items) => {
                if items.len() > 64 {
                    return Err(UrlError::BadRequest(format!("the query parameter {k} has more than 64 values")));
                }
                for it in items {
                    push_pair(&mut out, k, &scalar_text(it).ok_or_else(not_scalar)?);
                }
            }
            _ => push_pair(&mut out, k, &scalar_text(v).ok_or_else(not_scalar)?),
        }
    }
    Ok(out)
}

/// Append one `name=value` (encoded) to an encoded query.
pub fn append_query(query: &mut String, name: &str, value: &str) {
    push_pair(query, name, value);
}

/// 6.2: build the final URL by concatenation and check it by parsing it back. `query` is
/// an encoded query from [`encode_query`] (empty for none).
pub fn build(base: &Base, path: &str, query: &str, allow_encoded_slash: bool) -> Result<String, UrlError> {
    check_path(path, allow_encoded_slash)?;
    if query.bytes().any(|b| !(b.is_ascii_alphanumeric() || b"-._~%=&".contains(&b))) {
        return Err(UrlError::BadRequest("the query is not in its encoded form".into()));
    }
    let mut u = base.origin();
    u.push_str(&base.prefix);
    u.push_str(path);
    if !query.is_empty() {
        u.push('?');
        u.push_str(query);
    }
    parse_back(base, &u)?;
    Ok(u)
}

/// The parse-back check: `url` parses `final_url` to the base's scheme, host and port, a
/// path that starts with the prefix followed by `/`, no user info and no fragment, and the
/// parser did not change the path (resolve a `..`, re-encode a byte).
pub fn parse_back(base: &Base, final_url: &str) -> Result<(), UrlError> {
    let fail = || {
        log::warn!("vault: a built URL did not parse back to its base");
        bad_path("the URL does not parse back to the connection's base")
    };
    let p = ::url::Url::parse(final_url).map_err(|_| fail())?;
    let host = p.host().map(|h| host_text(&h)).unwrap_or_default();
    let ok = p.scheme() == base.scheme()
        && host == base.host
        && p.port() == base.port
        && p.username().is_empty()
        && p.password().is_none()
        && p.fragment().is_none()
        && p.path().starts_with(&format!("{}/", base.prefix))
        && final_url.starts_with(&format!("{}{}", base.origin(), p.path()));
    if !ok {
        return Err(fail());
    }
    Ok(())
}

/// The one sentence of a document URL that may not take a connection's keys.
pub const NOT_UNDER_BASE: &str = "the document URL is not under this connection's base URL";

/// An OpenAPI document's URL, checked as typed; returns the
/// URL to send.
///
/// * At most 2 048 bytes, no space, control character or backslash; `http://` or `https://`;
///   no user info (an `@` in the authority, even an empty one) and no fragment (`#`).
/// * Without `under` (no keys): `http` only for `localhost` or a loopback address, or when
///   `allow_http` (the template's sealed switch); the URL is sent as the parser gives it.
/// * With `under` (the sealed base of the instance whose keys go, and its template's
///   `allow_encoded_slash`): the parsed scheme, host and port must be the base's, the path AS
///   TYPED must start with the base's prefix followed by `/`, and the rest of it must pass
///   6.2's path grammar (no `.` or `..` segment, no `%2E`, `%2F`, `%5C`, `%25`, no `//`);
///   the URL is then built again by concatenation and parsed back ([`build`]), so nothing the
///   parser would resolve or re-encode can move it out of the base. Any failure is
///   [`NOT_UNDER_BASE`]. The base itself passed 6.1 with its own `allow_http`.
pub fn document_url(text: &str, allow_http: bool, under: Option<(&Base, bool)>) -> Result<String, UrlError> {
    let bad = |r: &str| UrlError::BadRequest(r.to_string());
    if text.len() > 2048 {
        return Err(bad("the document URL is longer than 2048 bytes"));
    }
    if text.bytes().any(|b| b <= b' ' || b == 0x7f || b == b'\\') {
        return Err(bad("the document URL may not contain spaces, control characters or a backslash"));
    }
    let head = text.get(..8).unwrap_or(text).to_ascii_lowercase();
    let rest = if head.starts_with("https://") {
        &text[8..]
    } else if head.starts_with("http://") {
        &text[7..]
    } else {
        return Err(bad("the document URL must start with https://"));
    };
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    if authority.contains('@') {
        return Err(bad("the document URL may not contain a user name or password"));
    }
    if text.contains('#') {
        return Err(bad("the document URL may not have a fragment"));
    }
    let parsed = ::url::Url::parse(text).map_err(|_| bad("the document URL does not parse"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(bad("the document URL may not contain a user name or password"));
    }
    let Some(host) = parsed.host() else { return Err(bad("the document URL has no host")) };
    let Some((base, allow_encoded_slash)) = under else {
        let loopback = match &host {
            ::url::Host::Domain(d) => d.eq_ignore_ascii_case("localhost"),
            ::url::Host::Ipv4(a) => a.is_loopback(),
            ::url::Host::Ipv6(a) => a.is_loopback(),
        };
        if parsed.scheme() == "http" && !loopback && !allow_http {
            return Err(bad("plain http is allowed only for localhost or a loopback address, unless the template allows it"));
        }
        return Ok(parsed.as_str().to_string());
    };
    let not_under = || UrlError::BadRequest(NOT_UNDER_BASE.to_string());
    if parsed.scheme() != base.scheme() || host_text(&host) != base.host || parsed.port() != base.port {
        return Err(not_under());
    }
    // The path and query as typed (the parser resolves `..` and `%2e` segments).
    let typed = &rest[authority.len()..];
    let (path, query) = typed.split_once('?').unwrap_or((typed, ""));
    let Some(rel) = path.strip_prefix(base.prefix.as_str()).filter(|r| r.starts_with('/')) else {
        return Err(not_under());
    };
    build(base, rel, query, allow_encoded_slash).map_err(|_| not_under())
}
