//! The local endpoint's strict HTTP/1.1 reader and writer.
//!
//! Everything read here comes from a hostile local program or a web page. Pure: no thread,
//! no socket type, no timer. [`read_head`] reads from a [`Conn`] and returns a [`Head`] or the
//! [`Refusal`] of the first check that fails, in this order:
//!
//! 1. the head arrives within [`HEAD_SECS`] (`Slow`), is at most [`MAX_HEAD`] bytes and
//!    [`MAX_HEADERS`] header lines (`HeadTooLarge`), visible ASCII and space only (every
//!    control byte, HTAB and DEL included, is refused), every line ends `\r\n`, no folded
//!    line, a request line of three parts separated by exactly two single spaces, header
//!    lines `name ":" OWS value OWS` (OWS: spaces) with a name of `[A-Za-z0-9-]`
//!    (`Malformed`); the bytes are checked one by one as the head arrives;
//! 2. the version is exactly `HTTP/1.1` (`Version`);
//! 3. the target is origin-form: starts with `/`, no `#` (`Target`);
//! 4. no `Origin`, `Referer`, `Sec-Fetch-*` or `Access-Control-Request-*`, and exactly one
//!    `Host`, byte for byte the expected address (`NotForAgents`); this comes before anything
//!    about the token is looked at;
//! 5. the method is one of [`Method`] (`Method`);
//! 6. the token: not here ([`split_target`] says only whether the target has the shape; the
//!    listener looks the token up);
//! 7. the framing half, in this order: no `Transfer-Encoding` (`Chunked`); at most one
//!    `Content-Length`, digits only (`Length`); at most [`MAX_BODY`] (`TooLarge`); no body
//!    with `GET` / `HEAD` (`Length`); `Expect` absent or exactly `100-continue` (`Expect`).
//!    [`read_body`] does the rest: [`BODY_SECS`] (`Slow`) and UTF-8 (`NotText`).
//!
//! One request per connection, so no smuggling by construction: the head is read one byte at
//! a time up to its blank line and never further, the body to exactly `Content-Length` bytes,
//! and nothing after it is read. Every read is preceded by [`Conn::limit_read`] with the time
//! left before the deadline, recomputed from `now` each time, so a client that drips bytes
//! cannot stretch the total. Nothing the peer sends allocates beyond the caps.
//!
//! The target holds the chat's token and the headers and body can hold anything: no part of
//! them is ever put in a [`Refusal`], a [`Response`] this module builds, or a `Debug` output
//! (`Head`, `Target` and `Response` print their shape only). Refusal bodies are fixed text.

use std::fmt;
use std::io::{self, ErrorKind, Read, Write};
use std::time::{Duration, Instant};

/// The head (request line, headers, the blank line) is at most this many bytes.
pub const MAX_HEAD: usize = 16 * 1024;
/// At most this many header lines (the request line not counted).
pub const MAX_HEADERS: usize = 64;
pub const MAX_BODY: usize = 1 << 20;
/// The head arrives within this many seconds of the first read.
pub const HEAD_SECS: u64 = 5;
/// The body arrives within this many seconds of the start of [`read_body`].
pub const BODY_SECS: u64 = 30;

/// A connection: bytes both ways and a read deadline. A socket's is `SO_RCVTIMEO`; a read
/// that reaches it fails with `WouldBlock` or `TimedOut`. Used as `&mut dyn Conn`: it stays
/// object-safe (no generic method, no `Self: Sized`), so later tasks can add default methods
/// (`try_clone`, `shutdown`) for held and relayed connections.
pub trait Conn: Read + Write {
    /// The next reads wait at most `within` (`None`: no limit; never used by this module).
    fn limit_read(&mut self, within: Option<Duration>) -> io::Result<()>;

    /// The next writes wait at most `within` (`None`: no limit). A socket's is set by the
    /// listener when it accepts it; a relayed connection's here.
    fn limit_write(&mut self, within: Option<Duration>) -> io::Result<()> {
        let _ = within;
        Ok(())
    }

    /// No more bytes from this side; reading goes on (after the response: the peer reads its
    /// end). The listener's own use; nothing in this module calls it.
    fn shutdown_write(&mut self) -> io::Result<()> {
        Ok(())
    }

    /// A second handle of this connection, for the one blocking read that notices that a held
    /// request's client went away: its read returns when the peer closes or
    /// sends, or once [`Conn::shutdown`] ran on this side. `None` (the default): none can be
    /// made, and a held request is then taken as gone (fail closed: its card sends nothing).
    fn try_clone(&self) -> Option<Box<dyn Conn + Send>> {
        None
    }

    /// The connection ends both ways after the answer: a blocked read of a [`Conn::try_clone`]
    /// returns. The listener's own use, after the response and its linger.
    fn shutdown(&mut self) -> io::Result<()> {
        Ok(())
    }

    /// Something that ends this connection from another thread at once (a read or write in
    /// progress returns): the listener's `stop` uses it. `None`: nothing can (the connection
    /// then ends at its next deadline).
    fn closer(&self) -> Option<Closer> {
        None
    }
}

/// Ends a [`Conn`] from another thread ([`Conn::closer`]).
pub type Closer = Box<dyn Fn() + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Head,
    Post,
    Put,
    Patch,
    Delete,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Head => "HEAD",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
        }
    }

    /// Exactly one of the six, case-sensitive (RFC 9110 9.1).
    fn parse(s: &str) -> Option<Method> {
        Some(match s {
            "GET" => Method::Get,
            "HEAD" => Method::Head,
            "POST" => Method::Post,
            "PUT" => Method::Put,
            "PATCH" => Method::Patch,
            "DELETE" => Method::Delete,
            _ => return None,
        })
    }
}

/// A request head that passed checks 1 to 5 and the framing half of 7.
#[derive(Clone, PartialEq, Eq)]
pub struct Head {
    pub method: Method,
    /// Origin-form, as received (it holds the token: never shown).
    pub target: String,
    /// Names lower-cased, values without the OWS around them, in the order received.
    pub headers: Vec<(String, String)>,
    pub content_length: usize,
    /// The client sent `Expect: 100-continue`; [`read_body`] answers it.
    pub expect_continue: bool,
}

/// The shape only: the target and the headers (a name can hold anything too) are never
/// printed.
impl fmt::Debug for Head {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Head")
            .field("method", &self.method)
            .field("target", &format_args!("({} bytes)", self.target.len()))
            .field("headers", &format_args!("({} lines)", self.headers.len()))
            .field("content_length", &self.content_length)
            .field("expect_continue", &self.expect_continue)
            .finish()
    }
}

/// Why a request is refused: the first check that failed. Carries nothing of the
/// request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Slow,
    HeadTooLarge,
    Malformed,
    Version,
    Target,
    NotForAgents,
    /// As `NotForAgents`, on the address of a Vault terminal.
    NotForBrowsers,
    Method,
    Chunked,
    Length,
    TooLarge,
    Expect,
    NotText,
}

impl Refusal {
    pub fn status(self) -> u16 {
        match self {
            Refusal::Slow => 408,
            Refusal::HeadTooLarge => 431,
            Refusal::Malformed | Refusal::Target | Refusal::Length => 400,
            Refusal::Version => 505,
            Refusal::NotForAgents | Refusal::NotForBrowsers => 403,
            Refusal::Method => 405,
            Refusal::Chunked => 501,
            Refusal::TooLarge => 413,
            Refusal::Expect => 417,
            Refusal::NotText => 415,
        }
    }

    /// The fixed answer: `application/json`, `Ferrum-Vault: refused`, a fixed body.
    pub fn response(self) -> Response {
        Response {
            status: self.status(),
            content_type: Some("application/json".to_string()),
            extra: vec![("Ferrum-Vault", "refused".to_string())],
            body: self.body().as_bytes().to_vec(),
        }
    }

    /// The response bodies: the 403 one and the two quoted sentences are the contract's,
    /// byte for byte; the others say what was wrong and nothing of the request.
    fn body(self) -> &'static str {
        match self {
            Refusal::Slow => r#"{"ferrum_error":{"code":"timeout","message":"the request did not arrive in time; nothing was sent"}}"#,
            Refusal::HeadTooLarge => r#"{"ferrum_error":{"code":"too_large","message":"the request head is over 16 KiB or 64 header lines; nothing was sent"}}"#,
            Refusal::Malformed => r#"{"ferrum_error":{"code":"bad_request","message":"the request is not strict HTTP/1.1; nothing was sent"}}"#,
            Refusal::Version => r#"{"ferrum_error":{"code":"bad_request","message":"only HTTP/1.1 is served here; nothing was sent"}}"#,
            Refusal::Target => r#"{"ferrum_error":{"code":"bad_request","message":"the address must be a path that starts with /; nothing was sent"}}"#,
            Refusal::NotForAgents => r#"{"ferrum_error":{"code":"denied","message":"this address is for the agent's command-line tools only; use curl"}}"#,
            Refusal::NotForBrowsers => r#"{"ferrum_error":{"code":"denied","message":"this address is for programs in a Ferrum terminal, called at 127.0.0.1 and never by a web page; nothing was sent"}}"#,
            Refusal::Method => r#"{"ferrum_error":{"code":"not_allowed","message":"only GET, HEAD, POST, PUT, PATCH and DELETE are served; nothing was sent"}}"#,
            Refusal::Chunked => r#"{"ferrum_error":{"code":"bad_request","message":"send a Content-Length"}}"#,
            Refusal::Length => r#"{"ferrum_error":{"code":"bad_request","message":"the Content-Length must be one plain number, and a GET or HEAD has no body; nothing was sent"}}"#,
            Refusal::TooLarge => r#"{"ferrum_error":{"code":"too_large","message":"the body is over 1 MiB; nothing was sent"}}"#,
            Refusal::Expect => r#"{"ferrum_error":{"code":"bad_request","message":"only Expect: 100-continue is understood; nothing was sent"}}"#,
            Refusal::NotText => r#"{"ferrum_error":{"code":"unsupported_encoding","message":"only text bodies can be sent"}}"#,
        }
    }
}

/// An answer to write. [`write_response`] adds the fixed headers and drops any header whose
/// name or value is not plain visible ASCII.
#[derive(Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub content_type: Option<String>,
    pub extra: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

/// The status and the header names only; values and the body are not printed.
impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.extra.iter().map(|(n, _)| *n).collect();
        f.debug_struct("Response")
            .field("status", &self.status)
            .field("content_type", &self.content_type.is_some())
            .field("extra", &names)
            .field("body", &format_args!("({} bytes)", self.body.len()))
            .finish()
    }
}

/// `/k/<token>[/<name>[<rest>]][?<raw_query>]`, split; nothing decoded. `name` is
/// [`crate::propose::SEGMENT`] for the proposal's route (never with a rest).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Target<'a> {
    pub token: &'a str,
    pub name: Option<&'a str>,
    /// After the name, with its leading `/`, byte for byte (the engine applies the path rule).
    pub rest: Option<&'a str>,
    /// After the first `?` (possibly empty).
    pub raw_query: Option<&'a str>,
}

/// Lengths only: the token, the name (a 32-character hex key fits its rule), the rest and
/// the query are never printed.
impl fmt::Debug for Target<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Target")
            .field("name", &self.name.map(str::len))
            .field("rest", &self.rest.is_some())
            .field("raw_query", &self.raw_query.is_some())
            .finish_non_exhaustive()
    }
}

/// Reads and checks one request head (checks 1 to 5 and the framing half of 7, in order).
/// `expected_host` is the listener's own address (`127.0.0.1:<port>`), compared byte for
/// byte. Never reads past the head's blank line.
pub fn read_head(c: &mut dyn Conn, now: &dyn Fn() -> Instant, expected_host: &str) -> Result<Head, Refusal> {
    read_head_for(c, now, expected_host, Clients::Agents)
}

/// Whose requests an address takes, for check 4.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clients {
    /// An agent's command-line tools: none of a browser's headers.
    Agents,
    /// Programs in a Vault terminal. The same, but `Sec-Fetch-Mode` alone passes: Node's
    /// built-in `fetch` sends it with none of the others. A browser never sends it alone: it
    /// comes with `Sec-Fetch-Site` and `Sec-Fetch-Dest`, which are refused.
    Programs,
}

/// [`read_head`] for the clients of the address. The answer depends on the request's head only,
/// never on its token.
pub fn read_head_for(c: &mut dyn Conn, now: &dyn Fn() -> Instant, expected_host: &str, clients: Clients) -> Result<Head, Refusal> {
    read_head_kept(c, now, expected_host, clients).map_err(|(r, _)| r)
}

/// [`read_head_for`], and with a refusal the bytes of the head that arrived.
pub fn read_head_kept(c: &mut dyn Conn, now: &dyn Fn() -> Instant, expected_host: &str, clients: Clients) -> Result<Head, (Refusal, Vec<u8>)> {
    let mut bytes: Vec<u8> = Vec::with_capacity(1024);
    match read_head_bytes(c, now, &mut bytes).and_then(|()| check_head(&bytes, expected_host, clients)) {
        Ok(h) => Ok(h),
        Err(r) => Err((r, bytes)),
    }
}

/// At most this much of a refused head is read ([`rest_of_refused`]).
const MAX_REFUSED_HEAD: usize = 4 * MAX_HEAD;
/// A refused request that sends nothing for this long is taken to be over.
const REFUSED_QUIET: Duration = Duration::from_secs(2);

/// The text after `/k/` in the request line of a head that was refused, when it has a token's
/// shape. Lenient: the target may be of a form [`split_target`] refuses.
pub fn token_in(head: &[u8]) -> Option<&str> {
    let line = head.split(|b| *b == b'\n').next()?;
    let at = line.windows(3).position(|w| w == b"/k/")?.checked_add(3)?;
    let token = line.get(at..at.checked_add(43)?)?;
    token.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')).then(|| std::str::from_utf8(token).ok())?
}

/// The request line and the header lines of a head that was refused, as far as they can be told
/// apart. Never served: only looked at for a stored key.
pub fn lines_of(head: &[u8]) -> (String, Vec<(String, String)>) {
    let text = String::from_utf8_lossy(head);
    let mut lines = text.split('\n').map(|l| l.trim_end_matches('\r'));
    let first = lines.next().unwrap_or_default().to_string();
    let headers = lines.filter(|l| !l.is_empty()).map(|l| l.split_once(':').map_or((l.to_string(), String::new()), |(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_string())));
    (first, headers.collect())
}

/// Reads on after a refusal: the rest of the head into `head`, then the body the head announces
/// (by a length or in chunks), returned with the chunks joined, at most [`MAX_BODY`] of it. It
/// ends early when the client closes, sends nothing for [`REFUSED_QUIET`] or takes longer than
/// [`HEAD_SECS`] and [`BODY_SECS`]. A client that waits for a `100 Continue` has sent no body.
pub fn rest_of_refused(c: &mut dyn Conn, head: &mut Vec<u8>, now: &dyn Fn() -> Instant) -> Vec<u8> {
    let mut body = Vec::new();
    let whole = |h: &[u8]| h.ends_with(b"\r\n\r\n") || h.ends_with(b"\n\n");
    let Some(until) = now().checked_add(Duration::from_secs(HEAD_SECS)) else { return body };
    while !whole(head) {
        if head.len() >= MAX_REFUSED_HEAD || !more(c, now, until, head, 1) {
            return body;
        }
    }
    let (_, headers) = lines_of(head);
    let has = |n: &str| headers.iter().any(|(k, _)| k == n);
    let Some(until) = now().checked_add(Duration::from_secs(BODY_SECS)) else { return body };
    if has("expect") {
        return body;
    }
    if !has("transfer-encoding") {
        let length = headers.iter().filter(|(k, _)| k == "content-length").filter_map(|(_, v)| v.parse::<usize>().ok()).max().unwrap_or(0).min(MAX_BODY);
        more(c, now, until, &mut body, length);
        return body;
    }
    while body.len() < MAX_BODY {
        let mut size = Vec::new();
        while !size.ends_with(b"\n") {
            if size.len() >= 1024 || !more(c, now, until, &mut size, 1) {
                return body;
            }
        }
        let text = String::from_utf8_lossy(&size);
        let n = usize::from_str_radix(text.split(';').next().unwrap_or_default().trim(), 16).unwrap_or(0);
        // the end of a chunk's data is a line of its own: read with it, then dropped
        let left = MAX_BODY.saturating_sub(body.len());
        if n == 0 || !more(c, now, until, &mut body, n.min(left)) || n > left || !more(c, now, until, &mut Vec::new(), 2) {
            return body;
        }
    }
    body
}

/// `n` more bytes into `into`, or as many as come; false when fewer came.
fn more(c: &mut dyn Conn, now: &dyn Fn() -> Instant, until: Instant, into: &mut Vec<u8>, n: usize) -> bool {
    let mut left = n;
    let mut chunk = [0u8; 16 * 1024];
    while left > 0 {
        let quiet = now().checked_add(REFUSED_QUIET).map_or(until, |q| q.min(until));
        let Some(room) = chunk.get_mut(..left.min(16 * 1024)) else { return false };
        let Ok(got) = read_some(c, now, quiet, room) else { return false };
        into.extend_from_slice(room.get(..got).unwrap_or_default());
        left = left.saturating_sub(got);
    }
    true
}

/// Check 1 as the bytes arrive: the deadline, the caps, the byte classes and line ends. The
/// result is ASCII and ends with the head's blank line; a refused byte is the last in `buf`.
fn read_head_bytes(c: &mut dyn Conn, now: &dyn Fn() -> Instant, buf: &mut Vec<u8>) -> Result<(), Refusal> {
    let deadline = now().checked_add(Duration::from_secs(HEAD_SECS)).ok_or(Refusal::Slow)?;
    let mut header_lines = 0usize;
    loop {
        if buf.len() >= MAX_HEAD {
            return Err(Refusal::HeadTooLarge);
        }
        let mut one = [0u8; 1];
        read_some(c, now, deadline, &mut one)?;
        let b = one[0];
        let prev = buf.last().copied();
        buf.push(b);
        if !(b == b'\r' || b == b'\n' || (0x20..0x7f).contains(&b)) {
            return Err(Refusal::Malformed);
        }
        if prev == Some(b'\r') && b != b'\n' {
            return Err(Refusal::Malformed);
        }
        if b == b'\n' && prev != Some(b'\r') {
            return Err(Refusal::Malformed);
        }
        if prev.is_none() && (b == b'\r' || b == b' ') {
            // An empty or indented request line.
            return Err(Refusal::Malformed);
        }
        if prev == Some(b'\n') {
            match b {
                b' ' => return Err(Refusal::Malformed),
                b'\r' => {}
                _ => {
                    if header_lines == MAX_HEADERS {
                        return Err(Refusal::HeadTooLarge);
                    }
                    header_lines = header_lines.saturating_add(1);
                }
            }
        }
        if b == b'\n' && buf.ends_with(b"\r\n\r\n") {
            return Ok(());
        }
    }
}

/// One read into `buf` (at least one byte), with the time left before `deadline` as the
/// read's limit. The time left is recomputed here, before every read.
fn read_some(c: &mut dyn Conn, now: &dyn Fn() -> Instant, deadline: Instant, buf: &mut [u8]) -> Result<usize, Refusal> {
    let mut interrupted = 0u8;
    loop {
        let left = match deadline.checked_duration_since(now()) {
            Some(d) if !d.is_zero() => d,
            _ => return Err(Refusal::Slow),
        };
        if c.limit_read(Some(left)).is_err() {
            // Without a deadline the read could wait for ever: fail closed.
            return Err(Refusal::Slow);
        }
        match c.read(buf) {
            Ok(0) => return Err(Refusal::Malformed),
            Ok(n) => return Ok(n.min(buf.len())),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Err(Refusal::Slow),
            Err(e) if e.kind() == ErrorKind::Interrupted && interrupted < 8 => interrupted = interrupted.saturating_add(1),
            Err(_) => return Err(Refusal::Malformed),
        }
    }
}

/// The rest of check 1 (the structure), then checks 2 to 5 and the framing half of 7, in
/// the contract's order, on a head that is ASCII with `\r\n` line ends.
fn check_head(bytes: &[u8], expected_host: &str, clients: Clients) -> Result<Head, Refusal> {
    let text = std::str::from_utf8(bytes).map_err(|_| Refusal::Malformed)?;
    let text = text.strip_suffix("\r\n\r\n").ok_or(Refusal::Malformed)?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next().ok_or(Refusal::Malformed)?;

    // 1: `method SP target SP version`, exactly two single spaces (no byte here is a tab or
    // another control: refused as it arrived).
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(Refusal::Malformed);
    };
    if method.is_empty() || !method.bytes().all(is_tchar) || target.is_empty() || version.is_empty() {
        return Err(Refusal::Malformed);
    }
    // 1: header lines. `raw` keeps the value as sent, for `Content-Length` only.
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut raw_lengths: Vec<&str> = Vec::new();
    for line in lines {
        let (name, raw) = line.split_once(':').ok_or(Refusal::Malformed)?;
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err(Refusal::Malformed);
        }
        let name = name.to_ascii_lowercase();
        if name == "content-length" {
            raw_lengths.push(raw);
        }
        let value = raw.trim_matches(' ');
        headers.push((name, value.to_string()));
    }

    // 2
    if version != "HTTP/1.1" {
        return Err(Refusal::Version);
    }
    // 3: origin-form. Every byte is already visible ASCII (no space, no control); a fragment
    // is never sent by a client and would make the split ambiguous.
    if !target.starts_with('/') || target.contains('#') {
        return Err(Refusal::Target);
    }
    // 4: a browser's headers, then the one `Host`. Before the token is looked at.
    let (refusal, mode_passes) = match clients {
        Clients::Agents => (Refusal::NotForAgents, false),
        Clients::Programs => (Refusal::NotForBrowsers, true),
    };
    let browser = |n: &str| n == "origin" || n == "referer" || n.starts_with("sec-fetch-") || n.starts_with("access-control-request-");
    if headers.iter().any(|(n, _)| browser(n) && !(mode_passes && n == "sec-fetch-mode")) {
        return Err(refusal);
    }
    let mut hosts = headers.iter().filter(|(n, _)| n == "host");
    match (hosts.next(), hosts.next()) {
        (Some((_, v)), None) if v.as_bytes() == expected_host.as_bytes() => {}
        _ => return Err(refusal),
    }
    // 5
    let method = Method::parse(method).ok_or(Refusal::Method)?;
    // 7, the framing half.
    if headers.iter().any(|(n, _)| n == "transfer-encoding") {
        return Err(Refusal::Chunked);
    }
    let content_length = match raw_lengths.as_slice() {
        [] => 0,
        [raw] => content_length(raw)?,
        _ => return Err(Refusal::Length),
    };
    if matches!(method, Method::Get | Method::Head) && content_length > 0 {
        return Err(Refusal::Length);
    }
    let mut expects = headers.iter().filter(|(n, _)| n == "expect");
    let expect_continue = match (expects.next(), expects.next()) {
        (None, _) => false,
        (Some((_, v)), None) if v == "100-continue" => true,
        _ => return Err(Refusal::Expect),
    };
    Ok(Head { method, target: target.to_string(), headers, content_length, expect_continue })
}

/// `Content-Length` as sent after the colon: digits, after at most the one space every
/// client writes; nothing else (no sign, no list, no other whitespace). Over [`MAX_BODY`]:
/// `TooLarge`, however many digits.
fn content_length(raw: &str) -> Result<usize, Refusal> {
    let digits = raw.strip_prefix(' ').unwrap_or(raw);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Refusal::Length);
    }
    let mut n = 0usize;
    for b in digits.bytes() {
        // Cannot overflow: `n` is at most `MAX_BODY` here (checked below each digit).
        n = n.checked_mul(10).and_then(|v| v.checked_add(usize::from(b.saturating_sub(b'0')))).ok_or(Refusal::TooLarge)?;
        if n > MAX_BODY {
            return Err(Refusal::TooLarge);
        }
    }
    Ok(n)
}

/// RFC 9110 5.6.2 `tchar`.
fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

/// Splits an origin-form target that passed [`read_head`]: `/k/<token>`, then nothing (or
/// a lone `/`: the same list address), `/<name>` (`[a-z][a-z0-9-]{0,31}`) or
/// `/<name>/<rest…>`, or `/_propose` alone (the proposal's route:
/// nothing after it, no connection's name, since a name starts with a letter); the query is
/// what follows the first `?`. `None` for any other shape.
///
/// This checks syntax only (43 base64url characters): it does not compare the token with
/// anything, so where it stops on a bad character says something about the caller's input
/// and nothing about any chat's token. The lookup in constant time is the listener's.
pub fn split_target(target: &str) -> Option<Target<'_>> {
    let (path, raw_query) = match target.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (target, None),
    };
    let after = path.strip_prefix("/k/")?;
    let token = after.get(..43)?;
    if !token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return None;
    }
    let after = after.get(43..)?;
    if after.is_empty() {
        return Some(Target { token, name: None, rest: None, raw_query });
    }
    let after = after.strip_prefix('/')?;
    // `/k/<token>/` is the list address too: the slash alone, nothing
    // after it; `/k/<token>//…` still fails the name below
    if after.is_empty() {
        return Some(Target { token, name: None, rest: None, raw_query });
    }
    let (name, rest) = match after.find('/') {
        Some(i) => (after.get(..i)?, Some(after.get(i..)?)),
        None => (after, None),
    };
    // the proposal's route: the segment alone, a query kept for the translator to refuse
    if name == crate::propose::SEGMENT {
        return rest.is_none().then_some(Target { token, name: Some(crate::propose::SEGMENT), rest: None, raw_query });
    }
    let mut b = name.bytes();
    let first_ok = b.next().is_some_and(|c| c.is_ascii_lowercase());
    if !first_ok || name.len() > 32 || !b.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-') {
        return None;
    }
    Some(Target { token, name: Some(name), rest, raw_query })
}

/// Reads exactly `head.content_length` bytes (none: `Ok(None)`), first answering
/// `Expect: 100-continue`. The body arrives within [`BODY_SECS`] of this call; it must be
/// UTF-8. Never reads past the body.
pub fn read_body(c: &mut dyn Conn, head: &Head, now: &dyn Fn() -> Instant) -> Result<Option<String>, Refusal> {
    read_body_kept(c, head, now).map_err(|(r, _)| r)
}

/// [`read_body`], and with a refusal the bytes of the body that arrived.
pub fn read_body_kept(c: &mut dyn Conn, head: &Head, now: &dyn Fn() -> Instant) -> Result<Option<String>, (Refusal, Vec<u8>)> {
    let mut body: Vec<u8> = Vec::new();
    match read_body_bytes(c, head, now, &mut body) {
        Ok(()) if head.content_length == 0 => Ok(None),
        Ok(()) => String::from_utf8(body).map(Some).map_err(|e| (Refusal::NotText, e.into_bytes())),
        Err(r) => Err((r, body)),
    }
}

fn read_body_bytes(c: &mut dyn Conn, head: &Head, now: &dyn Fn() -> Instant, body: &mut Vec<u8>) -> Result<(), Refusal> {
    if head.content_length == 0 {
        return Ok(());
    }
    if head.content_length > MAX_BODY {
        return Err(Refusal::TooLarge);
    }
    let deadline = now().checked_add(Duration::from_secs(BODY_SECS)).ok_or(Refusal::Slow)?;
    if head.expect_continue && c.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").and_then(|()| c.flush()).is_err() {
        return Err(Refusal::Malformed);
    }
    let mut chunk = [0u8; 16 * 1024];
    while body.len() < head.content_length {
        let want = head.content_length.saturating_sub(body.len()).min(chunk.len());
        let into = chunk.get_mut(..want).ok_or(Refusal::Malformed)?;
        let n = read_some(c, now, deadline, into)?;
        body.extend_from_slice(into.get(..n).ok_or(Refusal::Malformed)?);
    }
    Ok(())
}

/// Writes one response and flushes. Always `Content-Length`, `Cache-Control: no-store`,
/// `X-Content-Type-Options: nosniff`, `Connection: close`; never `Server`, never
/// `Access-Control-*`. `content_type` and `extra` are checked: a name that is not
/// `[A-Za-z0-9-]+`, one of the fixed headers, `Transfer-Encoding` or `Access-Control-*`, or a
/// value with a byte outside visible ASCII and space (so no `\r`, `\n`, tab, NUL), is dropped,
/// never written. `head_only` (a `HEAD` request): the same headers, no body; its
/// `Content-Length` is the length a GET would get (RFC 9110 8.6), 0 for a forwarded HEAD,
/// whose body is empty. A status a final
/// answer cannot have (outside 200 to 599) is an error and nothing is written.
pub fn write_response(c: &mut dyn Conn, r: &Response, head_only: bool) -> io::Result<()> {
    if !(200..=599).contains(&r.status) {
        return Err(io::Error::new(ErrorKind::InvalidInput, "not a final status"));
    }
    let mut out: Vec<u8> = Vec::with_capacity(256usize.saturating_add(if head_only { 0 } else { r.body.len() }));
    out.extend_from_slice(format!("HTTP/1.1 {} {}\r\n", r.status, reason(r.status)).as_bytes());
    if let Some(ct) = &r.content_type
        && value_ok(ct)
    {
        out.extend_from_slice(b"Content-Type: ");
        out.extend_from_slice(ct.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    for (name, value) in &r.extra {
        if name_ok(name) && value_ok(value) {
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(b": ");
            out.extend_from_slice(value.as_bytes());
            out.extend_from_slice(b"\r\n");
        }
    }
    out.extend_from_slice(format!("Content-Length: {}\r\n", r.body.len()).as_bytes());
    out.extend_from_slice(b"Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n");
    if !head_only {
        out.extend_from_slice(&r.body);
    }
    c.write_all(&out)?;
    c.flush()
}

/// The headers this module writes itself, and the ones it never writes. This is the only
/// writer of `Content-Length` and `Connection`: a caller's (a service's own
/// `content-length` among its response headers) is dropped, never written beside ours.
const FIXED: [&str; 6] = ["content-type", "content-length", "cache-control", "x-content-type-options", "connection", "transfer-encoding"];

fn name_ok(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !FIXED.contains(&lower.as_str())
        && !lower.starts_with("access-control-")
        && lower != "server"
}

fn value_ok(value: &str) -> bool {
    value.bytes().all(|b| (0x20..0x7f).contains(&b))
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        412 => "Precondition Failed",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        417 => "Expectation Failed",
        422 => "Unprocessable Content",
        423 => "Locked",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        505 => "HTTP Version Not Supported",
        // RFC 9112 4: the reason phrase may be empty (the space before it stays).
        _ => "",
    }
}
