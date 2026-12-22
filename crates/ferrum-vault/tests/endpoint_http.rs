//! The local endpoint's strict HTTP/1.1 reader and writer. Every byte
//! here comes from a hostile local program or a web page; each check of the contract's table
//! has a test that names its row, and the order of the checks is pinned by pairs of faults.
//!
//! The connection is a scripted pipe: it hands out the bytes it was given, reports time
//! passing on a clock the reader reads through `now` (no sleep anywhere), and counts what was
//! read, so a test can say that nothing past a cap or past the body was ever taken.

use ferrum_vault::endpoint::http::*;
use std::cell::Cell;
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::rc::Rc;
use std::time::{Duration, Instant};

const HOST: &str = "127.0.0.1:49731";
/// The leak-oracle word: it is put in targets, header values and bodies and must never come
/// back in a refusal, a response the writer builds itself, or a `Debug` output.
const CANARY: &str = "zq7canary";

/// A token of the right shape (43 base64url characters) holding the canary.
fn token() -> String {
    format!("{CANARY}{}", "A".repeat(34))
}

enum Step {
    Data(Vec<u8>),
    /// The client is silent this long, then the next step comes.
    Wait(Duration),
    Eof,
    Fail(io::ErrorKind),
}

struct Pipe {
    steps: VecDeque<Step>,
    clock: Rc<Cell<Instant>>,
    start: Instant,
    limit: Option<Duration>,
    /// Set by `limit_read`, cleared by `read`: a read without a fresh deadline is counted.
    fresh: bool,
    unlimited_reads: usize,
    /// Every deadline given, with the time it was given at.
    limits: Vec<(Instant, Option<Duration>)>,
    reads: usize,
    read_bytes: usize,
    /// `read_bytes` at the moment of the first write (the `100 Continue` comes before the body).
    read_at_first_write: Option<usize>,
    written: Vec<u8>,
    max_chunk: usize,
    /// `limit_read` fails (a socket whose timeout cannot be set).
    fail_limit: bool,
}

impl Pipe {
    fn new(steps: Vec<Step>) -> Pipe {
        let start = Instant::now();
        Pipe {
            steps: steps.into(),
            clock: Rc::new(Cell::new(start)),
            start,
            limit: None,
            fresh: false,
            unlimited_reads: 0,
            limits: Vec::new(),
            reads: 0,
            read_bytes: 0,
            read_at_first_write: None,
            written: Vec::new(),
            max_chunk: usize::MAX,
            fail_limit: false,
        }
    }

    /// The bytes, then a silent client (a read waits out its deadline).
    fn of(bytes: &[u8]) -> Pipe {
        Pipe::new(vec![Step::Data(bytes.to_vec())])
    }

    fn advance(&self, d: Duration) {
        self.clock.set(self.clock.get() + d);
    }

    fn elapsed(&self) -> Duration {
        self.clock.get() - self.start
    }

    fn now(&self) -> impl Fn() -> Instant + use<> {
        let clock = self.clock.clone();
        move || clock.get()
    }
}

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.fresh {
            self.unlimited_reads += 1;
        }
        self.fresh = false;
        self.reads += 1;
        loop {
            let limit = self.limit;
            match self.steps.front_mut() {
                None => {
                    let l = limit.expect("a read with no deadline on a silent client would hang");
                    self.advance(l);
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                Some(Step::Wait(d)) => {
                    let l = limit.expect("a read with no deadline on a silent client would hang");
                    if *d > l {
                        *d -= l;
                        self.advance(l);
                        return Err(io::ErrorKind::WouldBlock.into());
                    }
                    let d = *d;
                    self.steps.pop_front();
                    self.advance(d);
                }
                Some(Step::Data(v)) => {
                    if v.is_empty() {
                        self.steps.pop_front();
                        continue;
                    }
                    let n = buf.len().min(v.len()).min(self.max_chunk);
                    buf[..n].copy_from_slice(&v[..n]);
                    v.drain(..n);
                    self.read_bytes += n;
                    return Ok(n);
                }
                Some(Step::Eof) => return Ok(0),
                Some(Step::Fail(k)) => {
                    let k = *k;
                    self.steps.pop_front();
                    return Err(k.into());
                }
            }
        }
    }
}

impl Write for Pipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.read_at_first_write.is_none() {
            self.read_at_first_write = Some(self.read_bytes);
        }
        self.written.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Conn for Pipe {
    fn limit_read(&mut self, within: Option<Duration>) -> io::Result<()> {
        assert!(within.is_none_or(|d| !d.is_zero()), "a zero read timeout is an error on a socket");
        if self.fail_limit {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.limit = within;
        self.fresh = true;
        self.limits.push((self.clock.get(), within));
        Ok(())
    }
}

fn read(p: &mut Pipe) -> Result<Head, Refusal> {
    let now = p.now();
    read_head(p, &now, HOST)
}

fn head_of(bytes: &[u8]) -> Result<Head, Refusal> {
    read(&mut Pipe::of(bytes))
}

fn req(lines: &[&str]) -> Vec<u8> {
    let mut s = lines.join("\r\n");
    s.push_str("\r\n\r\n");
    s.into_bytes()
}

fn get(target: &str, extra: &[&str]) -> Vec<u8> {
    let line = format!("GET {target} HTTP/1.1");
    let host = format!("Host: {HOST}");
    let mut lines = vec![line.as_str(), host.as_str()];
    lines.extend_from_slice(extra);
    req(&lines)
}

fn ok_target() -> String {
    format!("/k/{}/staging-api/items", token())
}

fn written(r: &Response, head_only: bool) -> Vec<u8> {
    let mut p = Pipe::new(vec![]);
    write_response(&mut p, r, head_only).unwrap();
    p.written
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// The canonical request a head stands for: what a strict client would send for it.
fn canonical(h: &Head) -> Vec<u8> {
    let mut s = format!("{} {} HTTP/1.1\r\n", h.method.as_str(), h.target);
    for (n, v) in &h.headers {
        s.push_str(&format!("{n}: {v}\r\n"));
    }
    s.push_str("\r\n");
    s.into_bytes()
}

const REFUSALS: [Refusal; 12] = [
    Refusal::Slow,
    Refusal::HeadTooLarge,
    Refusal::Malformed,
    Refusal::Version,
    Refusal::Target,
    Refusal::NotForAgents,
    Refusal::Method,
    Refusal::Chunked,
    Refusal::Length,
    Refusal::TooLarge,
    Refusal::Expect,
    Refusal::NotText,
];

// ---- the request reader ----

#[test]
fn a_plain_get_is_read() {
    // curl 8's own bytes for `curl "$FERRUM_VAULT_URL/staging-api/items?x=1"`.
    let t = token();
    let bytes = format!(
        "GET /k/{t}/staging-api/items?x=1 HTTP/1.1\r\nHost: {HOST}\r\nUser-Agent: curl/8.5.0\r\nAccept: */*\r\n\r\n"
    );
    let mut p = Pipe::of(bytes.as_bytes());
    let h = read(&mut p).unwrap();
    assert_eq!(h.method, Method::Get);
    assert_eq!(h.target, format!("/k/{t}/staging-api/items?x=1"));
    let names: Vec<&str> = h.headers.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["host", "user-agent", "accept"]);
    assert_eq!(h.headers[1].1, "curl/8.5.0");
    assert_eq!(h.headers[2].1, "*/*");
    assert_eq!(h.content_length, 0);
    assert!(!h.expect_continue);
    assert_eq!(p.read_bytes, bytes.len(), "the head is read to its end and not one byte further");
    assert_eq!(p.unlimited_reads, 0, "every read had a deadline");
    let split = split_target(&h.target).unwrap();
    assert_eq!(split.token, t);
    assert_eq!(split.name, Some("staging-api"));
    assert_eq!(split.rest, Some("/items"));
    assert_eq!(split.raw_query, Some("x=1"));
    let now = p.now();
    assert_eq!(read_body(&mut p, &h, &now), Ok(None));
    assert!(p.written.is_empty());
}

#[test]
fn the_head_is_refused_over_16_kib_or_64_lines() {
    // Check 1: at most 16 KiB and 64 header lines (431); never a byte more is read.
    let at = |size: usize| {
        let base = get("/k/x", &["X-Pad: "]).len();
        let pad = "p".repeat(size - base);
        get("/k/x", &[&format!("X-Pad: {pad}")])
    };
    let exact = at(MAX_HEAD);
    assert_eq!(exact.len(), MAX_HEAD);
    let mut p = Pipe::of(&exact);
    assert!(read(&mut p).is_ok(), "a head of exactly 16 KiB is read");
    let over = at(MAX_HEAD + 1);
    let mut p = Pipe::of(&over);
    assert_eq!(read(&mut p), Err(Refusal::HeadTooLarge));
    assert_eq!(p.read_bytes, MAX_HEAD, "the 16 385th byte is never read");
    // An endless header: refused at the cap, not buffered.
    let mut endless = b"GET / HTTP/1.1\r\nX-Long: ".to_vec();
    endless.extend(std::iter::repeat_n(b'a', 1 << 20));
    let mut p = Pipe::of(&endless);
    assert_eq!(read(&mut p), Err(Refusal::HeadTooLarge));
    assert_eq!(p.read_bytes, MAX_HEAD);
    // 64 header lines (Host among them) are read; a 65th is refused at its first byte.
    let host = format!("Host: {HOST}");
    let filler: Vec<String> = (0..64).map(|i| format!("X-H{i}: v")).collect();
    let mut lines = vec!["GET /k/x HTTP/1.1", host.as_str()];
    lines.extend(filler.iter().take(63).map(String::as_str));
    let h = head_of(&req(&lines)).unwrap();
    assert_eq!(h.headers.len(), MAX_HEADERS);
    lines.push(filler[63].as_str());
    let bytes = req(&lines);
    let mut p = Pipe::of(&bytes);
    assert_eq!(read(&mut p), Err(Refusal::HeadTooLarge));
    let before_65th = bytes.len() - filler[63].len() - 4;
    assert_eq!(p.read_bytes, before_65th + 1, "refused at the first byte of the 65th line");
    assert_eq!(Refusal::HeadTooLarge.status(), 431);
}

#[test]
fn a_bare_lf_a_folded_line_a_nul_and_a_non_ascii_byte_are_malformed() {
    // Check 1: ASCII, lines end `\r\n`, no folded line, no NUL (400); and a head that
    // is not `name ":" OWS value OWS` lines after one request line.
    let host = format!("Host: {HOST}");
    let cases: Vec<Vec<u8>> = vec![
        format!("GET / HTTP/1.1\n{host}\r\n\r\n").into_bytes(),
        format!("GET / HTTP/1.1\r\n{host}\n\r\n").into_bytes(),
        format!("GET / HTTP/1.1\r\n{host}\r\n\n").into_bytes(),
        format!("GET / HTTP/1.1\r\n{host}\n\n").into_bytes(),
        format!("GET / HTTP/1.1\r\n{host}\rX: y\r\n\r\n").into_bytes(),
        format!("GET / HTTP/1.1\r\n{host}\r\n X-Folded: y\r\n\r\n").into_bytes(),
        format!("GET / HTTP/1.1\r\n{host}\r\n\tX-Folded: y\r\n\r\n").into_bytes(),
        format!("GET / HTTP/1.1\r\n{host}\r\nX-A: a\0b\r\n\r\n").into_bytes(),
        format!("GET / HTTP/1.1\r\n{host}\r\nX-A: caf\u{e9}\r\n\r\n").into_bytes(),
        format!("GET / HTTP/1.1\r\nHost : {HOST}\r\n\r\n").into_bytes(),
        format!("GET / HTTP/1.1\r\n{host}\r\nNo-Colon\r\n\r\n").into_bytes(),
        format!("GET / HTTP/1.1\r\n{host}\r\n: empty-name\r\n\r\n").into_bytes(),
        format!("GET / HTTP/1.1\r\n{host}\r\nX_Under: a\r\n\r\n").into_bytes(),
        format!("\r\nGET / HTTP/1.1\r\n{host}\r\n\r\n").into_bytes(),
        format!("G@T / HTTP/1.1\r\n{host}\r\n\r\n").into_bytes(),
    ];
    for bytes in &cases {
        assert_eq!(head_of(bytes), Err(Refusal::Malformed), "{:?}", text(bytes));
    }
    // A client that closes in the middle of the head: malformed, not a hang.
    let mut p = Pipe::new(vec![Step::Data(b"GET / HTTP/1.1\r\nHo".to_vec()), Step::Eof]);
    assert_eq!(read(&mut p), Err(Refusal::Malformed));
    // A broken connection is the same.
    let mut p = Pipe::new(vec![Step::Data(b"GET / HT".to_vec()), Step::Fail(io::ErrorKind::ConnectionReset)]);
    assert_eq!(read(&mut p), Err(Refusal::Malformed));
    assert_eq!(Refusal::Malformed.status(), 400);
}

#[test]
fn every_control_byte_in_the_head_is_refused() {
    // Check 1: no control byte at all (0x00-0x1F, tab included, and 0x7F; CR and LF only
    // as the `\r\n` line ends) and nothing outside ASCII (0x80-0xFF), at every position of
    // the request line and of a header line (400). 161 bytes at 8 positions.
    let host = format!("Host: {HOST}");
    type Line = fn(u8) -> Vec<u8>;
    let positions: [(&str, Line); 8] = [
        ("method", |b| [b"G".as_slice(), &[b], b"ET / HTTP/1.1"].concat()),
        ("target", |b| [b"GET /a".as_slice(), &[b], b"b HTTP/1.1"].concat()),
        ("version", |b| [b"GET / HTTP/1".as_slice(), &[b], b".1"].concat()),
        ("header name", |b| [b"GET / HTTP/1.1\r\nX-".as_slice(), &[b], b"A: v"].concat()),
        ("before the colon", |b| [b"GET / HTTP/1.1\r\nX-A".as_slice(), &[b], b": v"].concat()),
        ("value start", |b| [b"GET / HTTP/1.1\r\nX-A: ".as_slice(), &[b], b"v"].concat()),
        ("value middle", |b| [b"GET / HTTP/1.1\r\nX-A: v".as_slice(), &[b], b"w"].concat()),
        ("value end", |b| [b"GET / HTTP/1.1\r\nX-A: vw".as_slice(), &[b]].concat()),
    ];
    let bytes: Vec<u8> = (0x00..=0x1f).chain([0x7f]).chain(0x80..=0xff).collect();
    assert_eq!(bytes.len(), 161);
    for (place, line) in positions {
        for &b in &bytes {
            let head = [line(b).as_slice(), b"\r\n", host.as_bytes(), b"\r\n\r\n"].concat();
            assert_eq!(head_of(&head), Err(Refusal::Malformed), "byte {b:#04x} in the {place}");
        }
        // The same line with a visible byte there is not malformed (the position is fine).
        let head = [line(b'z').as_slice(), b"\r\n", host.as_bytes(), b"\r\n\r\n"].concat();
        assert_ne!(head_of(&head), Err(Refusal::Malformed), "{place}");
    }
}

#[test]
fn the_request_line_has_exactly_two_single_spaces() {
    // Check 1: `method SP target SP version`, one space each (400).
    let host = format!("Host: {HOST}");
    for line in [
        "GET  / HTTP/1.1",
        "GET /  HTTP/1.1",
        " GET / HTTP/1.1",
        "GET / HTTP/1.1 ",
        "GET\t/ HTTP/1.1",
        "GET /\tHTTP/1.1",
        "GET / HTTP/1.1 extra",
        "GET /a b HTTP/1.1",
        "GET /",
        "GET",
    ] {
        assert_eq!(head_of(&req(&[line, &host])), Err(Refusal::Malformed), "{line:?}");
    }
    assert!(head_of(&req(&["GET / HTTP/1.1", &host])).is_ok());
}

#[test]
fn only_http_1_1_is_read() {
    // Check 2: the version is exactly `HTTP/1.1` (505).
    let host = format!("Host: {HOST}");
    for version in ["HTTP/1.0", "HTTP/2.0", "HTTP/2", "http/1.1", "HTTP/1.1x", "HTTP/1.10", "HTTP/01.1", "HTTP/1.2"] {
        let bytes = format!("GET /k/x {version}\r\n{host}\r\n\r\n");
        assert_eq!(head_of(bytes.as_bytes()), Err(Refusal::Version), "{version}");
    }
    // The HTTP/2 connection preface: its first head is `PRI * HTTP/2.0`, refused on the version.
    let mut p = Pipe::of(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
    assert_eq!(read(&mut p), Err(Refusal::Version));
    assert_eq!(p.read_bytes, 18, "nothing after the preface's first head is read");
    // HTTP/1.1 followed by more text on the line: a third space is not a request line.
    assert_eq!(head_of(format!("GET /k/x HTTP/1.1 extra\r\n{host}\r\n\r\n").as_bytes()), Err(Refusal::Malformed));
    assert_eq!(Refusal::Version.status(), 505);
}

#[test]
fn an_absolute_url_or_an_authority_is_never_a_target() {
    // Check 3: origin-form only (400).
    let t = token();
    for line in [
        "GET http://evil.example/ HTTP/1.1".to_string(),
        format!("GET http://{HOST}/k/{t} HTTP/1.1"),
        "CONNECT evil.example:443 HTTP/1.1".to_string(),
        "OPTIONS * HTTP/1.1".to_string(),
        format!("GET k/{t} HTTP/1.1"),
        format!("GET /k/{t}#frag HTTP/1.1"),
    ] {
        let bytes = req(&[line.as_str(), &format!("Host: {HOST}")]);
        assert_eq!(head_of(&bytes), Err(Refusal::Target), "{line}");
    }
    assert_eq!(Refusal::Target.status(), 400);
}

#[test]
fn a_request_from_a_browser_is_refused() {
    // Check 4: no `Origin`, no `Sec-Fetch-*`, no `Access-Control-Request-*`, no
    // `Referer` (403, the fixed body), whatever the target holds. The reader looks no token up:
    // that the answer is the same for a known and an unknown token is another test's job.
    let t = token();
    let targets = [format!("/k/{t}/staging-api/items"), format!("/k/{}", "B".repeat(43)), format!("/k/{}", "B".repeat(42)), "/".to_string()];
    let browser = [
        "Origin: http://evil.example",
        "origin: null",
        "ORIGIN: http://127.0.0.1:49731",
        "Sec-Fetch-Site: cross-site",
        "Sec-Fetch-Mode: no-cors",
        "sec-fetch-dest: image",
        "Referer: http://evil.example/",
        "Access-Control-Request-Method: POST",
        "Access-Control-Request-Headers: x-a",
    ];
    for b in browser {
        for target in &targets {
            assert_eq!(head_of(&get(target, &[b])), Err(Refusal::NotForAgents), "{b}");
        }
        // Before the method (check 5) and the framing (check 7) too.
        let bytes = req(&[&format!("OPTIONS {} HTTP/1.1", targets[0]), &format!("Host: {HOST}"), b, "Transfer-Encoding: chunked"]);
        assert_eq!(head_of(&bytes), Err(Refusal::NotForAgents), "{b}");
    }
    let r = Refusal::NotForAgents.response();
    assert_eq!(r.status, 403);
    assert_eq!(r.body, br#"{"ferrum_error":{"code":"denied","message":"this address is for the agent's command-line tools only; use curl"}}"#);
}

#[test]
fn the_host_must_be_the_literal_address_and_port() {
    // Check 4: exactly one `Host`, equal to the listener's address (403).
    let line = format!("GET {} HTTP/1.1", ok_target());
    for host in [
        "Host: localhost:49731",
        "Host: 127.0.0.1",
        "Host: 127.0.0.1:49732",
        "Host: 127.0.0.1:497310",
        "Host: 127.0.0.1:4973",
        "Host: 127.0.0.1:49731.",
        "Host: x127.0.0.1:49731",
        "Host: [::1]:49731",
        "Host: evil.example",
        "Host: evil.example:49731",
        "Host:",
        "Host: 127.0.0.1:49731, evil.example",
    ] {
        assert_eq!(head_of(&req(&[&line, host])), Err(Refusal::NotForAgents), "{host}");
    }
    let host = format!("Host: {HOST}");
    assert_eq!(head_of(&req(&[&line, &host, &host])), Err(Refusal::NotForAgents), "two Host lines");
    assert_eq!(head_of(&req(&[&line, &host, "host: evil.example"])), Err(Refusal::NotForAgents), "two Host lines");
    assert_eq!(head_of(&req(&[&line, "Accept: */*"])), Err(Refusal::NotForAgents), "no Host");
    // The name is case-insensitive and OWS around the value is not part of it.
    for host in [format!("host: {HOST}"), format!("HOST:{HOST}"), format!("Host:  {HOST}  ")] {
        assert!(head_of(&req(&[&line, &host])).is_ok(), "{host}");
    }
    // The value is compared byte for byte (a relay's expected address could hold letters).
    let mut p = Pipe::of(&req(&[&line, "Host: LOCALHOST:49731"]));
    let now = p.now();
    assert_eq!(read_head(&mut p, &now, "localhost:49731"), Err(Refusal::NotForAgents));
    let mut p = Pipe::of(&req(&[&line, "Host: localhost:49731"]));
    let now = p.now();
    assert!(read_head(&mut p, &now, "localhost:49731").is_ok());
}

#[test]
fn options_connect_trace_and_unknown_methods_are_refused() {
    // Check 5: GET HEAD POST PUT PATCH DELETE only (405); methods are case-sensitive.
    for m in ["OPTIONS", "CONNECT", "TRACE", "PRI", "FOO", "GETS", "get", "Get", "PROPFIND", "M-SEARCH"] {
        let bytes = req(&[&format!("{m} {} HTTP/1.1", ok_target()), &format!("Host: {HOST}")]);
        assert_eq!(head_of(&bytes), Err(Refusal::Method), "{m}");
    }
    for (m, want) in [("GET", Method::Get), ("HEAD", Method::Head), ("POST", Method::Post), ("PUT", Method::Put), ("PATCH", Method::Patch), ("DELETE", Method::Delete)] {
        let bytes = req(&[&format!("{m} {} HTTP/1.1", ok_target()), &format!("Host: {HOST}")]);
        assert_eq!(head_of(&bytes).unwrap().method, want);
        assert_eq!(want.as_str(), m);
    }
    assert_eq!(Refusal::Method.status(), 405);
}

#[test]
fn transfer_encoding_is_refused_in_any_case_and_any_value() {
    // Check 7: no `Transfer-Encoding` (501, "send a Content-Length").
    for te in [
        "Transfer-Encoding: chunked",
        "transfer-encoding: identity",
        "TRANSFER-ENCODING: gzip, chunked",
        "Transfer-Encoding:",
        "Transfer-Encoding: chunked, identity",
    ] {
        for m in ["POST", "GET"] {
            let bytes = req(&[&format!("{m} {} HTTP/1.1", ok_target()), &format!("Host: {HOST}"), te]);
            assert_eq!(head_of(&bytes), Err(Refusal::Chunked), "{m} {te}");
            let bytes = req(&[&format!("{m} {} HTTP/1.1", ok_target()), &format!("Host: {HOST}"), "Content-Length: 5", te]);
            assert_eq!(head_of(&bytes), Err(Refusal::Chunked), "{m} {te} with a length");
        }
    }
    assert_eq!(Refusal::Chunked.status(), 501);
    assert!(text(&Refusal::Chunked.response().body).contains("send a Content-Length"));
}

#[test]
fn two_content_lengths_a_signed_or_spaced_one_and_one_over_1_mib_are_refused() {
    // Check 7: at most one `Content-Length`, digits only (400), at most 1 048 576 (413).
    let post = |cls: &[&str]| {
        let line = format!("POST {} HTTP/1.1", ok_target());
        let host = format!("Host: {HOST}");
        let mut lines = vec![line.as_str(), host.as_str()];
        lines.extend_from_slice(cls);
        head_of(&req(&lines))
    };
    for cls in [
        &["Content-Length: 5", "Content-Length: 5"][..],
        &["Content-Length: 5", "Content-Length: 6"],
        &["Content-Length: 6", "content-length: 5"],
        &["Content-Length: +5"],
        &["Content-Length: -1"],
        &["Content-Length: 5, 5"],
        &["Content-Length:  5 "],
        &["Content-Length: 5 "],
        &["Content-Length:  5"],
        &["Content-Length: 0x5"],
        &["Content-Length: 5.0"],
        &["Content-Length: 5e0"],
        &["Content-Length:"],
        &["Content-Length: "],
    ] {
        assert_eq!(post(cls), Err(Refusal::Length), "{cls:?}");
    }
    for cl in ["1048577", "2097152", "99999999999999999999999999999999", "18446744073709551616"] {
        assert_eq!(post(&[&format!("Content-Length: {cl}")]), Err(Refusal::TooLarge), "{cl}");
    }
    assert_eq!(post(&["Content-Length: 1048576"]).unwrap().content_length, MAX_BODY);
    assert_eq!(post(&["Content-Length: 5"]).unwrap().content_length, 5);
    assert_eq!(post(&["content-length:5"]).unwrap().content_length, 5);
    assert_eq!(post(&["Content-Length: 0005"]).unwrap().content_length, 5);
    assert_eq!(post(&[]).unwrap().content_length, 0, "no Content-Length: no body");
    assert_eq!(Refusal::Length.status(), 400);
    assert_eq!(Refusal::TooLarge.status(), 413);
}

#[test]
fn a_body_with_get_or_head_is_refused() {
    // Check 7: no body with GET / HEAD (400).
    let with = |m: &str, cl: &str| {
        head_of(&req(&[&format!("{m} {} HTTP/1.1", ok_target()), &format!("Host: {HOST}"), &format!("Content-Length: {cl}")]))
    };
    assert_eq!(with("GET", "1"), Err(Refusal::Length));
    assert_eq!(with("HEAD", "3"), Err(Refusal::Length));
    assert_eq!(with("GET", "0").unwrap().content_length, 0);
    assert_eq!(with("HEAD", "0").unwrap().content_length, 0);
    assert_eq!(with("DELETE", "2").unwrap().content_length, 2);
    assert_eq!(with("PATCH", "2").unwrap().content_length, 2);
}

#[test]
fn expect_100_continue_is_answered_and_any_other_expect_refused() {
    // Check 7: `Expect` absent or `100-continue`, answered `100 Continue` (else 417).
    let line = format!("POST {} HTTP/1.1", ok_target());
    let host = format!("Host: {HOST}");
    let mut bytes = req(&[&line, &host, "Content-Length: 5", "Expect: 100-continue"]);
    let head_len = bytes.len();
    bytes.extend_from_slice(b"hello");
    let mut p = Pipe::of(&bytes);
    let h = read(&mut p).unwrap();
    assert!(h.expect_continue);
    assert!(p.written.is_empty(), "nothing is written while the head is read");
    let now = p.now();
    assert_eq!(read_body(&mut p, &h, &now), Ok(Some("hello".to_string())));
    assert_eq!(p.written, b"HTTP/1.1 100 Continue\r\n\r\n");
    assert_eq!(p.read_at_first_write, Some(head_len), "100 Continue is sent before the body is read");
    // Without Expect nothing is written before the body.
    let mut bytes = req(&[&line, &host, "Content-Length: 5"]);
    bytes.extend_from_slice(b"hello");
    let mut p = Pipe::of(&bytes);
    let h = read(&mut p).unwrap();
    assert!(!h.expect_continue);
    let now = p.now();
    assert_eq!(read_body(&mut p, &h, &now), Ok(Some("hello".to_string())));
    assert!(p.written.is_empty());
    // Expect with no body: nothing to continue, nothing written.
    let mut p = Pipe::of(&req(&[&line, &host, "Expect: 100-continue"]));
    let h = read(&mut p).unwrap();
    let now = p.now();
    assert_eq!(read_body(&mut p, &h, &now), Ok(None));
    assert!(p.written.is_empty());
    for e in [&["Expect: 200-ok"][..], &["Expect: 100-continue, x"], &["Expect:"], &["Expect: 100-Continue"], &["Expect: 100-continue", "Expect: 100-continue"]] {
        let mut lines = vec![line.as_str(), host.as_str(), "Content-Length: 5"];
        lines.extend_from_slice(e);
        assert_eq!(head_of(&req(&lines)), Err(Refusal::Expect), "{e:?}");
    }
    assert_eq!(Refusal::Expect.status(), 417);
}

#[test]
fn a_slow_head_and_a_slow_body_end_at_their_deadlines() {
    // Check 1 (5 s for the head, 408) and check 7 (30 s for the body, 408). The pipe
    // reports time passing; every read is given the time left, recomputed before it.
    let bytes = get(&ok_target(), &[]);
    // A silent client.
    let mut p = Pipe::new(vec![]);
    assert_eq!(read(&mut p), Err(Refusal::Slow));
    assert_eq!(p.elapsed(), Duration::from_secs(HEAD_SECS));
    // A client that drips one byte every 900 ms: each read is in time, the head is not.
    let mut steps = Vec::new();
    for b in &bytes {
        steps.push(Step::Wait(Duration::from_millis(900)));
        steps.push(Step::Data(vec![*b]));
    }
    let mut p = Pipe::new(steps);
    assert_eq!(read(&mut p), Err(Refusal::Slow));
    assert!(p.elapsed() <= Duration::from_secs(HEAD_SECS), "{:?}", p.elapsed());
    assert!(p.read_bytes < bytes.len());
    for w in p.limits.windows(2) {
        let (t0, l0) = w[0];
        let (t1, l1) = w[1];
        assert_eq!(l0.unwrap() - l1.unwrap(), t1 - t0, "the time left is recomputed before each read");
    }
    // A head that arrives in two halves at 4.9 s is in time.
    let (a, b) = bytes.split_at(10);
    let mut p = Pipe::new(vec![Step::Data(a.to_vec()), Step::Wait(Duration::from_millis(4900)), Step::Data(b.to_vec())]);
    assert!(read(&mut p).is_ok());
    assert_eq!(p.unlimited_reads, 0);

    // The body: 30 s from the start of `read_body`, whatever the head took.
    let line = format!("POST {} HTTP/1.1", ok_target());
    let host = format!("Host: {HOST}");
    let head = req(&[&line, &host, "Content-Length: 9"]);
    let gap = Duration::from_secs(9);
    let in_time = vec![
        Step::Data(head.clone()),
        Step::Wait(gap),
        Step::Data(b"abc".to_vec()),
        Step::Wait(gap),
        Step::Data(b"def".to_vec()),
        Step::Wait(gap),
        Step::Data(b"ghi".to_vec()),
    ];
    let mut p = Pipe::new(in_time);
    let h = read(&mut p).unwrap();
    let now = p.now();
    assert_eq!(read_body(&mut p, &h, &now), Ok(Some("abcdefghi".to_string())));
    assert_eq!(p.unlimited_reads, 0, "every body read had its own deadline");
    let late = vec![
        Step::Data(head.clone()),
        Step::Wait(gap),
        Step::Data(b"abc".to_vec()),
        Step::Wait(gap),
        Step::Data(b"def".to_vec()),
        Step::Wait(Duration::from_secs(13)),
        Step::Data(b"ghi".to_vec()),
    ];
    let mut p = Pipe::new(late);
    let h = read(&mut p).unwrap();
    let body_start = p.clock.get();
    let now = p.now();
    assert_eq!(read_body(&mut p, &h, &now), Err(Refusal::Slow));
    assert_eq!(p.clock.get() - body_start, Duration::from_secs(BODY_SECS));
    // A body that drips one byte a second, each read in time: ends at 30 s.
    let mut steps = vec![Step::Data(req(&[&line, &host, "Content-Length: 100"]))];
    for _ in 0..100 {
        steps.push(Step::Wait(Duration::from_secs(1)));
        steps.push(Step::Data(b"x".to_vec()));
    }
    let mut p = Pipe::new(steps);
    let h = read(&mut p).unwrap();
    let body_start = p.clock.get();
    let now = p.now();
    assert_eq!(read_body(&mut p, &h, &now), Err(Refusal::Slow));
    assert!(p.clock.get() - body_start <= Duration::from_secs(BODY_SECS));
    assert_eq!(Refusal::Slow.status(), 408);
}

#[test]
fn a_body_that_is_not_utf_8_is_refused() {
    // Check 7: the body is valid UTF-8 (415, "only text bodies can be sent").
    let line = format!("POST {} HTTP/1.1", ok_target());
    let host = format!("Host: {HOST}");
    let body_of = |body: &[u8], cl: usize| {
        let mut bytes = req(&[&line, &host, &format!("Content-Length: {cl}")]);
        bytes.extend_from_slice(body);
        let mut p = Pipe::new(vec![Step::Data(bytes), Step::Eof]);
        let h = read(&mut p).unwrap();
        let now = p.now();
        read_body(&mut p, &h, &now)
    };
    assert_eq!(body_of(&[0xff, 0xfe], 2), Err(Refusal::NotText));
    assert_eq!(body_of("é".as_bytes().get(..1).unwrap(), 1), Err(Refusal::NotText));
    assert_eq!(body_of(b"a\0b", 3), Ok(Some("a\0b".to_string())), "NUL is UTF-8: the body is text, not a head");
    assert_eq!(body_of("héllo".as_bytes(), 6), Ok(Some("héllo".to_string())));
    assert_eq!(body_of(b"abc", 5), Err(Refusal::Malformed), "the client closed before the body was whole");
    assert_eq!(Refusal::NotText.status(), 415);
    assert!(text(&Refusal::NotText.response().body).contains("only text bodies can be sent"));
}

#[test]
fn the_target_splits_into_token_name_rest_and_query() {
    let t = token();
    let long = format!("a{}", "b".repeat(31));
    type Split<'a> = Option<(Option<&'a str>, Option<&'a str>, Option<&'a str>)>;
    let cases: Vec<(String, Split)> = vec![
        (format!("/k/{t}"), Some((None, None, None))),
        (format!("/k/{t}?a=1"), Some((None, None, Some("a=1")))),
        (format!("/k/{t}/"), Some((None, None, None))),
        (format!("/k/{t}/?a=1"), Some((None, None, Some("a=1")))),
        (format!("/k/{t}//"), None),
        (format!("/k/{t}/?"), Some((None, None, Some("")))),
        (format!("/k/{t}/a"), Some((Some("a"), None, None))),
        (format!("/k/{t}/a/"), Some((Some("a"), Some("/"), None))),
        (format!("/k/{t}/a/b%2Fc?x=1"), Some((Some("a"), Some("/b%2Fc"), Some("x=1")))),
        (format!("/k/{t}/staging-api/jobs/runs?changed_since=2026-11-01&limit=10"), Some((Some("staging-api"), Some("/jobs/runs"), Some("changed_since=2026-11-01&limit=10")))),
        (format!("/k/{t}/a/../b"), Some((Some("a"), Some("/../b"), None))),
        (format!("/k/{t}/a//b"), Some((Some("a"), Some("//b"), None))),
        (format!("/k/{t}/a?"), Some((Some("a"), None, Some("")))),
        (format!("/k/{t}/a?x?y"), Some((Some("a"), None, Some("x?y")))),
        (format!("/k/{t}/{long}"), Some((Some(long.as_str()), None, None))),
        (format!("/k/{t}/{long}b"), None),
        (format!("/k/{t}/1a"), None),
        (format!("/k/{t}/-a"), None),
        (format!("/k/{t}/a_b"), None),
        (format!("/k/{t}/A"), None),
        (format!("/k/{t}/a%2Fb"), None),
        (format!("/k/{t}//a"), None),
        (format!("/k/{}", &t[..42]), None),
        (format!("/k/{t}A"), None),
        (format!("/k/{}=", &t[..42]), None),
        (format!("/k/{}+", &t[..42]), None),
        (format!("/k/{}/", &t[..42]), None),
        (format!("/K/{t}"), None),
        (format!("//k/{t}"), None),
        (format!("/k//{t}"), None),
        ("/k/".to_string(), None),
        ("/".to_string(), None),
        (String::new(), None),
    ];
    for (target, want) in &cases {
        let got = split_target(target);
        match (got, want) {
            (None, None) => {}
            (Some(g), Some((name, rest, query))) => {
                assert_eq!(g.token, t, "{target}");
                assert_eq!((g.name, g.rest, g.raw_query), (*name, *rest, *query), "{target}");
            }
            (g, w) => panic!("{target}: got {g:?}, want {w:?}"),
        }
    }
    // Every base64url character is a token character.
    let all = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnop-_0123456789";
    assert!(split_target(&format!("/k/{}", &all[..43])).is_some());
    assert!(split_target(&format!("/k/{}", &all[11..54])).is_some());
}

/// `GET /k/<token>/` is the list address, exactly as `/k/<token>`
/// (the note's "the variable's address alone", and the check list's `"$FERRUM_VAULT_URL/"`);
/// `/k/<token>/<name>/` stays what it was: a `fetch` of the path `/`, not a describe. Nothing
/// else is loosened: an empty name before more path, a second slash, a short token still fail.
#[test]
fn a_trailing_slash_after_the_token_is_the_list_address() {
    use ferrum_vault::endpoint::translate::to_call;
    use ferrum_vault::hub::ToolCall;
    let t = token();
    let call = |target: &str| {
        let g = split_target(target).unwrap_or_else(|| panic!("{target}"));
        to_call(Method::Get, g.name, g.rest, g.raw_query, &[], None)
    };
    for target in [format!("/k/{t}"), format!("/k/{t}/")] {
        assert!(matches!(call(&target), Ok(ToolCall::List(_))), "{target}");
    }
    assert!(matches!(call(&format!("/k/{t}/staging-api")), Ok(ToolCall::Describe(_))));
    match call(&format!("/k/{t}/staging-api/")) {
        Ok(ToolCall::Fetch(f)) => assert_eq!((f.connection.as_str(), f.request.path.as_str()), ("staging-api", "/")),
        other => panic!("a fetch of `/`: {other:?}"),
    }
    // the list address takes no query, with or without the slash
    assert!(call(&format!("/k/{t}/?a=1")).is_err());
    for refused in [format!("/k/{t}//"), format!("/k/{t}//a"), format!("/k/{t}///"), format!("/k/{}/", &t[..42]), format!("/k/{t}/A/")] {
        assert!(split_target(&refused).is_none(), "{refused}");
    }
}

#[test]
fn every_response_closes_and_has_no_cors_header() {
    // Every response carries `Connection: close`, `Cache-Control: no-store`,
    // `X-Content-Type-Options: nosniff` and a `Content-Length`, never `Access-Control-*`.
    let mut responses: Vec<Response> = REFUSALS.iter().map(|r| r.response()).collect();
    responses.push(Response {
        status: 200,
        content_type: Some("application/json".to_string()),
        extra: vec![
            ("Access-Control-Allow-Origin", "*".to_string()),
            ("access-control-allow-credentials", "true".to_string()),
            ("Connection", "keep-alive".to_string()),
            ("Content-Length", "0".to_string()),
            ("Transfer-Encoding", "chunked".to_string()),
            ("Cache-Control", "max-age=3600".to_string()),
            ("Content-Type", "text/html".to_string()),
            ("X-Content-Type-Options", "none".to_string()),
            ("Ferrum-Vault", "response".to_string()),
        ],
        body: b"{\"a\":1}".to_vec(),
    });
    responses.push(Response { status: 204, content_type: None, extra: vec![], body: vec![] });
    for r in &responses {
        for head_only in [false, true] {
            let out = written(r, head_only);
            let s = text(&out);
            let (head, body) = s.split_once("\r\n\r\n").unwrap();
            let mut lines = head.split("\r\n");
            let status_line = lines.next().unwrap();
            assert!(status_line.starts_with(&format!("HTTP/1.1 {} ", r.status)), "{status_line}");
            let headers: Vec<(String, String)> = lines
                .map(|l| {
                    let (n, v) = l.split_once(": ").unwrap();
                    (n.to_ascii_lowercase(), v.to_string())
                })
                .collect();
            let one = |n: &str| {
                let v: Vec<&String> = headers.iter().filter(|(k, _)| k == n).map(|(_, v)| v).collect();
                assert_eq!(v.len(), 1, "{n} in {s}");
                v[0].clone()
            };
            assert_eq!(one("connection"), "close");
            assert_eq!(one("cache-control"), "no-store");
            assert_eq!(one("x-content-type-options"), "nosniff");
            assert_eq!(one("content-length"), r.body.len().to_string());
            assert!(headers.iter().all(|(n, _)| !n.starts_with("access-control-") && n != "transfer-encoding"), "{s}");
            assert!(headers.iter().all(|(n, _)| n != "server"), "{s}");
            if let Some(ct) = &r.content_type {
                assert_eq!(&one("content-type"), ct);
            } else {
                assert!(headers.iter().all(|(n, _)| n != "content-type"), "{s}");
            }
            if head_only {
                assert!(body.is_empty(), "a HEAD answer has no body");
            } else {
                assert_eq!(body.as_bytes(), r.body.as_slice());
            }
        }
    }
    let ferrum = text(&written(&responses[12], false));
    assert!(ferrum.contains("\r\nFerrum-Vault: response\r\n"));
    // Every refusal says it is Ferrum's.
    for r in REFUSALS {
        let r = r.response();
        assert_eq!(r.content_type.as_deref(), Some("application/json"));
        assert_eq!(r.extra, vec![("Ferrum-Vault", "refused".to_string())]);
    }
    // A status a final answer cannot have is never written.
    for status in [0, 99, 100, 101, 199, 600, 1000, u16::MAX] {
        let mut p = Pipe::new(vec![]);
        let r = Response { status, content_type: None, extra: vec![], body: vec![] };
        assert!(write_response(&mut p, &r, false).is_err(), "{status}");
        assert!(p.written.is_empty(), "{status}");
    }
}

#[test]
fn a_response_header_value_with_a_line_break_is_never_written() {
    let bad = [
        "a\r\nSet-Cookie: x=1",
        "a\nSet-Cookie: x=1",
        "a\rb",
        "a\0b",
        "a\tb",
        "caf\u{e9}",
        "a\x7f",
        "\r\n\r\n<html>",
    ];
    for v in bad {
        let r = Response {
            status: 200,
            content_type: Some(v.to_string()),
            extra: vec![("X-Note", v.to_string()), ("Ferrum-Vault", "response".to_string())],
            body: b"ok".to_vec(),
        };
        let s = text(&written(&r, false));
        assert!(!s.contains("Set-Cookie") && !s.contains("<html>"), "{v:?}: {s:?}");
        assert!(!s.contains("X-Note") && !s.contains("\r\nContent-Type:"), "a bad value is dropped with its name: {v:?}: {s:?}");
        assert!(s.contains("\r\nFerrum-Vault: response\r\n"), "the good header is kept: {s:?}");
        let (head, body) = s.split_once("\r\n\r\n").unwrap();
        assert_eq!(body, "ok");
        assert!(head.split("\r\n").all(|l| l.bytes().all(|b| (0x20..0x7f).contains(&b))), "{s:?}");
    }
    // A name that is not a token is dropped too.
    for name in ["X Note", "X:Note", "X\r\nNote", "", "Caf\u{e9}"] {
        let r = Response { status: 200, content_type: None, extra: vec![(name, "v".to_string())], body: vec![] };
        let s = text(&written(&r, false));
        assert_eq!(s.matches("\r\n").count(), 6, "{name:?}: {s:?}");
    }
    // A plain value is written as given.
    let r = Response { status: 200, content_type: Some("text/plain; charset=utf-8".to_string()), extra: vec![("Ferrum-Masked", "3".to_string())], body: vec![] };
    let s = text(&written(&r, false));
    assert!(s.contains("\r\nContent-Type: text/plain; charset=utf-8\r\n") && s.contains("\r\nFerrum-Masked: 3\r\n"), "{s}");
}

// ---- the order of the checks, the fixed bodies, the leak oracle, the fuzz ----

#[test]
fn the_checks_run_in_the_contract_s_order() {
    // When two things are wrong, the earlier check answers.
    let t = ok_target();
    let host = format!("Host: {HOST}");
    let cases: Vec<(Vec<u8>, Refusal)> = vec![
        // 1 before 2: a malformed header in an HTTP/1.0 head.
        (format!("GET {t} HTTP/1.0\r\nBad Name: x\r\n\r\n").into_bytes(), Refusal::Malformed),
        (format!("GET {t} HTTP/1.0\n\n").into_bytes(), Refusal::Malformed),
        // 2 before 3: an absolute URL in an HTTP/1.0 request.
        (req(&["GET http://evil.example/ HTTP/1.0", &host]), Refusal::Version),
        // 3 before 4: an absolute URL with a browser's Origin and a wrong Host.
        (req(&["GET http://evil.example/ HTTP/1.1", "Host: evil.example", "Origin: http://evil.example"]), Refusal::Target),
        (req(&["CONNECT evil.example:443 HTTP/1.1", "Host: evil.example:443"]), Refusal::Target),
        // 4 before 5: a browser's preflight.
        (req(&[&format!("OPTIONS {t} HTTP/1.1"), &host, "Origin: http://evil.example", "Access-Control-Request-Method: POST"]), Refusal::NotForAgents),
        (req(&[&format!("TRACE {t} HTTP/1.1"), "Host: evil.example"]), Refusal::NotForAgents),
        // 5 before 7: an unknown method with chunked framing.
        (req(&[&format!("FOO {t} HTTP/1.1"), &host, "Transfer-Encoding: chunked"]), Refusal::Method),
        // 7, in its own order: Transfer-Encoding, then the length, its size, GET/HEAD, Expect.
        (req(&[&format!("POST {t} HTTP/1.1"), &host, "Content-Length: 5", "Content-Length: 6", "Transfer-Encoding: chunked"]), Refusal::Chunked),
        (req(&[&format!("POST {t} HTTP/1.1"), &host, "Content-Length: +5", "Expect: nope"]), Refusal::Length),
        (req(&[&format!("GET {t} HTTP/1.1"), &host, "Content-Length: 2000000"]), Refusal::TooLarge),
        (req(&[&format!("POST {t} HTTP/1.1"), &host, "Content-Length: 2000000", "Expect: nope"]), Refusal::TooLarge),
        (req(&[&format!("GET {t} HTTP/1.1"), &host, "Content-Length: 5", "Expect: nope"]), Refusal::Length),
        // The cap of check 1 before anything the head says.
        ([b"GET http://evil.example/ HTTP/1.0\r\nOrigin: x\r\nX: ".as_slice(), &vec![b'a'; MAX_HEAD]].concat(), Refusal::HeadTooLarge),
    ];
    for (bytes, want) in &cases {
        let shown: String = text(bytes).chars().take(120).collect();
        assert_eq!(head_of(bytes), Err(*want), "{shown:?}");
    }
}

#[test]
fn every_refusal_has_its_status_and_fixed_body() {
    let table: [(Refusal, u16, &str); 12] = [
        (Refusal::Slow, 408, r#"{"ferrum_error":{"code":"timeout","message":"the request did not arrive in time; nothing was sent"}}"#),
        (Refusal::HeadTooLarge, 431, r#"{"ferrum_error":{"code":"too_large","message":"the request head is over 16 KiB or 64 header lines; nothing was sent"}}"#),
        (Refusal::Malformed, 400, r#"{"ferrum_error":{"code":"bad_request","message":"the request is not strict HTTP/1.1; nothing was sent"}}"#),
        (Refusal::Version, 505, r#"{"ferrum_error":{"code":"bad_request","message":"only HTTP/1.1 is served here; nothing was sent"}}"#),
        (Refusal::Target, 400, r#"{"ferrum_error":{"code":"bad_request","message":"the address must be a path that starts with /; nothing was sent"}}"#),
        (Refusal::NotForAgents, 403, r#"{"ferrum_error":{"code":"denied","message":"this address is for the agent's command-line tools only; use curl"}}"#),
        (Refusal::Method, 405, r#"{"ferrum_error":{"code":"not_allowed","message":"only GET, HEAD, POST, PUT, PATCH and DELETE are served; nothing was sent"}}"#),
        (Refusal::Chunked, 501, r#"{"ferrum_error":{"code":"bad_request","message":"send a Content-Length"}}"#),
        (Refusal::Length, 400, r#"{"ferrum_error":{"code":"bad_request","message":"the Content-Length must be one plain number, and a GET or HEAD has no body; nothing was sent"}}"#),
        (Refusal::TooLarge, 413, r#"{"ferrum_error":{"code":"too_large","message":"the body is over 1 MiB; nothing was sent"}}"#),
        (Refusal::Expect, 417, r#"{"ferrum_error":{"code":"bad_request","message":"only Expect: 100-continue is understood; nothing was sent"}}"#),
        (Refusal::NotText, 415, r#"{"ferrum_error":{"code":"unsupported_encoding","message":"only text bodies can be sent"}}"#),
    ];
    for (r, status, body) in table {
        assert_eq!(r.status(), status, "{r:?}");
        let resp = r.response();
        assert_eq!(resp.status, status, "{r:?}");
        assert_eq!(resp.body, body.as_bytes(), "{r:?}");
        let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert!(v["ferrum_error"]["code"].is_string() && v["ferrum_error"]["message"].is_string());
    }
}

#[test]
fn no_part_of_the_request_is_in_a_refusal_or_a_debug_output() {
    // The token is a secret of the chat: the reader never puts the target, a header value or
    // the body in what it returns other than the `Head` itself, and `Head`'s `Debug` hides them.
    let t = token();
    let line = format!("POST /k/{t}/{CANARY}/{CANARY}?{CANARY}=1 HTTP/1.1");
    let host = format!("Host: {HOST}");
    let canary_header = format!("X-{CANARY}: {CANARY}");
    let mut bytes = req(&[&line, &host, &canary_header, "Content-Length: 9"]);
    bytes.extend_from_slice(CANARY.as_bytes());
    let mut p = Pipe::of(&bytes);
    let h = read(&mut p).unwrap();
    let shown = format!("{h:?} {h:#?}");
    assert!(!shown.contains(CANARY), "{shown}");
    let split = split_target(&h.target).unwrap();
    assert_eq!(split.name, Some(CANARY), "the name holds the canary");
    let shown = format!("{split:?} {split:#?}");
    assert!(!shown.contains(CANARY), "{shown}");
    let now = p.now();
    let body = read_body(&mut p, &h, &now).unwrap().unwrap();
    assert_eq!(body, CANARY);
    // Every refusal of a request full of the canary.
    let faults = [
        format!("POST /k/{t}/{CANARY} HTTP/1.0\r\n{host}\r\nX-A: {CANARY}\r\n\r\n"),
        format!("POST http://{CANARY}/ HTTP/1.1\r\n{host}\r\n\r\n"),
        format!("POST /k/{t}/{CANARY} HTTP/1.1\r\nHost: {CANARY}\r\n\r\n"),
        format!("POST /k/{t}/{CANARY} HTTP/1.1\r\n{host}\r\nOrigin: {CANARY}\r\n\r\n"),
        format!("{} /k/{t} HTTP/1.1\r\n{host}\r\n\r\n", CANARY.to_ascii_uppercase()),
        format!("POST /k/{t}/{CANARY} HTTP/1.1\r\n{host}\r\nTransfer-Encoding: {CANARY}\r\n\r\n"),
        format!("POST /k/{t}/{CANARY} HTTP/1.1\r\n{host}\r\nContent-Length: {CANARY}\r\n\r\n"),
        format!("POST /k/{t}/{CANARY} HTTP/1.1\r\n{host}\r\nExpect: {CANARY}\r\n\r\n"),
        format!("POST /k/{t}/{CANARY} HTTP/1.1\r\n{host}\r\nX-A: {CANARY}\0\r\n\r\n"),
        format!("POST /k/{t}/{CANARY} HTTP/1.1\r\n{host}\r\nX-A: {CANARY}"),
    ];
    for f in &faults {
        let r = head_of(f.as_bytes()).unwrap_err();
        let out = text(&written(&r.response(), false));
        assert!(!out.contains(CANARY) && !out.contains(&t), "{r:?}");
        let shown = format!("{r:?} {:?}", r.response());
        assert!(!shown.contains(CANARY), "{shown}");
    }
    let mut bytes = req(&[&line, &host, "Content-Length: 10"]);
    bytes.extend_from_slice(CANARY.as_bytes());
    bytes.push(0xff);
    let mut p = Pipe::of(&bytes);
    let h = read(&mut p).unwrap();
    let now = p.now();
    let r = read_body(&mut p, &h, &now).unwrap_err();
    assert_eq!(r, Refusal::NotText);
    assert!(!text(&written(&r.response(), false)).contains(CANARY));
}

#[test]
fn one_request_per_connection_and_nothing_after_the_body_is_read() {
    // No smuggling: the head is read up to its blank line, the body to exactly its length,
    // and a second request behind them is never taken.
    let line = format!("POST {} HTTP/1.1", ok_target());
    let host = format!("Host: {HOST}");
    let first = req(&[&line, &host, "Content-Length: 4"]);
    let second = get(&ok_target(), &[]);
    let bytes = [first.as_slice(), b"abcd", second.as_slice()].concat();
    let mut p = Pipe::of(&bytes);
    let h = read(&mut p).unwrap();
    assert_eq!(p.read_bytes, first.len());
    let now = p.now();
    assert_eq!(read_body(&mut p, &h, &now), Ok(Some("abcd".to_string())));
    assert_eq!(p.read_bytes, first.len() + 4);
    // A GET with a pipelined request behind it: the head ends at its blank line.
    let bytes = [second.as_slice(), second.as_slice()].concat();
    let mut p = Pipe::of(&bytes);
    let h = read(&mut p).unwrap();
    assert_eq!(p.read_bytes, second.len());
    let now = p.now();
    assert_eq!(read_body(&mut p, &h, &now), Ok(None));
    assert_eq!(p.read_bytes, second.len());
    // A client that hands out many bytes per read still gets no more taken than the body.
    let bytes = [first.as_slice(), b"abcd", &vec![b'z'; 100_000]].concat();
    let mut p = Pipe::of(&bytes);
    let h = read(&mut p).unwrap();
    let now = p.now();
    assert_eq!(read_body(&mut p, &h, &now), Ok(Some("abcd".to_string())));
    assert_eq!(p.read_bytes, first.len() + 4);
    // A body of 1 MiB arrives whole.
    let first = req(&[&line, &host, &format!("Content-Length: {MAX_BODY}")]);
    let bytes = [first.as_slice(), &vec![b'q'; MAX_BODY], b"tail"].concat();
    let mut p = Pipe::of(&bytes);
    let h = read(&mut p).unwrap();
    let now = p.now();
    assert_eq!(read_body(&mut p, &h, &now).unwrap().unwrap().len(), MAX_BODY);
    assert_eq!(p.read_bytes, first.len() + MAX_BODY);
}

/// A fixed-seed generator (xorshift64*): the fuzz test is the same on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len())]
    }
}

#[test]
fn random_and_mutated_heads_never_panic_overrun_or_outlive_the_deadline() {
    // 6 000 heads (about 400 accepted, every refusal of the head reached): well-formed ones built from parts, then mutated (bytes flipped, inserted,
    // removed, lines doubled, the head cut), handed out in random pieces with random pauses.
    // For each: no panic; never more than 16 KiB read for the head, nor more than the body's
    // length after it; every read had a fresh deadline no longer than the time left; the
    // reader returns by the deadline; an accepted head re-serialises to a canonical request
    // that reads back to the same head; nothing of the request is in a refusal.
    let t = token();
    let methods = ["GET", "GET", "HEAD", "POST", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "get", "CONNECT"];
    let targets = [
        format!("/k/{t}"),
        format!("/k/{t}/staging-api"),
        format!("/k/{t}/staging-api/items?x=1&{CANARY}=2"),
        format!("/k/{t}/a/{CANARY}/b%2F"),
        format!("/k/{t}/a/"),
        "/".to_string(),
        "*".to_string(),
        "http://evil.example/".to_string(),
    ];
    let versions = ["HTTP/1.1", "HTTP/1.1", "HTTP/1.1", "HTTP/1.1", "HTTP/1.1", "HTTP/1.0", "HTTP/2.0"];
    let header_pool = [
        format!("Host: {HOST}"),
        "User-Agent: curl/8.5.0".to_string(),
        "User-Agent: curl/8.5.0".to_string(),
        "Accept: */*".to_string(),
        "Accept: application/json".to_string(),
        format!("X-Trace: {CANARY} a b:c"),
        "Accept: */*".to_string(),
        format!("Authorization: Bearer {CANARY}"),
        format!("X-{CANARY}: {CANARY}"),
        "Content-Length: 3".to_string(),
        "Content-Length: 0".to_string(),
        "Content-Length: 2000000".to_string(),
        "Content-Type: application/json".to_string(),
        "Expect: 100-continue".to_string(),
        "Transfer-Encoding: chunked".to_string(),
        "Origin: http://evil.example".to_string(),
        "Connection: keep-alive".to_string(),
    ];
    let noise: &[u8] = b"\r\n \t:\0\x7f\x80\xff/?#%Aa0-";
    let mut rng = Rng(0x5eed_1234_abcd_0001);
    let mut accepted = 0;
    let mut refused = std::collections::BTreeMap::new();
    for case in 0..6000 {
        let mut lines = vec![format!("{} {} {}", rng.pick(&methods), rng.pick(&targets), rng.pick(&versions))];
        if rng.below(10) != 0 {
            lines.push(format!("Host: {HOST}"));
        }
        for _ in 0..rng.below(8) {
            lines.push(rng.pick(&header_pool).clone());
        }
        let mut bytes = lines.join("\r\n").into_bytes();
        bytes.extend_from_slice(b"\r\n\r\n");
        let mutations = if case % 3 == 0 { 0 } else { 1 + rng.below(4) };
        for _ in 0..mutations {
            let at = rng.below(bytes.len() + 1);
            match rng.below(6) {
                0 if at < bytes.len() => bytes[at] = *rng.pick(noise),
                1 => bytes.insert(at, *rng.pick(noise)),
                2 if at < bytes.len() => {
                    bytes.remove(at);
                }
                3 => bytes.truncate(at),
                4 => {
                    let extra = vec![b'x'; rng.below(3 * MAX_HEAD)];
                    bytes.splice(at..at, extra);
                }
                _ => {
                    let line = format!("X-Dup: {}\r\n", "v".repeat(rng.below(40)));
                    for _ in 0..rng.below(80) {
                        let at = bytes.len().min(at);
                        bytes.splice(at..at, line.bytes());
                    }
                }
            }
        }
        // Body bytes behind the head, and pieces with pauses.
        let tail = b"abcdefgh";
        let mut steps = Vec::new();
        let all = [bytes.as_slice(), tail].concat();
        let mut i = 0;
        while i < all.len() {
            let n = 1 + rng.below(64);
            let end = all.len().min(i + n);
            if rng.below(25) == 0 {
                steps.push(Step::Wait(Duration::from_millis(rng.below(3000) as u64)));
            }
            steps.push(Step::Data(all[i..end].to_vec()));
            i = end;
        }
        if rng.below(2) == 0 {
            steps.push(Step::Eof);
        }
        let mut p = Pipe::new(steps);
        p.max_chunk = 1 + rng.below(4096);
        let r = read(&mut p);
        assert!(p.read_bytes <= MAX_HEAD, "case {case}: {} bytes read for a head", p.read_bytes);
        assert!(p.elapsed() <= Duration::from_secs(HEAD_SECS), "case {case}: {:?}", p.elapsed());
        assert_eq!(p.unlimited_reads, 0, "case {case}: a read without a deadline");
        for (at, l) in &p.limits {
            let l = l.expect("a deadline");
            assert!(*at + l <= p.start + Duration::from_secs(HEAD_SECS), "case {case}: a deadline past the head's");
        }
        match r {
            Ok(h) => {
                accepted += 1;
                let head_read = p.read_bytes;
                let canon = canonical(&h);
                assert!(canon.len() <= MAX_HEAD, "case {case}");
                let again = head_of(&canon).unwrap_or_else(|e| panic!("case {case}: the canonical form is refused: {e:?}"));
                assert_eq!(again, h, "case {case}");
                assert_eq!(canonical(&again), canon, "case {case}");
                assert!(h.headers.iter().all(|(n, _)| n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')));
                let body_start = p.clock.get();
                let now = p.now();
                let b = read_body(&mut p, &h, &now);
                assert!(p.read_bytes <= head_read + h.content_length, "case {case}: read past the body");
                assert!(p.clock.get() - body_start <= Duration::from_secs(BODY_SECS));
                assert_eq!(p.unlimited_reads, 0, "case {case}: a body read without a deadline");
                if let Err(e) = b {
                    assert!(!text(&written(&e.response(), false)).contains(CANARY));
                }
            }
            Err(e) => {
                *refused.entry(format!("{e:?}")).or_insert(0) += 1;
                let out = text(&written(&e.response(), false));
                assert!(!out.contains(CANARY), "case {case}: {e:?}");
                assert!(!format!("{e:?}").contains(CANARY));
            }
        }
    }
    eprintln!("fuzz: {accepted} of 6000 heads accepted; refused: {refused:?}");
    assert!(accepted > 300, "the generator must reach the accepting paths too: {accepted}");
    assert_eq!(refused.len(), 11, "every refusal of the head is reached: {refused:?}");
}

#[test]
fn conn_is_used_as_a_trait_object() {
    // `Conn` stays object-safe (later tasks add default methods to it), and
    // every function here takes `&mut dyn Conn`.
    let bytes = get(&ok_target(), &[]);
    let mut boxed: Box<dyn Conn> = Box::new(Pipe::of(&bytes));
    let clock = Instant::now();
    let now = move || clock;
    let c: &mut dyn Conn = boxed.as_mut();
    c.limit_read(Some(Duration::from_secs(1))).unwrap();
    let h = read_head(c, &now, HOST).unwrap();
    assert_eq!(read_body(c, &h, &now), Ok(None));
    write_response(c, &Refusal::Method.response(), false).unwrap();
}

#[test]
fn a_caller_s_content_length_connection_or_transfer_encoding_is_never_written() {
    // A service's own `content-length`, `connection` or `transfer-encoding`
    // among the headers it returns is dropped, whatever its case; two lengths would break curl.
    let body = b"{\"runs\":[]}".to_vec();
    let r = Response {
        status: 200,
        content_type: Some("application/json".to_string()),
        extra: vec![
            ("content-length", "99999".to_string()),
            ("CONTENT-LENGTH", "1".to_string()),
            ("Content-length", body.len().to_string()),
            ("connection", "keep-alive".to_string()),
            ("CONNECTION", "upgrade".to_string()),
            ("transfer-encoding", "chunked".to_string()),
            ("TRANSFER-ENCODING", "identity".to_string()),
            ("Ferrum-Vault", "response".to_string()),
        ],
        body: body.clone(),
    };
    for head_only in [false, true] {
        let s = text(&written(&r, head_only)).to_ascii_lowercase();
        assert_eq!(s.matches("\r\ncontent-length: ").count(), 1, "{s}");
        assert!(s.contains(&format!("\r\ncontent-length: {}\r\n", body.len())), "{s}");
        assert_eq!(s.matches("\r\nconnection: ").count(), 1, "{s}");
        assert!(s.contains("\r\nconnection: close\r\n"), "{s}");
        assert!(!s.contains("transfer-encoding"), "{s}");
        assert!(s.contains("\r\nferrum-vault: response\r\n"), "{s}");
    }
}

#[test]
fn a_head_answer_carries_the_length_a_get_would_get() {
    // RFC 9110 8.6: a HEAD answer's Content-Length is the GET's; a forwarded HEAD has an
    // empty body, so it is 0. No body byte is written either way.
    let r = Response { status: 200, content_type: None, extra: vec![("content-length", "7".to_string())], body: b"abcdefghij".to_vec() };
    let s = text(&written(&r, true));
    assert!(s.ends_with("\r\nContent-Length: 10\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n"), "{s:?}");
    assert_eq!(s.to_ascii_lowercase().matches("\r\ncontent-length: ").count(), 1, "{s:?}");
    let forwarded = Response { status: 200, content_type: None, extra: vec![("content-length", "4096".to_string())], body: vec![] };
    let s = text(&written(&forwarded, true));
    assert!(s.contains("\r\nContent-Length: 0\r\n") && !s.contains("4096"), "{s:?}");
}

#[test]
fn a_deadline_that_cannot_be_set_refuses_before_any_read() {
    // Fail closed: without a deadline a read could wait for ever.
    let mut p = Pipe::of(&get(&ok_target(), &[]));
    p.fail_limit = true;
    assert_eq!(read(&mut p), Err(Refusal::Slow));
    assert_eq!(p.reads, 0);
    let line = format!("POST {} HTTP/1.1", ok_target());
    let mut bytes = req(&[&line, &format!("Host: {HOST}"), "Content-Length: 3"]);
    bytes.extend_from_slice(b"abc");
    let mut p = Pipe::of(&bytes);
    let h = read(&mut p).unwrap();
    let reads = p.reads;
    p.fail_limit = true;
    let now = p.now();
    assert_eq!(read_body(&mut p, &h, &now), Err(Refusal::Slow));
    assert_eq!(p.reads, reads, "no body read without a deadline");
}

#[test]
fn eight_interrupted_reads_in_a_row_are_retried_and_a_ninth_is_not() {
    let bytes = get(&ok_target(), &[]);
    let with = |n: usize| {
        let mut steps: Vec<Step> = (0..n).map(|_| Step::Fail(io::ErrorKind::Interrupted)).collect();
        steps.push(Step::Data(bytes.clone()));
        let mut p = Pipe::new(steps);
        read(&mut p)
    };
    assert!(with(8).is_ok());
    assert_eq!(with(9), Err(Refusal::Malformed));
}

// ---- the proposal's route ----

/// `/k/<token>/_propose` is taken alone (a query is kept, so the translator can refuse it with
/// a sentence); the segment is no connection's name, and nothing else that starts with `_`, or
/// has anything after the segment, is a target.
#[test]
fn the_propose_segment_is_taken_alone_and_is_no_connection_name() {
    let t = token();
    assert_eq!(ferrum_vault::propose::SEGMENT, "_propose");
    for (target, query) in [(format!("/k/{t}/_propose"), None), (format!("/k/{t}/_propose?a=1"), Some("a=1")), (format!("/k/{t}/_propose?"), Some(""))] {
        let g = split_target(&target).unwrap_or_else(|| panic!("{target}"));
        assert_eq!(g.token, t);
        assert_eq!((g.name, g.rest, g.raw_query), (Some("_propose"), None, query), "{target}");
    }
    for target in [
        format!("/k/{t}/_propose/"),
        format!("/k/{t}/_propose/x"),
        format!("/k/{t}/_propose//"),
        format!("/k/{t}/_x"),
        format!("/k/{t}/_PROPOSE"),
        format!("/k/{t}/_Propose"),
        format!("/k/{t}/_propose_"),
        format!("/k/{t}/_proposex"),
        format!("/k/{t}/__propose"),
        format!("/k/{t}/_"),
        format!("/k/{t}/_propos"),
        format!("/k/{t}/_propose%2F"),
        format!("/k/{t}/x_propose"),
        format!("/k/{t}//_propose"),
        format!("/k/{}/_propose", &t[..42]),
    ] {
        assert!(split_target(&target).is_none(), "{target}");
    }
    // a connection's name never starts with `_`, so no key's name is the route
    assert!(split_target(&format!("/k/{t}/propose")).is_some_and(|g| g.name == Some("propose") && g.rest.is_none()));
    // the target's Debug output says lengths only
    let with_query = format!("/k/{t}/_propose?{CANARY}");
    let g = split_target(&with_query).unwrap();
    assert!(!format!("{g:?}").contains(CANARY) && !format!("{g:?}").contains("_propose"));
}

/// The route's shape does not depend on the token: a wrong token splits as a right one, so only
/// the listener's lookup decides, and it answers the one `404` it answers for every other
/// target; a malformed route is the same `404`.
#[test]
fn a_wrong_token_with_the_propose_segment_gets_the_same_404() {
    use ferrum_vault::endpoint::listener::not_found;
    let right = token();
    let wrong = "B".repeat(43);
    let (ra, rb) = (format!("/k/{right}/_propose"), format!("/k/{wrong}/_propose"));
    let a = split_target(&ra).unwrap();
    let b = split_target(&rb).unwrap();
    assert_eq!((a.name, a.rest, a.raw_query), (b.name, b.rest, b.raw_query));
    assert_ne!(a.token, b.token);
    // a bad target (the route with more after it) is refused before any token is looked at,
    // with the very bytes a wrong token gets
    assert!(split_target(&format!("/k/{wrong}/_propose/x")).is_none());
    let r = not_found();
    assert_eq!(r.status, 404);
    // (the listener itself answers, over a real
    // socket; was `written(&r, false) == written(&not_found(), false)`, the function with itself)
    let wire = through_the_listener(&right);
    assert!(wire.iter().all(|w| w == &wire[0]), "every unknown or malformed target gets the same bytes: {:?}", wire.iter().map(|w| text(w)).collect::<Vec<_>>());
    assert!(text(&wire[0]).starts_with("HTTP/1.1 404 Not Found\r\n"), "{}", text(&wire[0]));
    assert!(text(&wire[0]).ends_with(&text(&r.body)), "the listener's 404 is `not_found`'s body: {}", text(&wire[0]));
    assert!(!text(&wire[0]).contains("_propose") && !text(&wire[0]).contains("propose") && !text(&wire[0]).contains(&right));
    assert!(!text(&written(&r, false)).contains("_propose") && !text(&r.body).contains("propose"));
}

/// A listener of the test's own (`127.0.0.1`) with the token `right` for one chat: what it writes
/// back to a `POST` of a proposal to a wrong token, to the route with more after it (right and
/// wrong token), and to an ordinary target of a wrong token. None reaches the listener's channel.
fn through_the_listener(right: &str) -> Vec<Vec<u8>> {
    use ferrum_vault::endpoint::listener::{Endpoint, Slot};
    use std::net::TcpStream;
    let (ep, rx) = Endpoint::start(std::sync::Arc::new(|| {})).unwrap_or_else(|e| panic!("start: {e}"));
    ep.test_fixed_token(Slot(1), right);
    let at = ep.local_addr();
    let wrong = "B".repeat(43);
    let body = r#"{"name":"staging-api","address":"https://api.example.com","sent_as":"bearer"}"#;
    let mut out = Vec::new();
    for (method, target, body) in [
        ("POST", format!("/k/{wrong}/_propose"), Some(body)),
        ("POST", format!("/k/{wrong}/_propose/x"), Some(body)),
        ("POST", format!("/k/{right}/_propose/x"), Some(body)),
        ("POST", format!("/k/{right}/_propose/"), Some(body)),
        ("GET", format!("/k/{wrong}/staging-api/items"), None),
        ("GET", format!("/k/{wrong}"), None),
    ] {
        let mut head = format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nUser-Agent: curl/8.5.0\r\n", at.port());
        if let Some(b) = body {
            // the head only: a refused target's body is never read (and unread bytes would make
            // the close a reset)
            head.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n\r\n", b.len()));
        } else {
            head.push_str("\r\n");
        }
        let mut s = TcpStream::connect(at).unwrap_or_else(|e| panic!("connect: {e}"));
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap_or_else(|e| panic!("timeout: {e}"));
        s.write_all(head.as_bytes()).unwrap_or_else(|e| panic!("write: {e}"));
        let mut got = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match s.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => got.extend_from_slice(&buf[..n]),
            }
        }
        out.push(got);
    }
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err(), "a request reached the channel");
    for h in ep.stop() {
        let _ = h.join();
    }
    out
}

/// Node's `fetch` sends `Sec-Fetch-Mode` alone; only the terminals' address takes it, and none of
/// a browser's other headers with it.
#[test]
fn only_a_terminals_address_takes_sec_fetch_mode_alone() {
    use ferrum_vault::endpoint::http::{Clients, read_head_for};
    let target = format!("/k/{}/orders", token());
    let ask = |lines: &[&str], who| {
        let mut p = Pipe::of(&get(&target, lines));
        let now = p.now();
        read_head_for(&mut p, &now, HOST, who)
    };
    let node = ["Sec-Fetch-Mode: cors", "accept-language: *", "user-agent: node"];
    assert!(ask(&node, Clients::Programs).is_ok());
    assert_eq!(ask(&node, Clients::Agents).err(), Some(Refusal::NotForAgents));
    for h in ["Origin: null", "Referer: http://a/", "Sec-Fetch-Site: none", "Sec-Fetch-Dest: empty", "Sec-Fetch-User: ?1", "Sec-Fetch-Storage-Access: none", "Access-Control-Request-Headers: a"] {
        assert_eq!(ask(&["Sec-Fetch-Mode: cors", h], Clients::Programs).err(), Some(Refusal::NotForBrowsers), "{h}");
        assert_eq!(ask(&[h], Clients::Programs).err(), Some(Refusal::NotForBrowsers), "{h}");
    }
    let other = format!("GET {target} HTTP/1.1\r\nHost: evil.example\r\n\r\n");
    let mut p = Pipe::of(other.as_bytes());
    let now = p.now();
    assert_eq!(read_head_for(&mut p, &now, HOST, Clients::Programs).err(), Some(Refusal::NotForBrowsers));
}
